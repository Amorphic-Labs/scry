//! pipeline-health's endpoint `GET /harnesses`, each harness's detection and telemetry plan
//! computed in this process, which runs on the harnesses' host, and the stream roles it and
//! `/pipeline/lag` give, which need no detection. The page's counts are registry metrics, its lag
//! and freshness come from `/pipeline/lag`, its replay runs from `/pipeline/replays` and its links
//! from `/pipeline/links`.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use scry_pipeline::{
    Detection, Harness, HookSurface, HostContext, Install, JsonlTail, OtlpSurface, Roots,
    SettingCheck, SurfaceSpec, TelemetryPlan,
};
use scry_schema::StreamName;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::App;

/// Each harness's detection and telemetry plan on this host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HarnessList {
    /// The harnesses, by kind.
    pub harnesses: Vec<HarnessStatus>,
}

/// What detection found for one harness, and the settings scry recommends for it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HarnessStatus {
    /// The harness, such as `claude-code`.
    pub harness: String,
    /// Whether its binary is on `PATH`, and the version it reports.
    pub install: HarnessInstall,
    /// Each recommended setting and whether it is on.
    pub settings: Vec<SettingStatus>,
    /// The edits that turn the missing settings on: shown, never applied.
    pub plan: Vec<SettingsEdit>,
    /// The streams the harness sends records on, sorted by id.
    pub streams: Vec<HarnessStream>,
}

/// One stream a harness sends records on, and what it carries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HarnessStream {
    /// The stream, such as `claude-code.transcript`.
    pub stream: String,
    /// What it carries, by the surface or source that declares it.
    pub role: StreamRole,
}

/// What a harness's stream carries, by the surface or source that declares it. A stream more than
/// one kind declares takes the first of them in this order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StreamRole {
    /// Its session log: the JSON lines it appends to a file as each session works, such as
    /// Claude Code's transcript or Codex's rollout.
    SessionLog,
    /// The OTLP it exports.
    Otel,
    /// The hook payloads `scry hook <kind>` posts.
    Hooks,
    /// A custom source's records, which it captures on its own schedule, such as a quota poll.
    Custom,
}

/// Whether detection found a harness's binary on `PATH`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HarnessInstall {
    /// No binary on `PATH`.
    Absent,
    /// A binary on `PATH`.
    Found {
        /// The binary's path, as found on `PATH`.
        binary: String,
        /// The version it reports; null when it couldn't be read.
        #[schema(required = true)]
        version: Option<InstalledVersion>,
    },
}

/// The version an installed harness reports, and whether scry was tested with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct InstalledVersion {
    /// The version, such as `2.1.0`.
    pub text: String,
    /// Whether it is newer than the newest version of its range scry was tested with, or
    /// its range has none.
    pub is_untested: bool,
}

/// One recommended setting and whether it is on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SettingStatus {
    /// The setting, as the harness names it.
    pub key: String,
    /// Whether it is set to the recommended value.
    pub is_on: bool,
}

/// Lines to add to one of a harness's configuration files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SettingsEdit {
    /// The file.
    pub file: String,
    /// The exact text to add, in the file's own format.
    pub text: String,
}

/// Reports each harness's detection and telemetry plan on this host.
#[utoipa::path(
    get,
    path = "/api/v0/harnesses",
    tag = "pipeline-health",
    responses(
        (status = 200, description = "Each harness", body = HarnessList),
    )
)]
pub(crate) async fn harnesses(State(app): State<Arc<App>>) -> Json<HarnessList> {
    Json(HarnessList::detect(&app.harnesses, &app.host).await)
}

impl HarnessList {
    /// Runs detection for each of `harnesses` on `host`, which runs each binary's `--version`,
    /// and lists them by kind.
    async fn detect(harnesses: &[Arc<dyn Harness>], host: &HostContext) -> Self {
        let mut statuses = Vec::with_capacity(harnesses.len());
        // A few harnesses, each detection bounded by its own version timeout, so one at a time.
        for harness in harnesses {
            statuses.push(HarnessStatus::detect(&**harness, host).await);
        }
        statuses.sort_unstable_by(|a, b| a.harness.cmp(&b.harness));
        Self {
            harnesses: statuses,
        }
    }
}

impl HarnessStatus {
    /// Runs detection for `harness` on `host`, which runs its binary's `--version`, with its
    /// telemetry plan and streams.
    async fn detect(harness: &dyn Harness, host: &HostContext) -> Self {
        let def = harness.def();
        let detection = harness.detect(host).await;
        let TelemetryPlan { edits } = harness.telemetry_plan(host, &detection);
        let Detection { install, settings } = detection;
        let install = match install {
            Install::Absent => HarnessInstall::Absent,
            Install::Found { binary, version } => HarnessInstall::Found {
                binary: binary.display().to_string(),
                version: version.map(|version| InstalledVersion {
                    is_untested: def.versions.is_untested(&version),
                    text: version.as_str().to_owned(),
                }),
            },
        };

        Self {
            harness: def.kind.as_str().to_owned(),
            install,
            settings: settings
                .into_iter()
                .map(|SettingCheck { key, is_on }| SettingStatus {
                    key: key.into_string(),
                    is_on,
                })
                .collect(),
            plan: edits
                .into_iter()
                .map(|(file, text)| SettingsEdit {
                    file: file.display().to_string(),
                    text: text.into_string(),
                })
                .collect(),
            streams: stream_roles([harness], &host.roots)
                .into_iter()
                .map(|(stream, role)| HarnessStream {
                    stream: stream.as_str().to_owned(),
                    role,
                })
                .collect(),
        }
    }
}

/// What each stream of `harnesses` carries, from the surfaces each declares and the custom sources
/// it runs under `roots`, sorted by stream. Runs no detection, so no harness binary.
pub(crate) fn stream_roles<'h>(
    harnesses: impl IntoIterator<Item = &'h dyn Harness>,
    roots: &Roots,
) -> BTreeMap<StreamName, StreamRole> {
    let mut roles = BTreeMap::new();
    for harness in harnesses {
        let surface_streams = harness.def().surfaces.iter().map(|surface| match surface {
            SurfaceSpec::JsonlTail(JsonlTail { stream, .. }) => (stream, StreamRole::SessionLog),
            SurfaceSpec::Otlp(OtlpSurface { stream, .. }) => (stream, StreamRole::Otel),
            SurfaceSpec::Hook(HookSurface { stream, .. }) => (stream, StreamRole::Hooks),
        });
        let sources = harness.sources(roots);
        let source_streams = sources.iter().flat_map(|source| {
            source
                .descriptor()
                .streams
                .iter()
                .map(|stream| (stream, StreamRole::Custom))
        });
        for (stream, role) in surface_streams.chain(source_streams) {
            // Each harness's sources drop with its turn of the loop, so the map owns its keys.
            roles
                .entry(stream.clone())
                .and_modify(|first: &mut StreamRole| *first = (*first).min(role))
                .or_insert(role);
        }
    }
    roles
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{EventsHarness, Installed};
    use crate::stored_tests::host;

    #[tokio::test]
    async fn an_installed_harness_past_its_tested_versions_is_untested_with_its_settings_and_plan()
    {
        // Registered out of kind order, which the list sorts.
        let harnesses: [Arc<dyn Harness>; 2] = [
            Arc::new(EventsHarness::new(1)),
            Arc::new(Installed::new(Some("2.1.0"))),
        ];
        let HarnessList { harnesses } = HarnessList::detect(&harnesses, &host()).await;
        let [installed, absent] = <[HarnessStatus; 2]>::try_from(harnesses).expect("two");
        assert_eq!(
            installed,
            HarnessStatus {
                harness: "test-installed".to_owned(),
                install: HarnessInstall::Found {
                    binary: "/opt/test/bin/test-installed".to_owned(),
                    version: Some(InstalledVersion {
                        text: "2.1.0".to_owned(),
                        is_untested: true,
                    }),
                },
                settings: vec![
                    SettingStatus {
                        key: "telemetry".to_owned(),
                        is_on: true,
                    },
                    SettingStatus {
                        key: "hooks".to_owned(),
                        is_on: false,
                    },
                ],
                plan: vec![SettingsEdit {
                    file: "/opt/test/config.toml".to_owned(),
                    text: "hooks = true".to_owned(),
                }],
                // The transcript is its session log, though OTLP declares it first.
                streams: vec![
                    HarnessStream {
                        stream: "test-installed.hooks".to_owned(),
                        role: StreamRole::Hooks,
                    },
                    HarnessStream {
                        stream: "test-installed.quota".to_owned(),
                        role: StreamRole::Custom,
                    },
                    HarnessStream {
                        stream: "test-installed.transcript".to_owned(),
                        role: StreamRole::SessionLog,
                    },
                ],
            }
        );

        // A harness that isn't installed has no binary or version.
        assert_eq!(
            absent,
            HarnessStatus {
                harness: EventsHarness::kind().as_str().to_owned(),
                install: HarnessInstall::Absent,
                settings: Vec::new(),
                plan: Vec::new(),
                streams: Vec::new(),
            }
        );
    }

    #[tokio::test]
    async fn a_version_scry_was_tested_with_is_not_untested() {
        for (at, is_untested) in [("1.9.0", false), ("2.0.0", false), ("2.0.1", true)] {
            let status = HarnessStatus::detect(&Installed::new(Some(at)), &host()).await;
            let HarnessInstall::Found {
                version: Some(version),
                ..
            } = status.install
            else {
                panic!("{at} is installed with its version");
            };
            assert_eq!(version.is_untested, is_untested, "{at}");
        }
    }

    #[tokio::test]
    async fn an_installed_harness_whose_version_couldnt_be_read_has_no_version_to_call_tested() {
        let status = HarnessStatus::detect(&Installed::new(None), &host()).await;
        assert_eq!(
            status.install,
            HarnessInstall::Found {
                binary: "/opt/test/bin/test-installed".to_owned(),
                version: None,
            }
        );
        // On the wire it is found with a null version, never a tested one.
        assert_eq!(
            serde_json::to_value(&status.install).expect("serializes"),
            serde_json::json!({
                "kind": "found",
                "binary": "/opt/test/bin/test-installed",
                "version": null,
            })
        );
    }
}
