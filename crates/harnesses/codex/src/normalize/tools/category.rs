//! What each Codex tool does, declared against Codex `rust-v0.165.0`: the tools its
//! `spec_plan.rs` and extensions register, each by its namespace and name, the turn item kinds
//! that name an inner tool, and the shell tools older rollouts hold.

use scry_schema::{ToolCategory, ToolKind};

use crate::capture::ItemKind;

/// The category of a tool call in `namespace` named `name`; `None` for a built-in tool
/// `rust-v0.165.0` doesn't register, which marks the tool undeclared for pipeline health to
/// count.
pub(super) fn category(
    namespace: Option<&str>,
    name: &str,
    kind: ToolKind,
) -> Option<ToolCategory> {
    kind.category()
        .or_else(|| builtin(namespace.unwrap_or(FUNCTIONS), name))
}

/// The category of an inner command its turn item `item` names, in `namespace` named `name`. An
/// agent tool item names its tool without its namespace, `collaboration`
/// (`protocol/src/items.rs`), and a dynamic tool is the app-server client's own, as an MCP
/// server is the person's, so every one is declared.
pub(super) fn item_category(
    item: &ItemKind,
    namespace: Option<&str>,
    name: &str,
    kind: ToolKind,
) -> Option<ToolCategory> {
    match item {
        ItemKind::CollabAgentToolCall => category(Some(COLLABORATION), name, kind),
        ItemKind::DynamicToolCall => Some(ToolCategory::Other),
        ItemKind::CommandExecution
        | ItemKind::FileChange
        | ItemKind::McpToolCall
        | ItemKind::WebSearch
        | ItemKind::ImageView
        | ItemKind::ImageGeneration
        | ItemKind::Extension
        | ItemKind::SubAgentActivity
        | ItemKind::Other => category(namespace, name, kind),
    }
}

/// Whether a model-level call's `cmd` argument is a bash command line, which is parsed into
/// stages. An inner command's argv is read instead (`command_line`).
pub(super) fn runs_bash(namespace: Option<&str>, name: &str) -> bool {
    namespace.unwrap_or(FUNCTIONS) == FUNCTIONS && name == "exec_command"
}

/// The namespace of a tool registered without one (`protocol/src/models/item_metadata.rs`).
const FUNCTIONS: &str = "functions";

/// The namespace of the agent tools (`core/src/config/mod.rs`).
const COLLABORATION: &str = "collaboration";

fn builtin(namespace: &str, name: &str) -> Option<ToolCategory> {
    Some(match (namespace, name) {
        // `shell`, `shell_command` and `local_shell` have no handler at `rust-v0.165.0`; older
        // rollouts hold them.
        (FUNCTIONS, "exec_command" | "write_stdin" | "shell" | "shell_command" | "local_shell") => {
            ToolCategory::Shell
        }
        (FUNCTIONS, "apply_patch") => ToolCategory::FileEdit,
        (FUNCTIONS, "multi_env_copy_file") => ToolCategory::FileWrite,
        (FUNCTIONS, "update_plan" | "create_goal" | "get_goal" | "update_goal") => {
            ToolCategory::Plan
        }
        (FUNCTIONS, "request_user_input" | "request_user_input_async" | "request_permissions") => {
            ToolCategory::Question
        }
        // The extension items name their tool by kind (`web.search`).
        (FUNCTIONS, "web.search") | ("web", "run") => ToolCategory::WebSearch,
        (FUNCTIONS, "view_image" | "image_gen.generation") | ("image_gen", "imagegen") => {
            ToolCategory::Image
        }
        (FUNCTIONS, "clock.sleep") | ("clock", "sleep") => ToolCategory::Schedule,
        // `spawn_agent` is a subagent's kind. The agent tools `spec_plan.rs` registers, and the
        // tools an agent tool item names (`CollabAgentTool`), `wait` among them.
        (
            COLLABORATION,
            "send_message" | "followup_task" | "wait_agent" | "interrupt_agent" | "list_agents"
            | "send_input" | "resume_agent" | "wait" | "close_agent",
        )
        | ("multi_agent_v1", "send_input" | "wait_agent" | "resume_agent" | "close_agent") => {
            ToolCategory::AgentMessage
        }
        // `exec` and `wait` run code mode's JavaScript cell, whose commands are child calls with
        // their own categories.
        (
            FUNCTIONS,
            "exec"
            | "wait"
            | "tool_search"
            | "new_context"
            | "get_context_remaining"
            | "wait_for_environment"
            | "send_message_to_user_async"
            | "list_mcp_resources"
            | "list_mcp_resource_templates"
            | "read_mcp_resource",
        )
        | ("clock", "curr_time")
        | ("skills", "list" | "installations" | "read") => ToolCategory::Other,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declares_each_builtin_by_namespace_and_name() {
        let builtin = |namespace, name| category(namespace, name, ToolKind::Builtin);
        assert_eq!(builtin(None, "exec_command"), Some(ToolCategory::Shell));
        assert_eq!(
            builtin(Some("functions"), "apply_patch"),
            Some(ToolCategory::FileEdit)
        );
        assert_eq!(builtin(Some("web"), "run"), Some(ToolCategory::WebSearch));
        assert_eq!(
            builtin(Some("collaboration"), "send_message"),
            Some(ToolCategory::AgentMessage)
        );
        assert_eq!(
            builtin(Some("multi_agent_v1"), "wait_agent"),
            Some(ToolCategory::AgentMessage)
        );
        assert_eq!(builtin(Some("skills"), "read"), Some(ToolCategory::Other));
        assert_eq!(builtin(None, "exec"), Some(ToolCategory::Other));
        // One name per category the table declares.
        let cases = [
            (None, "write_stdin", ToolCategory::Shell),
            (None, "multi_env_copy_file", ToolCategory::FileWrite),
            (None, "update_plan", ToolCategory::Plan),
            (None, "request_user_input", ToolCategory::Question),
            (None, "web.search", ToolCategory::WebSearch),
            (None, "view_image", ToolCategory::Image),
            (Some("image_gen"), "imagegen", ToolCategory::Image),
            (None, "clock.sleep", ToolCategory::Schedule),
            (Some("clock"), "sleep", ToolCategory::Schedule),
        ];
        for (namespace, name, expected) in cases {
            assert_eq!(builtin(namespace, name), Some(expected), "{name}");
        }
    }

    #[test]
    fn only_exec_command_in_the_default_namespace_runs_bash() {
        assert!(runs_bash(None, "exec_command"));
        assert!(runs_bash(Some("functions"), "exec_command"));
        assert!(!runs_bash(None, "write_stdin"));
        assert!(!runs_bash(Some("web"), "exec_command"));
    }

    #[test]
    fn leaves_an_unknown_builtin_undeclared() {
        for namespace in [
            "web",
            "collaboration",
            "multi_agent_v1",
            "tool_search",
            "skills",
        ] {
            assert_eq!(
                category(Some(namespace), "teleport", ToolKind::Builtin),
                None,
                "{namespace}"
            );
        }
        assert_eq!(category(None, "run", ToolKind::Builtin), None);
    }

    #[test]
    fn declares_every_mcp_and_subagent_call() {
        assert_eq!(
            category(Some("mcp__linear"), "get_issue", ToolKind::Mcp),
            Some(ToolCategory::Other)
        );
        assert_eq!(
            category(None, "spawn_agent", ToolKind::Subagent),
            Some(ToolCategory::AgentMessage)
        );
    }
}
