//! pipeline-health's endpoints: `GET /harnesses`, each harness's detection and telemetry plan
//! computed in this process, which runs on the harnesses' host, and the stream roles it and
//! `/pipeline/lag` give, which need no detection; and `GET /uncounted`, what no total counts. The
//! page's counts are registry metrics, its lag and freshness come from `/pipeline/lag`, its replay
//! runs from `/pipeline/replays` and its links from `/pipeline/links`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Utc};
use scry_feature_pipeline_health as pipeline_health;
use scry_pipeline::{
    Detection, Harness, HookSurface, HostContext, Install, JsonlTail, OtlpSurface, Roots,
    SettingCheck, SurfaceSpec, TelemetryPlan,
};
use scry_schema::{ExtId, SessionId, StreamName};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::{ListRange, PageParams, Params, RangeParams, next_page, sessions};
use crate::caller::Caller;
use crate::{App, Problem};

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
    /// The hook payloads `scry hook <kind>` writes.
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

/// What no total counts: the records of a range, and the files and folders that can't be read now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UncountedList {
    /// How many replies the records may be, so that a total of tokens or cost is missing them; the
    /// records of one reply count once.
    pub reply_count: u64,
    /// Replies of the requested session alone, or all replies without a session filter.
    pub own_reply_count: u64,
    /// Pass this as `page_token` to read older records. Null on the last page.
    #[schema(required = true)]
    pub next_page_token: Option<String>,
    /// How many records there are, past the ones listed.
    pub record_count: u64,
    /// The records, newest first, at most `limit`.
    pub records: Vec<UncountedRecord>,
    /// The files and folders the agent found and can't read, whatever the range, since nothing says
    /// what they hold; empty when one session's records are asked for.
    pub paths: Vec<UnreadPath>,
}

/// One record no total counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UncountedRecord {
    /// The record's row, as 32 lowercase hex digits.
    pub id: String,
    /// When it was written, or when the agent read one that states no time.
    pub at: DateTime<Utc>,
    /// The harness that wrote it, such as `codex`.
    pub harness: String,
    /// Its session; null when it names none that can be read.
    #[schema(required = true)]
    pub session_id: Option<String>,
    /// Its kind, such as `assistant`; null when it can't be read.
    #[schema(required = true)]
    pub record_kind: Option<String>,
    /// Why it isn't counted.
    pub reason: UncountedReason,
    /// Whether it is a reply, or too damaged to tell.
    pub may_be_reply: bool,
    /// The file it is a line of; null for a record of no file, such as a telemetry event.
    #[schema(required = true)]
    pub file: Option<String>,
    /// The line's number in the file, from 1; null for a line sent before scry counted them.
    #[schema(required = true)]
    pub line: Option<u64>,
    /// The line's byte offset in the file.
    #[schema(required = true)]
    pub offset: Option<u64>,
}

/// Why a record isn't counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UncountedReason {
    /// It isn't a record its harness writes: cut short, no JSON, or a field missing or of another
    /// type.
    Damaged,
    /// A reply with a token count below zero or past what its model can take. Its text is shown,
    /// and none of its tokens count.
    ImplausibleTokens,
    /// A kind of line this version of scry doesn't know.
    UnknownKind,
    /// Past the largest record the agent sends.
    TooLarge,
}

/// A file or folder the agent found and can't read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UnreadPath {
    /// The file or folder.
    pub path: String,
    /// The harness whose sessions it would hold, such as `codex`.
    pub harness: String,
    /// Why it isn't read.
    pub reason: UnreadPathReason,
}

/// Why a file or folder isn't read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnreadPathReason {
    /// The system refuses to open or list it.
    Unreadable,
    /// It is a link that leads out of the harness's folder.
    LinkOutside,
    /// Its name isn't UTF-8.
    NameNotUtf8,
}

/// Which records to list.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct UncountedParams {
    /// Only this session's and those below it, by its id.
    #[param(value_type = Option<String>)]
    pub(crate) session_id: Option<SessionId>,
}

impl From<pipeline_health::UncountedRecord> for UncountedRecord {
    fn from(record: pipeline_health::UncountedRecord) -> Self {
        let pipeline_health::UncountedRecord {
            id,
            at,
            harness,
            session_id,
            record_kind,
            reason,
            may_be_reply,
            file,
            line,
            source_offset,
            record_count: _,
            reply_count: _,
            own_reply_count: _,
        } = record;
        Self {
            id,
            at,
            harness: harness.as_str().to_owned(),
            session_id: session_id.map(|id| id.to_string()),
            record_kind,
            reason: reason.into(),
            may_be_reply,
            file,
            line,
            offset: source_offset,
        }
    }
}

impl From<scry_schema::UncountedReason> for UncountedReason {
    fn from(reason: scry_schema::UncountedReason) -> Self {
        match reason {
            scry_schema::UncountedReason::Damaged => Self::Damaged,
            scry_schema::UncountedReason::ImplausibleTokens => Self::ImplausibleTokens,
            scry_schema::UncountedReason::UnknownKind => Self::UnknownKind,
            scry_schema::UncountedReason::TooLarge => Self::TooLarge,
        }
    }
}

impl From<scry_pipeline::UnreadPathReason> for UnreadPathReason {
    fn from(reason: scry_pipeline::UnreadPathReason) -> Self {
        match reason {
            scry_pipeline::UnreadPathReason::Unreadable => Self::Unreadable,
            scry_pipeline::UnreadPathReason::LinkOutside => Self::LinkOutside,
            scry_pipeline::UnreadPathReason::NameNotUtf8 => Self::NameNotUtf8,
        }
    }
}

impl UnreadPath {
    /// `path`, which one of `harnesses` would hold sessions in, as `unread` says it isn't read.
    fn new(
        path: &Path,
        unread: &scry_pipeline::UnreadPath,
        harnesses: &[Arc<dyn Harness>],
    ) -> Self {
        let harness = harnesses
            .iter()
            .map(|harness| &harness.def().kind)
            .find(|kind| ExtId::from(*kind).writes(&unread.stream));
        Self {
            path: path.display().to_string(),
            harness: harness.map_or_else(String::new, |kind| kind.as_str().to_owned()),
            reason: unread.reason.into(),
        }
    }
}

/// Lists what no total counts: the range's records with their file, line and reason, and the files
/// and folders the agent can't read.
#[utoipa::path(
    get,
    path = "/api/v0/uncounted",
    tag = "pipeline-health",
    params(RangeParams, UncountedParams, PageParams),
    responses(
        (status = 200, description = "What isn't counted", body = UncountedList),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn uncounted(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(UncountedParams { session_id }): Params<UncountedParams>,
    Params(page): Params<PageParams>,
    ListRange(range): ListRange,
) -> Result<Json<UncountedList>, Problem> {
    app.reader_tenant(caller).await?;
    let limit = page.limit_or_default();
    let after = page
        .page_token
        .as_deref()
        .map(sessions::parse_page_token)
        .transpose()?
        .map(|cursor| (cursor.at, cursor.id));
    let mut records = app
        .stores
        .clickhouse
        .fetch(&pipeline_health::uncounted_records(
            range,
            session_id,
            after,
            limit + 1,
        ))
        .await
        .map_err(Problem::internal)?;
    let next_page_token = next_page(&mut records, limit).and_then(|last| {
        last.at
            .timestamp_nanos_opt()
            .map(|ns| format!("{ns}.{}", last.id))
    });
    let paths = match session_id {
        Some(_) => Vec::new(),
        None => app
            .unread_paths
            .list()
            .iter()
            .map(|(path, unread)| UnreadPath::new(path, unread, &app.harnesses))
            .collect(),
    };
    Ok(Json(UncountedList {
        next_page_token,
        own_reply_count: records.first().map_or(0, |record| record.own_reply_count),
        reply_count: records.first().map_or(0, |record| record.reply_count),
        record_count: records.first().map_or(0, |record| record.record_count),
        records: records.into_iter().map(UncountedRecord::from).collect(),
        paths,
    }))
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
