//! Detection: the def's binary on `PATH`, the version it reports, and which of the plan's
//! settings `settings.json` already has. Reads only.

use scry_pipeline::{Detection, HostContext, Install, SettingCheck, version_output};
use scry_schema::HarnessVersion;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::def;
use super::plan::{HOOK_EVENTS, hook_arguments, hook_key, recommended_env, settings_path};

pub(crate) async fn detect(host: &HostContext) -> Detection {
    let install = match host.find_binary(&def().binaries).await {
        Some(binary) => Install::Found {
            version: version_output(&binary)
                .await
                .and_then(|printed| parse_version(&printed)),
            binary,
        },
        None => Install::Absent,
    };
    let settings = tokio::fs::read(settings_path(host))
        .await
        .unwrap_or_default();
    Detection {
        install,
        settings: setting_checks(&settings, host),
    }
}

/// The version `claude --version` prints first (`2.1.312 (Claude Code)`); `None` for
/// anything else.
fn parse_version(printed: &str) -> Option<HarnessVersion> {
    let first = printed.split_whitespace().next()?;
    first
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| first.parse().ok())?
}

/// The parts of `settings.json` detection reads.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Settings {
    env: Map<String, Value>,
    hooks: Map<String, Value>,
}

/// Each recommended setting and whether `settings` (the bytes of `settings.json`, empty when
/// missing) has it as `host`'s plan writes it: an `env` key at its recommended value, or a hook
/// on the event that runs `scry hook claude-code` on `host`'s hook port.
fn setting_checks(settings: &[u8], host: &HostContext) -> Box<[SettingCheck]> {
    let settings = serde_json::from_slice::<Settings>(settings).unwrap_or_default();
    let env_checks = recommended_env(host.otlp_http_port)
        .into_iter()
        .map(|(key, value)| SettingCheck {
            key: key.into(),
            is_on: settings.env.get(key).and_then(Value::as_str) == Some(value.as_str()),
        });
    let arguments = hook_arguments(host.hook_port);
    let hook_checks = HOOK_EVENTS.into_iter().map(|event| SettingCheck {
        key: hook_key(event).into(),
        is_on: settings
            .hooks
            .get(event)
            .is_some_and(|matchers| runs_scry_hook(matchers, &arguments)),
    });
    env_checks.chain(hook_checks).collect()
}

/// Whether one event's matcher groups hold a command hook whose command ends in `arguments`
/// in a group that matches every tool, as the plan writes it; a group for some tools leaves
/// the rest unhooked. A command that wraps scry's still sends the event, so it counts: a plan
/// that offered the hook again would send each event twice.
fn runs_scry_hook(matchers: &Value, arguments: &str) -> bool {
    matchers
        .as_array()
        .into_iter()
        .flatten()
        .filter(|group| {
            group
                .get("matcher")
                .is_none_or(|matcher| matches!(matcher.as_str(), Some("" | "*" | ".*")))
        })
        .filter_map(|group| group.get("hooks")?.as_array())
        .flatten()
        .filter(|hook| hook.get("type").and_then(Value::as_str) == Some("command"))
        .filter_map(|hook| hook.get("command")?.as_str())
        .any(|command| command.trim_end().ends_with(arguments))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use proptest::prelude::*;
    use scry_pipeline::Roots;
    use serde_json::json;

    use super::*;
    use crate::capture::write_executable;

    /// A host over `home` searching `search_path`, its agent on ports 14318 and 14319.
    fn host(home: &Path, search_path: Box<[PathBuf]>) -> HostContext {
        HostContext {
            roots: Roots::new(home.to_owned(), |_| None, None),
            search_path,
            scry_binary: PathBuf::from("/x/scry"),
            otlp_http_port: 14318,
            hook_port: 14319,
        }
    }

    #[tokio::test]
    async fn detection_finds_the_first_claude_on_path_its_version_and_settings() {
        let home = tempfile::tempdir().expect("tempdir");
        let (empty, bin, later) = (
            home.path().join("a"),
            home.path().join("b"),
            home.path().join("c"),
        );
        for folder in [&empty, &bin, &later] {
            std::fs::create_dir(folder).expect("creates");
        }
        // A non-executable file comes first and is passed over.
        std::fs::write(empty.join("claude"), "").expect("writes");
        write_executable(
            &bin.join("claude"),
            "#!/bin/sh\necho '2.1.312 (Claude Code)'\n",
        );
        write_executable(&later.join("claude"), "#!/bin/sh\necho '9.9.9'\n");
        let config = home.path().join(".claude");
        std::fs::create_dir(&config).expect("creates");
        // The endpoint and one hook name this host's ports; another hook names another port.
        let settings = r#"{"env":{"CLAUDE_CODE_ENABLE_TELEMETRY":"1","OTEL_LOGS_EXPORTER":"console",
                   "OTEL_EXPORTER_OTLP_ENDPOINT":"http://127.0.0.1:14318"},
            "hooks":{"Stop":[{"hooks":[{"type":"command","command":"/x/scry hook claude-code --port 14319"}]}],
                     "SessionStart":[{"hooks":[{"type":"command","command":"/x/scry hook claude-code --port 4319"}]}],
                     "SessionEnd":[{"hooks":[{"type":"command","command":"other"}]}]},
            "model":"opus"}"#;
        std::fs::write(config.join("settings.json"), settings).expect("writes");
        let host = host(home.path(), Box::new([empty, bin.clone(), later]));

        let detection = detect(&host).await;

        assert_eq!(
            detection.install,
            Install::Found {
                binary: bin.join("claude"),
                version: Some("2.1.312".parse().expect("a valid version")),
            }
        );
        let on: Vec<&str> = detection
            .settings
            .iter()
            .filter(|check| check.is_on)
            .map(|check| &*check.key)
            .collect();
        assert_eq!(
            on,
            [
                "CLAUDE_CODE_ENABLE_TELEMETRY",
                "OTEL_EXPORTER_OTLP_ENDPOINT",
                "hooks.Stop"
            ]
        );
        assert_eq!(detection.settings.len(), 28);
    }

    #[tokio::test]
    async fn no_binary_and_no_settings_detect_as_absent_and_off() {
        let home = tempfile::tempdir().expect("tempdir");
        let host = host(home.path(), Box::new([home.path().join("missing")]));
        let detection = detect(&host).await;
        assert_eq!(detection.install, Install::Absent);
        assert!(detection.settings.iter().all(|check| !check.is_on));
    }

    #[tokio::test]
    async fn each_folder_is_searched_for_every_name_before_the_next() {
        let home = tempfile::tempdir().expect("tempdir");
        let (first, second) = (home.path().join("a"), home.path().join("b"));
        for folder in [&first, &second] {
            std::fs::create_dir(folder).expect("creates");
        }
        write_executable(&first.join("claude-next"), "#!/bin/sh\n");
        write_executable(&second.join("claude"), "#!/bin/sh\n");
        let names: [Box<str>; 2] = ["claude".into(), "claude-next".into()];

        let found = host(home.path(), Box::new([first.clone(), second]))
            .find_binary(&names)
            .await;

        assert_eq!(found, Some(first.join("claude-next")));
    }

    #[test]
    fn only_a_command_hook_for_every_tool_counts_as_on() {
        let command = "/x/scry hook claude-code --port 14319";
        let cases = [
            (
                "no matcher",
                json!([{ "hooks": [{ "type": "command", "command": command }] }]),
                true,
            ),
            (
                "empty matcher",
                json!([{ "matcher": "", "hooks": [{ "type": "command", "command": command }] }]),
                true,
            ),
            (
                "every tool",
                json!([{ "matcher": "*", "hooks": [{ "type": "command", "command": command }] }]),
                true,
            ),
            (
                "every tool, as a regex",
                json!([{ "matcher": ".*", "hooks": [{ "type": "command", "command": command }] }]),
                true,
            ),
            (
                "one tool",
                json!([{ "matcher": "Bash", "hooks": [{ "type": "command", "command": command }] }]),
                false,
            ),
            (
                "not a command hook",
                json!([{ "hooks": [{ "type": "prompt", "command": command }] }]),
                false,
            ),
            (
                "no type",
                json!([{ "hooks": [{ "command": command }] }]),
                false,
            ),
            (
                "another command",
                json!([{ "hooks": [{ "type": "command", "command": "other" }] }]),
                false,
            ),
            (
                "scry's hook after another command",
                json!([{ "hooks": [{
                    "type": "command",
                    "command": "./lint.sh && scry hook claude-code --port 14319",
                }] }]),
                true,
            ),
            (
                "one group of several",
                json!([
                    { "matcher": "Bash", "hooks": [{ "type": "command", "command": "other" }] },
                    { "hooks": [{ "type": "command", "command": command }] },
                ]),
                true,
            ),
        ];
        for (case, matchers, is_on) in cases {
            assert_eq!(
                runs_scry_hook(&matchers, &hook_arguments(14319)),
                is_on,
                "{case}"
            );
        }
    }

    #[test]
    fn only_a_dotted_number_is_a_version() {
        let parsed = |text: &str| parse_version(text).map(|version| version.as_str().to_owned());
        assert_eq!(
            parsed("2.1.312 (Claude Code)\n"),
            Some("2.1.312".to_owned())
        );
        assert_eq!(parsed("10\n"), Some("10".to_owned()));
        for text in ["", "Claude Code 2.1.312", "2..1", "2.1.x", "\n"] {
            assert_eq!(parsed(text), None, "{text:?}");
        }
        let host = host(Path::new("/srv/person"), Box::new([]));
        assert!(
            setting_checks(b"not json", &host)
                .iter()
                .all(|check| !check.is_on)
        );
    }

    proptest! {
        #[test]
        fn any_printed_text_parses_without_panicking(printed in "\\PC*") {
            if let Some(version) = parse_version(&printed) {
                let is_dotted_number = version.as_str().split('.').all(|part| {
                    !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                });
                prop_assert!(is_dotted_number, "{}", version.as_str());
            }
        }
    }
}
