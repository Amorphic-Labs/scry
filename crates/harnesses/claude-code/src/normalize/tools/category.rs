//! What each Claude Code tool does, declared against Claude Code 2.1.312: the built-in tool names
//! it defines and its tools reference lists, plus the older names it still maps to current ones and
//! that older transcripts hold.

use scry_schema::{ToolCategory, ToolKind, ToolName};

/// The category of a tool call; `None` for a built-in name 2.1.312 doesn't define, which marks
/// the tool undeclared for pipeline health to count.
pub(super) fn category(name: &ToolName, kind: ToolKind) -> Option<ToolCategory> {
    kind.category().or_else(|| builtin(name.as_str()))
}

/// Whether a tool's `command` input is a bash command line, which is parsed into stages.
/// `PowerShell` is a shell too, but not bash.
pub(super) fn runs_bash(name: &ToolName) -> bool {
    matches!(name.as_str(), "Bash" | "Monitor")
}

fn builtin(name: &str) -> Option<ToolCategory> {
    Some(match name {
        // `BashOutput` reads a background shell's output; removed before 2.1.312.
        "Bash" | "PowerShell" | "Monitor" | "BashOutput" => ToolCategory::Shell,
        // `NotebookRead` was removed before 2.1.312.
        "Read" | "NotebookRead" => ToolCategory::FileRead,
        "Write" => ToolCategory::FileWrite,
        // `MultiEdit` is a legacy name 2.1.312 still accepts.
        "Edit" | "MultiEdit" | "NotebookEdit" => ToolCategory::FileEdit,
        // `LS` was removed before 2.1.312.
        "Glob" | "Grep" | "LSP" | "LS" => ToolCategory::CodeSearch,
        "WebSearch" => ToolCategory::WebSearch,
        "WebFetch" => ToolCategory::WebFetch,
        "TodoWrite" | "TaskCreate" | "TaskGet" | "TaskList" | "TaskUpdate" | "EnterPlanMode"
        | "ExitPlanMode" => ToolCategory::Plan,
        "AskUserQuestion" => ToolCategory::Question,
        "CronCreate" | "CronDelete" | "CronList" | "ScheduleWakeup" | "RemoteTrigger" => {
            ToolCategory::Schedule
        }
        // `ListPeers` is the old name of `ListAgents`.
        "SendMessage" | "ListAgents" | "ListPeers" | "SubagentHandback" => {
            ToolCategory::AgentMessage
        }
        // `KillShell` and `KillBash` are old names of `TaskStop`, `Brief` of `SendUserMessage`,
        // and the three without `Tool` of the MCP resource tools; `TaskOutput` was removed in
        // 2.1.277.
        "TaskStop"
        | "KillShell"
        | "KillBash"
        | "TaskOutput"
        | "ToolSearch"
        | "ListMcpResourcesTool"
        | "ReadMcpResourceTool"
        | "ReadMcpResourceDirTool"
        | "ListMcpResources"
        | "ReadMcpResource"
        | "ReadMcpResourceDir"
        | "WaitForMcpServers"
        | "EnterWorktree"
        | "ExitWorktree"
        | "Workflow"
        | "Artifact"
        | "SendUserFile"
        | "SendFile"
        | "SendUserMessage"
        | "Brief"
        | "PushNotification"
        | "ReportFindings"
        | "SendFeedback"
        | "ShareOnboardingGuide"
        | "EndConversation"
        | "StructuredOutput" => ToolCategory::Other,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(name: &str, kind: ToolKind) -> Option<ToolCategory> {
        category(&name.parse().expect("a valid name"), kind)
    }

    #[test]
    fn declares_each_builtin_by_name() {
        // One name per category the table declares.
        let cases = [
            ("Bash", ToolCategory::Shell),
            ("Read", ToolCategory::FileRead),
            ("Write", ToolCategory::FileWrite),
            ("Edit", ToolCategory::FileEdit),
            ("Grep", ToolCategory::CodeSearch),
            ("WebSearch", ToolCategory::WebSearch),
            ("WebFetch", ToolCategory::WebFetch),
            ("TodoWrite", ToolCategory::Plan),
            ("AskUserQuestion", ToolCategory::Question),
            ("CronCreate", ToolCategory::Schedule),
            ("SendMessage", ToolCategory::AgentMessage),
            ("ToolSearch", ToolCategory::Other),
        ];
        for (name, expected) in cases {
            assert_eq!(of(name, ToolKind::Builtin), Some(expected), "{name}");
        }
    }

    #[test]
    fn leaves_an_unknown_builtin_undeclared() {
        assert_eq!(of("Teleport", ToolKind::Builtin), None);
    }

    #[test]
    fn declares_every_mcp_skill_and_subagent_call() {
        assert_eq!(
            of("mcp__linear__get_issue", ToolKind::Mcp),
            Some(ToolCategory::Other)
        );
        assert_eq!(of("Skill", ToolKind::Skill), Some(ToolCategory::Other));
        assert_eq!(
            of("Agent", ToolKind::Subagent),
            Some(ToolCategory::AgentMessage)
        );
    }
}
