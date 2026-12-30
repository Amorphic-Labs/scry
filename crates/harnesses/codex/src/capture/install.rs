//! What is installed, and the settings scry recommends for it: `[otel]` exporters to the agent's
//! OTLP/HTTP receiver, and `scry hook codex` on every hook event but `PreModelRequest`, in
//! `config.toml`. Never applied: shown to the person.

use std::path::{Path, PathBuf};

use scry_pipeline::{Detection, HostContext, Install, SettingCheck, TelemetryPlan, version_output};
use scry_schema::HarnessVersion;
use toml::{Table, Value};

use super::{def, home};

/// Every Codex 0.169.0 hook event but `PreModelRequest`, whose hook time would fall inside the
/// call's `codex.sampling` span.
pub(crate) const HOOK_EVENTS: [&str; 13] = [
    "PostModelRequest",
    "PreToolUse",
    "PermissionRequest",
    "PostToolUse",
    "PreCompact",
    "PostCompact",
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "SubagentStart",
    "SubagentStop",
    "Stop",
    "Interrupt",
];

/// The longest a hook may run: Codex caps `SessionEnd` and `Interrupt` hooks at 3 s, and
/// `scry hook` gives up after 2 s. Only `SessionEnd` always runs synchronously.
const HOOK_TIMEOUT_SECONDS: i64 = 3;

/// Each `[otel]` exporter key, with the OTLP signal it sends.
const EXPORTERS: [(&str, &str); 3] = [
    ("exporter", "logs"),
    ("trace_exporter", "traces"),
    ("metrics_exporter", "metrics"),
];

/// The `[otel]` key that puts prompt text in Codex's log events.
pub(crate) const LOG_USER_PROMPT: &str = "log_user_prompt";

/// A setting's key as a `SettingCheck` names it: its table and its key (`otel.exporter`).
pub(crate) fn setting_key(table: &str, key: &str) -> String {
    format!("{table}.{key}")
}

/// Where the plan points Codex: the scry binary and the agent's loopback ports.
struct AgentTarget {
    scry: PathBuf,
    otlp_http_port: u16,
    hook_port: u16,
}

impl From<&HostContext> for AgentTarget {
    fn from(host: &HostContext) -> Self {
        Self {
            scry: host.scry_binary.clone(),
            otlp_http_port: host.otlp_http_port,
            hook_port: host.hook_port,
        }
    }
}

impl AgentTarget {
    /// The OTLP/HTTP endpoint of one signal (`logs`, `traces`, `metrics`): Codex adds no path.
    fn endpoint(&self, signal: &str) -> String {
        format!("http://127.0.0.1:{}/v1/{signal}", self.otlp_http_port)
    }

    /// The hook command, run by Codex through a shell.
    fn hook_command(&self) -> String {
        format!(
            "{} hook codex --port {}",
            shell_word(&self.scry.to_string_lossy()),
            self.hook_port
        )
    }

    /// Each recommended setting, by its key, with whether `config` has it.
    fn checks(&self, config: &Table) -> Box<[SettingCheck]> {
        let otel = config.get("otel").and_then(Value::as_table);
        let exporters = EXPORTERS.map(|(key, signal)| {
            let endpoint =
                otel.and_then(|otel| otel.get(key)?.get("otlp-http")?.get("endpoint")?.as_str());
            check(
                setting_key("otel", key),
                endpoint == Some(&self.endpoint(signal)),
            )
        });
        let prompts = check(
            setting_key("otel", LOG_USER_PROMPT),
            otel.and_then(|otel| otel.get(LOG_USER_PROMPT)?.as_bool()) == Some(true),
        );
        let command = self.hook_command();
        let hooks = HOOK_EVENTS.map(|event| {
            let groups = config
                .get("hooks")
                .and_then(|hooks| hooks.get(event)?.as_array());
            // A synchronous hook holds Codex up, so a handler must be async, except `SessionEnd`'s,
            // which Codex runs synchronously whatever it says.
            let has_recommended_mode = |handler: &Value| {
                event == "SessionEnd" || handler.get("async").and_then(Value::as_bool) == Some(true)
            };
            let is_on = groups.into_iter().flatten().any(|group| {
                let handlers = group.get("hooks").and_then(Value::as_array);
                handlers.into_iter().flatten().any(|handler| {
                    handler.get("command").and_then(Value::as_str) == Some(command.as_str())
                        && has_recommended_mode(handler)
                })
            });
            check(setting_key("hooks", event), is_on)
        });
        exporters
            .into_iter()
            .chain([prompts])
            .chain(hooks)
            .collect()
    }

    /// The `config.toml` text that turns on each of `settings` that is off, and only those.
    fn config_text(&self, settings: &[SettingCheck]) -> String {
        let is_off = |key: String| {
            settings
                .iter()
                .any(|setting| !setting.is_on && *setting.key == *key)
        };
        let exporter = |signal: &str| {
            let mut otlp = Table::new();
            otlp.insert("endpoint".to_owned(), self.endpoint(signal).into());
            otlp.insert("protocol".to_owned(), "binary".into());
            Value::from(Table::from_iter([("otlp-http".to_owned(), otlp.into())]))
        };
        let otel: Table = EXPORTERS
            .iter()
            .map(|(key, signal)| (*key, exporter(signal)))
            .chain([(LOG_USER_PROMPT, true.into())])
            .filter(|(key, _)| is_off(setting_key("otel", key)))
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
        // `async` keeps a hook off Codex's path. `SessionEnd` always waits, up to the timeout,
        // and Codex warns at each start about an `async` it ignores, so it gets none.
        let group = |event: &str| {
            let mut handler = Table::from_iter([
                ("type".to_owned(), "command".into()),
                ("command".to_owned(), self.hook_command().into()),
                ("timeout".to_owned(), HOOK_TIMEOUT_SECONDS.into()),
            ]);
            if event != "SessionEnd" {
                handler.insert("async".to_owned(), true.into());
            }
            let group =
                Table::from_iter([("hooks".to_owned(), Value::Array(vec![handler.into()]))]);
            Value::Array(vec![group.into()])
        };
        let hooks: Table = HOOK_EVENTS
            .iter()
            .filter(|event| is_off(setting_key("hooks", event)))
            .map(|event| ((*event).to_owned(), group(event)))
            .collect();
        let settings: Table = [("otel", otel), ("hooks", hooks)]
            .into_iter()
            .filter(|(_, table)| !table.is_empty())
            .map(|(key, table)| (key.to_owned(), table.into()))
            .collect();
        let settings = toml::to_string(&settings).expect("a table serializes");
        format!(
            "# scry: Codex's OpenTelemetry and hook payloads to the scry agent. Merge into any\n\
             # existing [otel] table, and replace any earlier `scry hook codex` handler rather than\n\
             # adding one beside it; [analytics] stays as it is. Codex runs a new hook only once\n\
             # you trust it under /hooks.\n{settings}"
        )
    }
}

/// Adds each event's hook groups to `config`'s `hooks` table, after any it has.
fn add_hooks(config: &mut Table, events: Table) {
    let Value::Table(hooks) = config
        .entry("hooks")
        .or_insert_with(|| Value::Table(Table::new()))
    else {
        return;
    };
    for (event, groups) in events {
        let Value::Array(groups) = groups else {
            continue;
        };
        if let Value::Array(existing) = hooks
            .entry(event)
            .or_insert_with(|| Value::Array(Vec::new()))
        {
            existing.extend(groups);
        }
    }
}

fn check(key: String, is_on: bool) -> SettingCheck {
    SettingCheck {
        key: key.into(),
        is_on,
    }
}

/// What is installed on `host`: the first Codex binary on `PATH`, its version, and which
/// recommended settings its `config.toml` and `hooks.json` have, each off when the files can't
/// be read or parsed.
pub(crate) async fn detect(host: &HostContext) -> Detection {
    let Some(binary) = host.find_binary(&def().binaries).await else {
        return Detection::default();
    };
    let version = version_output(&binary)
        .await
        .and_then(|printed| parse_version(&printed));
    let home = home(&host.roots);
    let mut config = tokio::fs::read_to_string(home.join("config.toml"))
        .await
        .ok()
        .and_then(|text| text.parse::<Table>().ok())
        .unwrap_or_default();
    // Codex runs the hooks of `hooks.json` too, `{"hooks": {<event>: [<group>]}}`.
    let hooks_file = tokio::fs::read_to_string(home.join("hooks.json"))
        .await
        .ok()
        .and_then(|text| serde_json::from_str::<Table>(&text).ok());
    if let Some(Value::Table(events)) = hooks_file.and_then(|mut file| file.remove("hooks")) {
        add_hooks(&mut config, events);
    }
    Detection {
        install: Install::Found { binary, version },
        settings: AgentTarget::from(host).checks(&config),
    }
}

/// The `config.toml` lines that turn on every recommended setting `detection` found off;
/// nothing when Codex isn't installed or every setting is on.
pub(crate) fn telemetry_plan(host: &HostContext, detection: &Detection) -> TelemetryPlan {
    plan(&AgentTarget::from(host), &home(&host.roots), detection)
}

fn plan(target: &AgentTarget, home: &Path, detection: &Detection) -> TelemetryPlan {
    let is_needed = matches!(detection.install, Install::Found { .. })
        && detection.settings.iter().any(|setting| !setting.is_on);
    if !is_needed {
        return TelemetryPlan::default();
    }
    TelemetryPlan {
        edits: [(
            home.join("config.toml"),
            target.config_text(&detection.settings).into(),
        )]
        .into(),
    }
}

/// The version in what `codex --version` prints (`codex-cli 0.169.0`); `None` for anything else.
fn parse_version(printed: &str) -> Option<HarnessVersion> {
    let (name, version) = printed.trim().split_once(' ')?;
    (name == "codex-cli").then(|| version.parse().ok())?
}

/// `word` as one shell word: unchanged when it holds only safe characters, else single-quoted.
fn shell_word(word: &str) -> String {
    let is_safe = !word.is_empty()
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-+=:@%".contains(&b));
    if is_safe {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt as _;

    use scry_pipeline::Roots;

    use super::*;

    fn target() -> AgentTarget {
        AgentTarget {
            scry: PathBuf::from("/opt/scry tools/scry"),
            otlp_http_port: 24_001,
            hook_port: 24_003,
        }
    }

    fn found() -> Install {
        Install::Found {
            binary: PathBuf::from("/usr/bin/codex"),
            version: None,
        }
    }

    #[test]
    fn the_plan_turns_every_setting_on() {
        let target = target();
        let text = target.config_text(&target.checks(&Table::new()));
        let config: Table = text.parse().expect("the plan is valid TOML");
        let checks = target.checks(&config);
        assert_eq!(checks.len(), 4 + HOOK_EVENTS.len());
        assert!(checks.iter().all(|check| check.is_on), "{checks:?}");
        assert!(text.contains(r#"command = "'/opt/scry tools/scry' hook codex --port 24003""#));
        assert!(text.contains(r#"endpoint = "http://127.0.0.1:24001/v1/traces""#));
        assert!(!text.contains("PreModelRequest"));
        // Codex runs `SessionEnd` synchronously and warns about an `async` key on it.
        for event in HOOK_EVENTS {
            let handler = &config["hooks"][event][0]["hooks"][0];
            let expected = (event != "SessionEnd").then_some(true);
            assert_eq!(
                handler.get("async").and_then(Value::as_bool),
                expected,
                "{event}"
            );
        }
    }

    #[test]
    fn the_rehearsal_starts_from_the_plan_of_an_install_with_nothing_set() {
        let target = AgentTarget {
            scry: PathBuf::from("/srv/rehearsal/.local/bin/scry"),
            otlp_http_port: 4318,
            hook_port: 4319,
        };
        let planned: Table = target
            .config_text(&target.checks(&Table::new()))
            .parse()
            .expect("valid TOML");
        let rehearsed: Table =
            include_str!("../../../../../deploy/sandbox/settings/codex-plan.toml")
                .parse()
                .expect("valid TOML");
        assert_eq!(planned, rehearsed);
    }

    #[test]
    fn settings_elsewhere_are_off() {
        let config: Table = r#"
            [otel]
            exporter = { otlp-http = { endpoint = "http://127.0.0.1:4318/v1/logs", protocol = "binary" } }
            [[hooks.Stop]]
            [[hooks.Stop.hooks]]
            type = "command"
            command = "/usr/bin/other"
        "#
        .parse()
        .expect("valid TOML");
        let checks = target().checks(&config);
        assert!(checks.iter().all(|check| !check.is_on), "{checks:?}");
    }

    #[test]
    fn a_hook_counts_as_on_only_when_it_runs_async_but_session_end_always_does() {
        let target = target();
        let command = target.hook_command();
        let cases = [
            ("PreToolUse", "async = true", true),
            ("PreToolUse", "async = false", false),
            ("PreToolUse", "", false),
            ("SessionEnd", "async = true", true),
            ("SessionEnd", "async = false", true),
            ("SessionEnd", "", true),
        ];
        for (event, setting, is_on) in cases {
            let config: Table = format!(
                "[[hooks.{event}]]\n[[hooks.{event}.hooks]]\ntype = \"command\"\ncommand = \"{command}\"\n{setting}\n"
            )
            .parse()
            .expect("valid TOML");
            let key = setting_key("hooks", event);
            let checks = target.checks(&config);
            let check = checks
                .iter()
                .find(|check| *check.key == *key)
                .expect("a check");
            assert_eq!(check.is_on, is_on, "{event} {setting:?}");
        }
    }

    /// The text the plan adds to `config.toml` for `settings`.
    fn plan_text(target: &AgentTarget, settings: Box<[SettingCheck]>) -> String {
        let detection = Detection {
            install: found(),
            settings,
        };
        let plan = plan(target, Path::new("/codex-home"), &detection);
        let [text] = plan.edits.values().collect::<Vec<_>>()[..] else {
            panic!("one edit")
        };
        text.to_string()
    }

    #[test]
    fn the_plan_text_holds_only_the_settings_found_off() {
        let target = target();
        let text = plan_text(&target, target.checks(&Table::new()));
        let mut config: Table = text.parse().expect("valid TOML");
        assert!(target.checks(&config).iter().all(|check| check.is_on));

        // A config with every setting but the `Stop` hook gets that hook alone, and with it
        // added every setting is on.
        config["hooks"]
            .as_table_mut()
            .expect("a hooks table")
            .remove("Stop");
        let text = plan_text(&target, target.checks(&config));
        let added: Table = text.parse().expect("valid TOML");
        assert_eq!(added.keys().collect::<Vec<_>>(), ["hooks"]);
        assert_eq!(
            added["hooks"]
                .as_table()
                .expect("a hooks table")
                .keys()
                .collect::<Vec<_>>(),
            ["Stop"]
        );
        assert!(text.contains("[[hooks.Stop]]"));
        let pasted = format!("{}\n{text}", toml::to_string(&config).expect("serializes"));
        let pasted: Table = pasted.parse().expect("the pasted config is valid TOML");
        assert!(target.checks(&pasted).iter().all(|check| check.is_on));
    }

    #[test]
    fn the_plan_adds_text_only_where_a_setting_is_off() {
        let target = target();
        let home = Path::new("/h/.codex");
        let all_on = target.checks(
            &target
                .config_text(&target.checks(&Table::new()))
                .parse()
                .expect("valid TOML"),
        );
        let one_off = all_on
            .iter()
            .map(|setting| {
                check(
                    setting.key.to_string(),
                    setting.key.as_ref() != "hooks.Stop",
                )
            })
            .collect();
        let cases = [
            (found(), all_on, false),
            (found(), one_off, true),
            (Install::Absent, Box::default(), false),
        ];
        let config = home.join("config.toml");
        for (install, settings, is_planned) in cases {
            let detection = Detection { install, settings };
            let plan = plan(&target, home, &detection);
            let expected = if is_planned { vec![&config] } else { vec![] };
            assert_eq!(
                plan.edits.keys().collect::<Vec<_>>(),
                expected,
                "{detection:?}"
            );
        }
    }

    #[test]
    fn a_shell_word_survives_the_shell() {
        let cases = [
            ("/usr/local/bin/scry", "/usr/local/bin/scry"),
            ("/a b/scry", "'/a b/scry'"),
            ("/it's/scry", r"'/it'\''s/scry'"),
            ("", "''"),
        ];
        for (word, expected) in cases {
            assert_eq!(shell_word(word), expected);
        }
    }

    /// An executable script at `path` that prints `stdout`.
    fn script(path: &Path, stdout: &str) {
        fs::write(path, format!("#!/bin/sh\necho '{stdout}'\n")).expect("writes");
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }

    #[tokio::test]
    async fn detection_finds_the_binary_its_version_and_its_settings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).expect("creates");
        script(&bin.join("codex"), "codex-cli 0.169.0");
        let host = HostContext {
            roots: Roots::new(dir.path().to_owned(), |_| None, Some(dir.path().to_owned())),
            search_path: Box::new([dir.path().join("missing"), bin.clone()]),
            scry_binary: PathBuf::from("/opt/scry tools/scry"),
            otlp_http_port: 24_001,
            hook_port: 24_003,
        };
        // The config holds the plan's own text; a worktree site resolves Codex's home to
        // `<worktree>/codex`.
        let all_off = Detection {
            install: found(),
            settings: AgentTarget::from(&host).checks(&Table::new()),
        };
        let plan = telemetry_plan(&host, &all_off);
        let config = dir.path().join("codex/config.toml");
        let [(path, text)] = plan.edits.iter().collect::<Vec<_>>()[..] else {
            panic!("one edit")
        };
        assert_eq!(path, &config);
        assert!(text.contains(r#"command = "'/opt/scry tools/scry' hook codex --port 24003""#));
        assert!(text.contains(r#"endpoint = "http://127.0.0.1:24001/v1/logs""#));
        fs::create_dir_all(dir.path().join("codex")).expect("creates");
        fs::write(&config, &**text).expect("writes");

        let detection = detect(&host).await;
        assert_eq!(
            detection.install,
            Install::Found {
                binary: bin.join("codex"),
                version: Some("0.169.0".parse().expect("valid")),
            }
        );
        assert!(detection.settings.iter().all(|setting| setting.is_on));
    }

    #[tokio::test]
    async fn detection_takes_the_first_executable_file_on_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let create_folder = |name: &str| {
            let path = dir.path().join(name);
            fs::create_dir_all(&path).expect("creates");
            path
        };
        // A `codex` that isn't executable, then a folder named `codex`, then the binary.
        let unexecutable = create_folder("unexecutable");
        fs::write(unexecutable.join("codex"), "").expect("writes");
        fs::set_permissions(
            unexecutable.join("codex"),
            fs::Permissions::from_mode(0o644),
        )
        .expect("chmod");
        let folder_named_codex = create_folder("folder");
        fs::create_dir_all(folder_named_codex.join("codex")).expect("creates");
        let bin = create_folder("bin");
        script(&bin.join("codex"), "codex-cli 0.169.0");
        let host = HostContext {
            roots: Roots::new(dir.path().to_owned(), |_| None, None),
            search_path: Box::new([unexecutable, folder_named_codex, bin.clone()]),
            scry_binary: PathBuf::from("/opt/scry"),
            otlp_http_port: 4318,
            hook_port: 4319,
        };
        assert_eq!(
            host.find_binary(&def().binaries).await,
            Some(bin.join("codex"))
        );
    }

    #[tokio::test]
    async fn detection_reads_hooks_from_hooks_json_too() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).expect("creates");
        script(&bin.join("codex"), "codex-cli 0.169.0");
        let host = HostContext {
            roots: Roots::new(dir.path().to_owned(), |_| None, Some(dir.path().to_owned())),
            search_path: Box::new([bin]),
            scry_binary: PathBuf::from("/opt/scry"),
            otlp_http_port: 4318,
            hook_port: 4319,
        };
        // `config.toml` holds the plan's `[otel]`, and `hooks.json` its hooks.
        let target = AgentTarget::from(&host);
        let mut plan: Table = target
            .config_text(&target.checks(&Table::new()))
            .parse()
            .expect("valid TOML");
        let hooks = plan.remove("hooks").expect("the plan has hooks");
        let home = dir.path().join("codex");
        fs::create_dir_all(&home).expect("creates");
        fs::write(
            home.join("config.toml"),
            toml::to_string(&plan).expect("serializes"),
        )
        .expect("writes");
        let hooks_file = serde_json::json!({ "hooks": hooks });
        fs::write(home.join("hooks.json"), hooks_file.to_string()).expect("writes");

        let detection = detect(&host).await;
        assert!(
            detection.settings.iter().all(|setting| setting.is_on),
            "{:?}",
            detection.settings
        );
    }

    #[tokio::test]
    async fn detection_reports_what_it_cannot_find_as_absent_or_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let host = |search_path: Box<[PathBuf]>| HostContext {
            roots: Roots::new(dir.path().to_owned(), |_| None, Some(dir.path().to_owned())),
            search_path,
            scry_binary: PathBuf::from("/opt/scry"),
            otlp_http_port: 4318,
            hook_port: 4319,
        };
        assert_eq!(
            detect(&host(Box::new([dir.path().to_owned()]))).await,
            Detection::default()
        );

        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).expect("creates");
        script(&bin.join("codex"), "something else");
        fs::create_dir_all(dir.path().join("codex")).expect("creates");
        fs::write(dir.path().join("codex/config.toml"), "not = [toml").expect("writes");
        let detection = detect(&host(Box::new([bin.clone()]))).await;
        assert_eq!(
            detection.install,
            Install::Found {
                binary: bin.join("codex"),
                version: None
            }
        );
        assert!(detection.settings.iter().all(|setting| !setting.is_on));
    }
}
