//! Whether a user-role message is context Codex wrote into the conversation, not a person's
//! input, as Codex itself decides at `rust-v0.165.0`: `is_contextual_user_message_content`
//! (`core/src/event_mapping.rs:64-66`), which marks a message by its text parts' fragment
//! markers (`core/src/context/contextual_user_message.rs:24-39`, `:92-97`).

use serde::Deserialize;
use serde_json::Value;

/// Whether any text part of a user-role message's `content` is a fragment Codex injected: AGENTS.md,
/// the environment, a skill, a shell command a person ran, an aborted turn, a notification, hidden
/// context, a legacy warning, or a hook's prompt.
pub(super) fn is_contextual_user_message(content: &[Value]) -> bool {
    // `is_contextual_user_fragment` reads only `input_text` parts.
    content
        .iter()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("input_text"))
        .filter_map(|part| part.get("text")?.as_str())
        .any(|text| is_hook_prompt(text) || MATCHERS.iter().any(|matches| matches(text)))
}

/// `CONTEXTUAL_USER_FRAGMENT_MATCHERS`, in Codex's order, and what older versions injected.
const MATCHERS: [fn(&str) -> bool; 14] = [
    // `UserInstructions` (`core/src/context/user_instructions.rs:30-32`).
    |text| is_marked("# AGENTS.md instructions", "</INSTRUCTIONS>", text),
    // Its older form (0.46.0: protocol/src/protocol.rs:34-35), which Codex no longer matches.
    |text| is_marked("<user_instructions>", "</user_instructions>", text),
    // `EnvironmentsState` (`protocol/src/protocol.rs:126-127`).
    |text| is_marked("<environment_context>", "</environment_context>", text),
    is_additional_context,
    // `AgentMessageBoardNotification` (`core/src/context/agent_message_board_notification.rs:21-26`).
    |text| {
        is_marked(
            "<agent_message_board_notification>",
            "</agent_message_board_notification>",
            text,
        )
    },
    // `is_skill_prompt_fragment`, `SkillInstructions` (`ext/skills/src/fragments.rs:104-106`).
    |text| is_marked("<skill>", "</skill>", text),
    // `UserShellCommand` (`core/src/context/user_shell_command.rs:45-47`).
    |text| is_marked("<user_shell_command>", "</user_shell_command>", text),
    // `TurnAborted` (`core/src/context/turn_aborted.rs:35-37`).
    |text| is_marked("<turn_aborted>", "</turn_aborted>", text),
    // `SubagentNotification` (`core/src/context/subagent_notification.rs:36-38`).
    |text| is_marked("<subagent_notification>", "</subagent_notification>", text),
    is_internal_context,
    // `RecommendedPluginsInstructions` (`core/src/context/recommended_plugins_instructions.rs:44-46`).
    |text| is_marked("<recommended_plugins>", "</recommended_plugins>", text),
    // The legacy warnings (`core/src/context/legacy_*_warning.rs:27-31`).
    |text| {
        text.trim().starts_with(
            "Warning: The maximum number of unified exec processes you can keep open is",
        )
    },
    |text| {
        let trimmed = text.trim();
        trimmed.starts_with("Warning: apply_patch was requested via ")
            && trimmed.ends_with("Use the apply_patch tool instead of exec_command.")
    },
    |text| {
        text.trim().starts_with(
            "Warning: Your account was flagged for potentially high-risk cyber activity",
        )
    },
];

/// Whether `text`, without its surrounding whitespace, opens with `start` and closes with `end`,
/// ASCII case aside (`matches_marked_text`, `context-fragments/src/fragment.rs:163-177`).
fn is_marked(start: &str, end: &str, text: &str) -> bool {
    let trimmed = text.trim();
    let starts = trimmed
        .get(..start.len())
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(start));
    let ends = trimmed
        .get(trimmed.len().saturating_sub(end.len())..)
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(end));
    starts && ends
}

/// `AdditionalContextUserFragment::matches_text`: `<external_KEY>…</external_KEY>`
/// (`context-fragments/src/additional_context.rs:44-55`).
fn is_additional_context(text: &str) -> bool {
    text.trim()
        .strip_prefix("<external_")
        .and_then(|rest| rest.split_once('>'))
        .is_some_and(|(key, value_and_close)| {
            value_and_close.ends_with(&format!("</external_{key}>"))
        })
}

/// `InternalModelContextFragment::matches_text`: a legacy goal context, or
/// `<codex_internal_context source="SOURCE">…</codex_internal_context>` with a source of
/// `[a-z][a-z0-9_]*` (`core/src/context/internal_model_context.rs:98-136`).
fn is_internal_context(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.starts_with("<goal_context>") && trimmed.ends_with("</goal_context>") {
        return true;
    }
    let Some((source, body_and_close)) = trimmed
        .strip_prefix("<codex_internal_context source=\"")
        .and_then(|rest| rest.split_once("\">"))
    else {
        return false;
    };
    let mut characters = source.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_lowercase())
        && characters.all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '_'
        })
        && body_and_close.ends_with("</codex_internal_context>")
}

/// `parse_hook_prompt_fragment` (`protocol/src/items.rs:735-743`): `text` parses as a
/// `HookPromptXml` whose run id isn't blank.
fn is_hook_prompt(text: &str) -> bool {
    quick_xml::de::from_str::<HookPromptXml>(text.trim())
        .is_ok_and(|prompt| !prompt.hook_run_id.trim().is_empty())
}

/// A hook's prompt as Codex writes it into a user message: `<hook_prompt hook_run_id="…">…`
/// (`HookPromptXml`, `protocol/src/items.rs:120-127`).
#[derive(Deserialize)]
#[serde(rename = "hook_prompt")]
struct HookPromptXml {
    #[serde(rename = "@hook_run_id")]
    hook_run_id: String,
    #[expect(
        dead_code,
        reason = "Codex's shape requires the text, which nothing here reads"
    )]
    #[serde(rename = "$text")]
    text: String,
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_message_is_contextual_when_a_text_part_is_a_fragment_codex_injected() {
        let cases = [
            ("Rename the helper.", false),
            (
                "# AGENTS.md instructions for /work\n\n<INSTRUCTIONS>\nBe brief.\n</INSTRUCTIONS>",
                true,
            ),
            (
                "  <ENVIRONMENT_CONTEXT>\n  <cwd>/work</cwd>\n</environment_context>\n",
                true,
            ),
            (
                "<user_instructions>\n\nBe brief.\n\n</user_instructions>",
                true,
            ),
            ("<external_t3_code>Runtime.</external_t3_code>", true),
            ("<external_a>Mismatched.</external_b>", false),
            ("<skill>\n<name>pdf</name>\n</skill>", true),
            ("<user_shell_command>ls</user_shell_command>", true),
            ("<turn_aborted>\nInterrupted.\n</turn_aborted>", true),
            ("<subagent_notification>Done.</subagent_notification>", true),
            (
                "<agent_message_board_notification>Hi.</agent_message_board_notification>",
                true,
            ),
            (
                "<codex_internal_context source=\"goals\">\nKeep going.\n</codex_internal_context>",
                true,
            ),
            (
                "<codex_internal_context source=\"Goals\">\nKeep going.\n</codex_internal_context>",
                false,
            ),
            (
                "<codex_internal_context source=\"goal_2\">\nKeep going.\n</codex_internal_context>",
                true,
            ),
            (
                "<codex_internal_context source=\"goal-2\">\nKeep going.\n</codex_internal_context>",
                false,
            ),
            ("<goal_context>Ship it.</goal_context>", true),
            // A fragment needs both its opening and its closing marker.
            ("<goal_context>Ship it.", false),
            ("<skill>\nUse the pdf skill.", false),
            ("Use the pdf skill.\n</skill>", false),
            (
                "<recommended_plugins>\n- Docs\n</recommended_plugins>",
                true,
            ),
            (
                "Warning: The maximum number of unified exec processes you can keep open is 8.",
                true,
            ),
            (
                "Warning: apply_patch was requested via exec_command. Use the apply_patch tool instead of exec_command.",
                true,
            ),
            (
                "Warning: apply_patch was requested via exec_command, and it worked.",
                false,
            ),
            (
                "Warning: Your account was flagged for potentially high-risk cyber activity.",
                true,
            ),
            // A person who writes a tag mid-message wrote the message.
            (
                "Look at <environment_context></environment_context> here.",
                false,
            ),
        ];
        for (text, is_contextual) in cases {
            let content = [json!({ "type": "input_text", "text": text })];
            assert_eq!(
                is_contextual_user_message(&content),
                is_contextual,
                "{text}"
            );
        }
    }

    /// Each verdict is quick-xml 0.41.0's, deserializing Codex's `HookPromptXml`.
    #[test]
    fn a_hook_prompt_is_contextual_exactly_when_codex_parses_it() {
        let cases = [
            (
                "<hook_prompt hook_run_id=\"run-1\">Retry with tests.</hook_prompt>",
                true,
            ),
            (
                "<hook_prompt hook_run_id='run-1'>Retry.</hook_prompt>",
                true,
            ),
            (
                "\n <hook_prompt hook_run_id=\"run-1\">Fix &amp; retry.</hook_prompt>\n",
                true,
            ),
            ("<hook_prompt hook_run_id=\" \">Retry.</hook_prompt>", false),
            ("<hook_prompt>Retry.</hook_prompt>", false),
            (
                "<hook_prompt hook_run_id=\"run-1\">a & b</hook_prompt>",
                false,
            ),
            ("<hook_prompt hook_run_id=\"run-1\">Retry.", false),
            ("<hook_prompt hook_run_id=\"run-1\">Retry.</other>", false),
            // quick-xml reads the first element and doesn't check the root's name.
            (
                "<hook_prompt hook_run_id=\"run-1\">One.</hook_prompt><hook_prompt hook_run_id=\"run-2\">Two.</hook_prompt>",
                true,
            ),
            ("<other hook_run_id=\"run-1\">Retry.</other>", true),
            ("hook_prompt hook_run_id=\"run-1\"", false),
        ];
        let verdicts: Vec<_> = cases.map(|(text, _)| (text, is_hook_prompt(text))).into();
        assert_eq!(verdicts, cases);
    }

    #[test]
    fn any_injected_text_part_marks_the_message_and_other_parts_never_do() {
        let person = json!({ "type": "input_text", "text": "Rename it." });
        let environment =
            json!({ "type": "input_text", "text": "<environment_context></environment_context>" });
        let image = json!({ "type": "input_image", "image_url": "data:image/png;base64,AA==" });
        let output = json!({ "type": "output_text", "text": "<skill></skill>" });
        assert!(is_contextual_user_message(&[person.clone(), environment]));
        assert!(!is_contextual_user_message(&[person, image, output]));
    }

    proptest! {
        // Arbitrary text, often opened and closed like a fragment, so each matcher's slicing runs.
        #[test]
        fn is_contextual_user_message_never_panics(
            text in "(<hook_prompt hook_run_id=\"|<external_|<codex_internal_context source=\"|<skill>)?.{0,40}(</hook_prompt>|</external_[a-z]{0,3}>|</codex_internal_context>|</skill>)?",
        ) {
            let _ = is_contextual_user_message(&[json!({ "type": "input_text", "text": text })]);
        }
    }
}
