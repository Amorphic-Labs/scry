//! `config.toml`, and the ports a worktree derives in place of the install's.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use scry_agent::AgentConfig;
use scry_server::ServerConfig;
use scry_store::WorktreeSlug;
use serde::Deserialize;

use crate::terminal::{Failure, Next, PathError};

/// The whole of `config.toml`. Every key has a default, so the file is optional.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "snake_case")]
pub(crate) struct Config {
    pub(crate) agent: AgentConfig,
    pub(crate) stores: StoresConfig,
    pub(crate) collector: CollectorConfig,
    pub(crate) server: ServerConfig,
}

/// Where ClickHouse and Postgres listen on 127.0.0.1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "snake_case")]
#[expect(
    clippy::struct_field_names,
    reason = "config.toml keys, named like the agent's ports"
)]
pub(crate) struct StoresConfig {
    /// ClickHouse's HTTP port: health and the server's client.
    pub(crate) clickhouse_http_port: u16,
    /// ClickHouse's native port: the collector's exporter.
    pub(crate) clickhouse_native_port: u16,
    pub(crate) postgres_port: u16,
}

impl Default for StoresConfig {
    fn default() -> Self {
        Self {
            clickhouse_http_port: 8123,
            clickhouse_native_port: 9000,
            postgres_port: 5432,
        }
    }
}

impl StoresConfig {
    /// The dev stores', which `just services-up` publishes for every worktree: none is one of the
    /// install's default ports, so a worktree never reaches an install that keeps them.
    pub(crate) const DEV: Self = Self {
        clickhouse_http_port: 18123,
        clickhouse_native_port: 19000,
        postgres_port: 15432,
    };
}

/// The collector's loopback ports. Off the standard OTLP ports, which the agent takes. It
/// receives OTLP over gRPC alone, from the agent's forwarder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "snake_case")]
pub(crate) struct CollectorConfig {
    pub(crate) otlp_grpc_port: u16,
    /// The `health_check` extension.
    pub(crate) health_port: u16,
}

impl Default for CollectorConfig {
    fn default() -> Self {
        Self {
            otlp_grpc_port: 14317,
            health_port: 13133,
        }
    }
}

/// That scry failed to read or to parse the config file at `path`, as `what` says, from `cause`.
fn unusable(what: &'static str, path: &Path, cause: impl Into<anyhow::Error>) -> anyhow::Error {
    let cause = cause.into();
    let next = Next::past_refusal(&cause, path).unwrap_or_else(|| {
        Next::run(
            "correct the file, or name another with ",
            "--config <file>",
            ", then run the command again",
        )
    });
    let path = path.to_owned();
    cause.context(Failure::of(PathError { what, path }, next))
}

impl Config {
    /// Reads `path`, which must exist: an explicit `--config` or `SCRY_CONFIG` names it, so a
    /// mistyped path fails instead of being ignored.
    pub(crate) fn load(path: &Path) -> anyhow::Result<Self> {
        let text =
            std::fs::read_to_string(path).map_err(|error| unusable("cannot read", path, error))?;
        toml::from_str(&text).map_err(|error| unusable("cannot parse", path, error))
    }

    /// Reads `path`; a missing file gives the defaults.
    pub(crate) fn load_or_default(path: &Path) -> anyhow::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).map_err(|error| unusable("cannot parse", path, error))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(unusable("cannot read", path, e)),
        }
    }

    /// The config a worktree runs with: the dev stores, and every port scry binds derived from
    /// the slug, so a worktree never binds the install's ports. The store, agent, collector and
    /// server ports in `config.toml` are the install's and never reach a worktree.
    pub(crate) fn for_worktree(self, worktree: &WorktreeSlug) -> Self {
        let base = worktree_port_base(worktree.as_str());
        Self {
            agent: AgentConfig {
                otlp_grpc_port: base,
                otlp_http_port: base + 1,
                hook_port: base + 6,
                ..self.agent
            },
            stores: StoresConfig::DEV,
            collector: CollectorConfig {
                otlp_grpc_port: base + 2,
                health_port: base + 4,
            },
            server: ServerConfig {
                port: base + 5,
                admin_port: base + 7,
                ..self.server
            },
        }
    }

    /// `[server]` as `scry up` runs it on a host whose `/etc/localtime` links to `localtime`: an
    /// unset `metric_time_zones` becomes `UTC` and the host's local zone, or `UTC` alone when
    /// `localtime` is `None`, names no zone under a `zoneinfo` folder (`posixrules`, `Factory`,
    /// `localtime`), or names UTC under one of its other names (`Etc/UTC`). A set list is kept.
    /// The server reports its own metrics to the agent's OTLP/gRPC port.
    pub(crate) fn server_for_host(&self, localtime: Option<&Path>) -> ServerConfig {
        let metric_time_zones = self.server.metric_time_zones.clone().unwrap_or_else(|| {
            let utc: Box<str> = "UTC".into();
            match localtime.and_then(zoneinfo_name) {
                Some(local) if !UTC_NAMES.contains(&&*local) => Box::new([utc, local]),
                _ => Box::new([utc]),
            }
        });
        ServerConfig {
            metric_time_zones: Some(metric_time_zones),
            report_to: Some(SocketAddr::from((
                Ipv4Addr::LOCALHOST,
                self.agent.otlp_grpc_port,
            ))),
            ..self.server.clone()
        }
    }
}

/// The names tzdata gives UTC itself (its `backward` links to `Etc/UTC`), so a host set to UTC
/// doesn't add a second name for the zone ClickHouse already holds.
const UTC_NAMES: [&str; 8] = [
    "UTC",
    "Etc/UTC",
    "Etc/UCT",
    "Etc/Universal",
    "Etc/Zulu",
    "UCT",
    "Universal",
    "Zulu",
];

/// The files under a `zoneinfo` folder that name no zone: the rules a POSIX `TZ` string without
/// its own takes, the zone of an unconfigured host (`-00`), and a link back to the host's zone.
const NON_ZONE_FILES: [&str; 3] = ["posixrules", "Factory", "localtime"];

/// The IANA name of the zone file `path` names: its path after the `zoneinfo` folder and any
/// `posix` or `right` folder, such as `America/Los_Angeles` from
/// `/usr/share/zoneinfo/America/Los_Angeles` or `/usr/share/zoneinfo/posix/America/Los_Angeles`;
/// `None` for a file that names no zone.
pub(crate) fn zoneinfo_name(path: &Path) -> Option<Box<str>> {
    let mut components = path.components().map(|c| c.as_os_str().to_str());
    components.find(|component| *component == Some("zoneinfo"))?;
    let components = components.collect::<Option<Vec<&str>>>()?;
    // tzdata's `posix` and `right` trees repeat every zone under its own name.
    let zone = match components.as_slice() {
        ["posix" | "right", zone @ ..] => zone,
        _ => &components,
    };
    let name = zone.join("/");
    (!name.is_empty() && !NON_ZONE_FILES.contains(&&*name)).then(|| name.into())
}

/// The first of a block of ten ports between 20000 and 32759, from an FNV-1a hash of the slug,
/// which stays the same across Rust versions, unlike `DefaultHasher`. The blocks end below
/// Linux's default ephemeral range (32768 to 60999), so an outbound connection can't take one.
/// shortcut: two of 1,276 blocks can collide; rename one of the worktrees when they do.
fn worktree_port_base(slug: &str) -> u16 {
    let hash = slug.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    let block = u16::try_from(hash % 1276).expect("below 1276");
    20_000 + block * 10
}

/// An XDG base directory: the variable when it is set to an absolute path, else `~/<fallback>`.
pub(crate) fn xdg_dir(var: &str, fallback: &str) -> anyhow::Result<PathBuf> {
    if let Some(dir) = std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
    {
        return Ok(dir);
    }
    Ok(home_dir()?.join(fallback))
}

/// `$HOME`.
pub(crate) fn home_dir() -> anyhow::Result<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| {
        let next = Next::run("set it with ", "export HOME=<your home folder>", "");
        Failure::new("HOME is not set", next).into()
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use scry_pipeline::SessionExpiry;
    use scry_store::IDS_PER_QUERY;
    use tempfile::tempdir;
    use tokio::sync::Semaphore;

    use super::*;

    #[test]
    fn every_key_has_a_default() {
        let config: Config = toml::from_str("").expect("an empty file parses");
        assert_eq!(config, Config::default());
        insta::assert_debug_snapshot!(config);
    }

    /// A key a person has set keeps working until the next minor version: `just promised` compares
    /// the file with the last release's.
    #[test]
    fn the_promised_keys_are_the_ones_config_toml_takes() {
        // Given a key that doesn't exist, serde's error names every one that does.
        let keys = |section: &str| -> Vec<String> {
            let error = toml::from_str::<Config>(&format!("{section}\nno_such_key = 1\n"))
                .expect_err("no such key")
                .to_string();
            let (_, expected) = error
                .split_once("expected ")
                .expect("serde names the keys it expected");
            expected
                .split('`')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect()
        };
        let mut found: Vec<String> = keys("")
            .iter()
            .flat_map(|section| {
                keys(&format!("[{section}]"))
                    .into_iter()
                    .map(move |key| format!("{section}.{key}\n"))
            })
            .collect();
        found.sort_unstable();
        let found = found.concat();

        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/promised/config-keys.txt");
        if std::env::var_os("SCRY_WRITE_PROMISED").is_some() {
            std::fs::write(path, &found).expect("the promised keys are writable");
        }
        assert_eq!(
            std::fs::read_to_string(path).expect("the promised keys are readable"),
            found,
            "crates/cli/promised/config-keys.txt is stale: run `just write-promised`"
        );
    }

    #[test]
    fn the_consumers_settle_waits_override_their_defaults() {
        let server = toml::from_str::<Config>(
            "[server]\ncall_lines_idle_seconds = 7\ncall_lines_wait_max_seconds = 9\n",
        )
        .expect("parses")
        .server;
        assert_eq!(
            (server.call_lines_idle, server.call_lines_wait_max),
            (Duration::from_secs(7), Duration::from_secs(9))
        );
        let server = toml::from_str::<Config>(
            "[server]\nslow_thresholds_idle_seconds = 11\nslow_thresholds_wait_max_seconds = 13\n",
        )
        .expect("parses")
        .server;
        assert_eq!(
            (server.slow_thresholds_idle, server.slow_thresholds_wait_max),
            (Duration::from_secs(11), Duration::from_secs(13))
        );
        assert!(toml::from_str::<Config>("[server]\ncall_lines_max_wait_seconds = 9\n").is_err());
    }

    #[test]
    fn a_session_expiry_is_a_whole_number_of_days_from_1_to_36500() {
        let parse = |days: &str| {
            toml::from_str::<Config>(&format!("[server]\ndelete_sessions_after_days = {days}\n"))
                .map(|config| {
                    config
                        .server
                        .delete_sessions_after_days
                        .map(SessionExpiry::days)
                })
        };
        for days in [1, 90, 36_500] {
            assert_eq!(parse(&days.to_string()).expect("parses"), Some(days));
        }
        for days in ["0", "-90", "36501", "9223372036854775807"] {
            let error = parse(days).expect_err("refused").to_string();
            assert!(
                error.contains(&format!(
                    "sessions can't be deleted after {days} days: set 1 to 36500, or remove the \
                     key to keep every session"
                )),
                "{error}"
            );
        }
        for days in ["1.5", "\"90\"", "true"] {
            assert!(parse(days).is_err(), "{days}");
        }
    }

    #[test]
    fn keys_override_their_defaults_and_unknown_keys_fail() {
        let config: Config = toml::from_str(
            "[collector]\notlp_grpc_port = 24317\n[stores]\npostgres_port = 15432\n[agent]\notlp_http_port = 14000\n",
        )
        .expect("parses");
        assert_eq!(config.collector.otlp_grpc_port, 24317);
        assert_eq!(config.collector.health_port, 13133);
        assert_eq!(config.stores.postgres_port, 15432);
        assert_eq!(config.agent.otlp_http_port, 14000);
        assert!(toml::from_str::<Config>("[collector]\ngrpc_port = 1\n").is_err());
        assert!(toml::from_str::<Config>("[server]\nidle = 1\n").is_err());
        let server = toml::from_str::<Config>(
            "[server]\nidle_seconds = 2\ncodex_span_wait_max_seconds = 3\npoll_ms = 250\n",
        )
        .expect("parses")
        .server;
        assert_eq!(
            (server.idle, server.poll, server.port),
            (Duration::from_secs(2), Duration::from_millis(250), 4320)
        );
        assert_eq!(server.codex_span_wait_max, Duration::from_secs(3));
        let server = toml::from_str::<Config>(
            "[server]\npass_blocks_max = 5\nparallel_normalize_passes = 2\n",
        )
        .expect("parses")
        .server;
        assert_eq!(
            (
                server.pass_blocks_max.get(),
                server.parallel_normalize_passes.get()
            ),
            (5, 2)
        );
        assert!(toml::from_str::<Config>("[server]\npass_blocks_max = 0\n").is_err());
        assert!(toml::from_str::<Config>("[server]\nparallel_normalize_passes = 0\n").is_err());
        // Above tokio's `Semaphore::MAX_PERMITS`, the server would panic at startup.
        assert!(
            toml::from_str::<Config>(&format!(
                "[server]\nparallel_normalize_passes = {}\n",
                Semaphore::MAX_PERMITS
            ))
            .is_ok()
        );
        assert!(
            toml::from_str::<Config>(&format!(
                "[server]\nparallel_normalize_passes = {}\n",
                Semaphore::MAX_PERMITS + 1
            ))
            .is_err()
        );
        // A replay query binds a batch's session ids in one parameter, which ClickHouse caps.
        for (sessions, is_ok) in [
            (0, false),
            (1, true),
            (IDS_PER_QUERY, true),
            (IDS_PER_QUERY + 1, false),
        ] {
            assert_eq!(
                toml::from_str::<Config>(&format!(
                    "[server]\nreplay_batch_sessions = {sessions}\n"
                ))
                .is_ok(),
                is_ok,
                "{sessions}"
            );
        }
        // No harness has a setting, so a `[harnesses]` table fails, as `just install` must refuse
        // it too.
        let error = toml::from_str::<Config>(
            "[harnesses.codex.quota]\nenabled = true\nevery_seconds = 300\n",
        )
        .expect_err("a [harnesses] table");
        assert!(
            error.to_string().contains("unknown field `harnesses`"),
            "{error}"
        );
    }

    #[test]
    fn the_agents_person_is_trimmed_and_a_blank_one_fails_naming_its_key() {
        let config = toml::from_str::<Config>("[agent]\nperson = \" ada@example.com \"\n")
            .expect("a person parses");
        assert_eq!(
            config
                .agent
                .person
                .as_ref()
                .map(scry_schema::Person::as_str),
            Some("ada@example.com")
        );
        // The type's own message names a person too, so only toml's location shows the key.
        for line in ["person = \"\"", "person = \"  \""] {
            let text = format!("[agent]\n{line}\n");
            let error = toml::from_str::<Config>(&text)
                .expect_err(&text)
                .to_string();
            assert!(error.contains("line 2") && error.contains(line), "{error}");
        }
    }

    #[test]
    fn ignored_secrets_are_fingerprints_and_a_malformed_one_fails() {
        let fingerprint = scry_sanitizer::SecretFingerprint::of(b"not a secret");
        let text = format!("[agent]\nignored_secrets = [\"{fingerprint}\"]\n");
        let config = toml::from_str::<Config>(&text).expect("a fingerprint parses");
        assert_eq!(*config.agent.ignored_secrets, [fingerprint]);
        let error = toml::from_str::<Config>("[agent]\nignored_secrets = [\"abc\"]\n")
            .expect_err("too short")
            .to_string();
        assert!(error.contains("scry fingerprint"), "{error}");
    }

    #[test]
    fn the_server_reports_to_its_agents_grpc_port() {
        let config = toml::from_str::<Config>("[agent]\notlp_grpc_port = 5317\n").expect("parses");
        assert_eq!(
            config.server_for_host(None).report_to,
            Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 5317)))
        );
        // Only the agent's port sets it.
        assert!(toml::from_str::<Config>("[server]\nreport_to = \"127.0.0.1:1\"\n").is_err());
    }

    #[test]
    fn unset_metric_time_zones_are_utc_and_the_hosts_zone_and_a_set_list_wins() {
        let zones = |text: &str, localtime: Option<&str>| {
            toml::from_str::<Config>(text)
                .expect("parses")
                .server_for_host(localtime.map(Path::new))
                .metric_time_zones
                .expect("set")
                .to_vec()
        };
        let names = |names: &[&str]| names.iter().map(|&n| n.into()).collect::<Vec<Box<str>>>();
        let unset = "";
        let detected = [
            (
                Some("/usr/share/zoneinfo/America/Los_Angeles"),
                &["UTC", "America/Los_Angeles"][..],
            ),
            (
                Some("../usr/share/zoneinfo/Asia/Kathmandu"),
                &["UTC", "Asia/Kathmandu"],
            ),
            // The `posix` and `right` trees hold the same zones.
            (
                Some("/usr/share/zoneinfo/posix/Europe/Berlin"),
                &["UTC", "Europe/Berlin"],
            ),
            (
                Some("/usr/share/zoneinfo/right/Asia/Tokyo"),
                &["UTC", "Asia/Tokyo"],
            ),
            (Some("/usr/share/zoneinfo/UTC"), &["UTC"]),
            (Some("/usr/share/zoneinfo/Etc/UTC"), &["UTC"]),
            (Some("/usr/share/zoneinfo/Universal"), &["UTC"]),
            (Some("/usr/share/zoneinfo/posix/Etc/UTC"), &["UTC"]),
            // Files that name no zone.
            (Some("/usr/share/zoneinfo/posixrules"), &["UTC"]),
            (Some("/usr/share/zoneinfo/Factory"), &["UTC"]),
            (Some("/usr/share/zoneinfo/right/Factory"), &["UTC"]),
            (Some("/usr/share/zoneinfo/localtime"), &["UTC"]),
            (Some("/usr/share/zoneinfo/posix"), &["UTC"]),
            (None, &["UTC"]),
            (Some("/etc/timezone"), &["UTC"]),
            (Some("/usr/share/zoneinfo"), &["UTC"]),
        ];
        for (localtime, expected) in detected {
            assert_eq!(zones(unset, localtime), names(expected), "{localtime:?}");
        }
        let set = "[server]\nmetric_time_zones = [\"Europe/Berlin\"]\n";
        assert_eq!(
            zones(set, Some("/usr/share/zoneinfo/America/Los_Angeles")),
            names(&["Europe/Berlin"])
        );
    }

    #[test]
    fn a_missing_file_is_the_defaults_unless_required() {
        let dir = tempdir().expect("tempdir");
        let missing = dir.path().join("config.toml");
        assert_eq!(
            Config::load_or_default(&missing).expect("defaults"),
            Config::default()
        );
        assert!(Config::load(&missing).is_err());
        std::fs::write(&missing, "[stores]\nclickhouse_http_port = 18123\n").expect("write");
        assert_eq!(
            Config::load(&missing)
                .expect("parses")
                .stores
                .clickhouse_http_port,
            18123
        );
    }

    #[test]
    fn a_worktree_uses_the_dev_stores_and_derives_every_other_port() {
        let worktree: WorktreeSlug = "feat-cli".parse().expect("valid slug");
        let install = Config::default();
        let worktree = install.clone().for_worktree(&worktree);
        assert_eq!(worktree.stores, StoresConfig::DEV);
        let ports = |s: StoresConfig| {
            [
                s.clickhouse_http_port,
                s.clickhouse_native_port,
                s.postgres_port,
            ]
        };
        assert!(
            ports(worktree.stores)
                .iter()
                .all(|port| !ports(install.stores).contains(port)),
            "a worktree shares no store port with the install"
        );
        assert_eq!(
            worktree.agent.receive_limit_bytes,
            install.agent.receive_limit_bytes
        );
        let base = worktree.agent.otlp_grpc_port;
        assert!((20_000..32_760).contains(&base) && base % 10 == 0, "{base}");
        assert_eq!(
            [
                worktree.agent.otlp_http_port,
                worktree.collector.otlp_grpc_port,
                worktree.collector.health_port,
                worktree.server.port,
                worktree.agent.hook_port,
                worktree.server.admin_port,
            ],
            [base + 1, base + 2, base + 4, base + 5, base + 6, base + 7]
        );
        assert_eq!(worktree.server.idle, install.server.idle);
        // FNV-1a computed independently; a changed hash would move every worktree's ports.
        assert_eq!(worktree_port_base("feat-cli"), 21_180);
        assert_ne!(worktree_port_base("feat-agent"), base);
    }
}
