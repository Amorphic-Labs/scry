//! The telemetry plan: the settings scry recommends, as `settings.json` lines a person adds.
//! Shown, never applied (`REVIEW_RULES.md` rule 7).

use std::path::{Path, PathBuf};

use scry_pipeline::{Detection, HostContext, TelemetryPlan};
use scry_schema::{ExtId, HarnessKind};
use serde_json::{Map, Value, json};

use super::config_dir;

/// The `env` key that puts prompt text in Claude Code's `user_prompt` events.
pub(crate) const LOG_USER_PROMPTS: &str = "OTEL_LOG_USER_PROMPTS";

/// The `env` keys the plan turns on, with their values: OTel metrics, events and enhanced
/// traces to the agent's OTLP/HTTP receiver on `otlp_http_port`, with prompts, responses, tool
/// details and content, raw API bodies, and the repository remote.
pub(super) fn recommended_env(otlp_http_port: u16) -> [(&'static str, String); 13] {
    [
        ("CLAUDE_CODE_ENABLE_TELEMETRY", "1".to_owned()),
        ("CLAUDE_CODE_ENHANCED_TELEMETRY_BETA", "1".to_owned()),
        ("OTEL_METRICS_EXPORTER", "otlp".to_owned()),
        ("OTEL_LOGS_EXPORTER", "otlp".to_owned()),
        ("OTEL_TRACES_EXPORTER", "otlp".to_owned()),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf".to_owned()),
        (
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            format!("http://127.0.0.1:{otlp_http_port}"),
        ),
        (LOG_USER_PROMPTS, "1".to_owned()),
        ("OTEL_LOG_ASSISTANT_RESPONSES", "1".to_owned()),
        ("OTEL_LOG_TOOL_DETAILS", "1".to_owned()),
        ("OTEL_LOG_TOOL_CONTENT", "1".to_owned()),
        ("OTEL_LOG_RAW_API_BODIES", "1".to_owned()),
        // A session's Project comes only from a captured remote, and this is Claude Code's only one.
        ("OTEL_METRICS_INCLUDE_REPOSITORY", "1".to_owned()),
    ]
}

/// The hook events `scry hook claude-code` runs on: the session, prompt, tool, permission,
/// subagent and compaction events whose facts scry reads. Left out of 2.1.325's 33:
/// `WorktreeCreate` and `WorktreeRemove`, whose command hook replaces Claude Code's own
/// worktree handling; `Elicitation`, `ElicitationResult` and `UserPromptExpansion`, whose hooks
/// answer or change input; and the configuration, file-watch and team events no feature reads.
pub(crate) const HOOK_EVENTS: [&str; 15] = [
    "SessionStart",
    "SessionEnd",
    "UserPromptSubmit",
    "Stop",
    "StopFailure",
    "Notification",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "PermissionDenied",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
];

/// The longest a hook may run, in seconds, so even a hung `scry hook` never holds a session
/// longer; the hook itself gives up after 2 s.
const HOOK_TIMEOUT_SECONDS: u64 = 5;

/// What `scry hook` is called with, after the binary, for the hook receiver on `hook_port`.
/// The port is always named, so no harness repeats the agent's default.
pub(super) fn hook_arguments(hook_port: u16) -> String {
    format!("hook claude-code --port {hook_port}")
}

/// Whether hook command `command` runs `scry hook claude-code` as a plan writes it, on any port:
/// one word naming a binary called `scry`, then the hook's arguments, and nothing else.
pub(crate) fn is_scry_hook(command: &str) -> bool {
    let command = command.trim_end();
    let Some(port) = command
        .rsplit_once(' ')
        .and_then(|(_, port)| port.parse().ok())
    else {
        return false;
    };
    command
        .strip_suffix(&format!(" {}", hook_arguments(port)))
        .and_then(shell_path)
        .is_some_and(|binary| Path::new(&binary).file_name() == Some("scry".as_ref()))
}

/// `settings.json` in the config folder `host` resolves.
pub(super) fn settings_path(host: &HostContext) -> PathBuf {
    host.roots
        .resolve(&ExtId::from(&HarnessKind::ClaudeCode), &config_dir())
        .join("settings.json")
}

/// The plan for the settings `detection` found off on `host`, with hook commands running
/// `host`'s scry binary; empty when every recommended setting is on.
pub(crate) fn telemetry_plan(host: &HostContext, detection: &Detection) -> TelemetryPlan {
    let is_off = |key: &str| {
        !detection
            .settings
            .iter()
            .any(|check| check.is_on && &*check.key == key)
    };
    let env: Map<String, Value> = recommended_env(host.otlp_http_port)
        .into_iter()
        .filter(|(key, _)| is_off(key))
        .map(|(key, value)| (key.to_owned(), value.into()))
        .collect();
    let command = format!(
        "{} {}",
        shell_word(&host.scry_binary),
        hook_arguments(host.hook_port)
    );
    let hooks: Map<String, Value> = HOOK_EVENTS
        .into_iter()
        .filter(|event| is_off(&hook_key(event)))
        .map(|event| {
            let hook =
                json!({ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_SECONDS });
            (event.to_owned(), json!([{ "hooks": [hook] }]))
        })
        .collect();

    let mut settings = Map::new();
    if !env.is_empty() {
        settings.insert("env".to_owned(), env.into());
    }
    if !hooks.is_empty() {
        settings.insert("hooks".to_owned(), hooks.into());
    }
    if settings.is_empty() {
        return TelemetryPlan::default();
    }
    let text = serde_json::to_string_pretty(&settings).expect("JSON values serialize");
    TelemetryPlan {
        edits: [(settings_path(host), text.into())].into(),
    }
}

/// `path` as one word of the shell Claude Code runs a command hook in: as it is when it is a
/// plain word, else single-quoted, each `'` written as `'\''`.
pub(crate) fn shell_word(path: &Path) -> String {
    let text = path.display().to_string();
    if is_plain_word(&text) {
        text
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

/// The path one shell word `word` names, as [`shell_word`] writes a path: bare, or
/// single-quoted with each `'` written as `'\''`; `None` for anything else, such as two words
/// or a shell operator.
pub(crate) fn shell_path(word: &str) -> Option<String> {
    if is_plain_word(word) {
        return Some(word.to_owned());
    }
    let quoted = word.strip_prefix('\'')?.strip_suffix('\'')?;
    let pieces: Vec<&str> = quoted.split(r"'\''").collect();
    pieces
        .iter()
        .all(|piece| !piece.contains('\''))
        .then(|| pieces.join("'"))
}

/// Whether `text` is a shell word as it is: non-empty, and only `[A-Za-z0-9_./-]`.
fn is_plain_word(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./-".contains(&byte))
}

/// The detection key of the hook on `event`.
pub(super) fn hook_key(event: &str) -> String {
    format!("hooks.{event}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn scrys_hook_command_is_told_from_other_commands_on_any_port() {
        for command in [
            "/opt/scry/bin/scry hook claude-code --port 14319",
            "scry hook claude-code --port 1 ",
        ] {
            assert!(super::is_scry_hook(command), "{command}");
        }
        for command in [
            "./lint.sh",
            "scry hook codex --port 14319",
            "scry hook claude-code --port x",
            "scry hook claude-code",
            "hook claude-code --port 14319",
            // Another command first, or a binary of another name.
            "./lint.sh && scry hook claude-code --port 14319",
            "./lint.sh; scry hook claude-code --port 14319",
            "echo hook claude-code --port 14319",
            "/opt/scry/bin/scryer hook claude-code --port 14319",
            "'/opt/scry/bin/scry hook claude-code --port 14319",
            "'/opt/it's/scry' hook claude-code --port 14319",
            " hook claude-code --port 14319",
        ] {
            assert!(!super::is_scry_hook(command), "{command}");
        }
    }

    #[test]
    fn every_hook_command_a_plan_writes_is_scrys() {
        for binary in [
            "/opt/scry/bin/scry",
            "/opt/scry-1.0/bin_x/scry",
            "/opt/Application Support/scry",
            "/opt/it's/scry",
            "/opt/$HOME;x && y/scry",
            "/opt/a'/scry",
            "scry",
        ] {
            let plan = telemetry_plan(&host(binary), &detection(&[]));
            let command = planned(&plan)["hooks"]["Stop"][0]["hooks"][0]["command"].clone();
            let command = command.as_str().expect("a command");
            assert!(super::is_scry_hook(command), "{command}");
        }
    }

    use scry_pipeline::{Roots, SettingCheck};

    use super::*;

    /// A host whose config folder is `/srv/person/.claude`, its scry at `scry_binary`, and
    /// its agent on ports 14318 and 14319.
    fn host(scry_binary: &str) -> HostContext {
        HostContext {
            roots: Roots::new(PathBuf::from("/srv/person"), |_| None, None),
            search_path: Box::new([]),
            scry_binary: PathBuf::from(scry_binary),
            otlp_http_port: 14318,
            hook_port: 14319,
        }
    }

    fn detection(on: &[&str]) -> Detection {
        let keys = recommended_env(0)
            .into_iter()
            .map(|(key, _)| key.to_owned())
            .chain(HOOK_EVENTS.into_iter().map(hook_key));
        Detection {
            install: scry_pipeline::Install::Absent,
            settings: keys
                .map(|key| SettingCheck {
                    is_on: on.contains(&key.as_str()),
                    key: key.into(),
                })
                .collect(),
        }
    }

    /// The settings a plan adds to the host's `settings.json`.
    fn planned(plan: &TelemetryPlan) -> Value {
        let text = &plan.edits[Path::new("/srv/person/.claude/settings.json")];
        serde_json::from_str(text).expect("valid JSON")
    }

    #[test]
    fn the_plan_adds_every_setting_found_off_naming_the_hosts_binary_and_ports() {
        let plan = telemetry_plan(&host("/opt/scry/bin/scry"), &detection(&[]));
        let settings = planned(&plan);

        assert_eq!(settings["env"]["CLAUDE_CODE_ENABLE_TELEMETRY"], "1");
        assert_eq!(
            settings["env"]["OTEL_EXPORTER_OTLP_ENDPOINT"],
            "http://127.0.0.1:14318"
        );
        assert_eq!(settings["env"].as_object().map(Map::len), Some(13));
        let hooks = settings["hooks"].as_object().expect("hooks");
        assert_eq!(hooks.len(), 15);
        assert!(!hooks.contains_key("WorktreeCreate"));
        assert_eq!(
            settings["hooks"]["Stop"],
            json!([{ "hooks": [{
                "type": "command",
                "command": "/opt/scry/bin/scry hook claude-code --port 14319",
                "timeout": 5,
            }] }])
        );
    }

    #[test]
    fn the_rehearsal_starts_from_the_plan_of_an_install_with_nothing_set() {
        let host = HostContext {
            otlp_http_port: 4318,
            hook_port: 4319,
            ..host("/srv/rehearsal/.local/bin/scry")
        };
        let rehearsed: Value = serde_json::from_str(include_str!(
            "../../../../../deploy/sandbox/settings/claude-plan.json"
        ))
        .expect("valid JSON");
        assert_eq!(planned(&telemetry_plan(&host, &detection(&[]))), rehearsed);
    }

    #[test]
    fn a_binary_path_the_shell_would_split_is_quoted() {
        let cases = [
            ("/opt/scry/bin/scry", "/opt/scry/bin/scry"),
            ("/opt/scry-1.0/bin_x/scry", "/opt/scry-1.0/bin_x/scry"),
            (
                "/opt/Application Support/scry",
                "'/opt/Application Support/scry'",
            ),
            ("/opt/it's/scry", r"'/opt/it'\''s/scry'"),
            ("/opt/$HOME;x/scry", "'/opt/$HOME;x/scry'"),
        ];
        for (path, word) in cases {
            assert_eq!(shell_word(Path::new(path)), word, "{path}");
        }
        let plan = telemetry_plan(&host("/opt/Application Support/scry"), &detection(&[]));
        assert_eq!(
            planned(&plan)["hooks"]["Stop"][0]["hooks"][0]["command"],
            "'/opt/Application Support/scry' hook claude-code --port 14319"
        );
    }

    #[test]
    fn the_plan_leaves_out_what_is_on_and_is_empty_when_all_is() {
        let host = host("/bin/scry");
        let plan = telemetry_plan(
            &host,
            &detection(&["CLAUDE_CODE_ENABLE_TELEMETRY", "hooks.Stop"]),
        );
        let settings = planned(&plan);
        assert!(
            settings["env"]
                .get("CLAUDE_CODE_ENABLE_TELEMETRY")
                .is_none()
        );
        assert!(settings["hooks"].get("Stop").is_none());
        assert!(settings["hooks"].get("SessionEnd").is_some());

        let keys: Vec<String> = recommended_env(0)
            .into_iter()
            .map(|(key, _)| key.to_owned())
            .chain(HOOK_EVENTS.into_iter().map(hook_key))
            .collect();
        let all_on: Vec<&str> = keys.iter().map(String::as_str).collect();
        assert_eq!(
            telemetry_plan(&host, &detection(&all_on)),
            TelemetryPlan::default()
        );
    }
}
