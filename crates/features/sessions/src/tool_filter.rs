//! The tool-page identity used to find session trees that ran it.

use std::fmt;
use std::str::FromStr;

use scry_query::{Param, ParamValue};

/// One tool-page identity, shared across harnesses, such as `builtin:Bash` or `mcp:example`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolFilter(Selector);

pub(crate) struct ToolCondition {
    pub sql: &'static str,
    pub params: Vec<Param>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Selector {
    /// A built-in tool's native name.
    Builtin(Box<str>),
    /// A shell program, optionally followed by its subcommand.
    Shell(Box<str>),
    /// An MCP server.
    Mcp(Box<str>),
    /// A skill's name.
    Skill(Box<str>),
    /// A subagent type.
    Subagent(Box<str>),
    /// A hook event, optionally followed by `: ` and its command.
    Hook(Box<str>),
}

/// The filter names no supported tool kind or has no name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error(
    "tool must be kind:name, with kind builtin, shell, mcp, skill, subagent or hook and a nonempty name"
)]
pub struct InvalidToolFilter;

impl fmt::Display for ToolFilter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (kind, name) = match &self.0 {
            Selector::Builtin(name) => ("builtin", name),
            Selector::Shell(name) => ("shell", name),
            Selector::Mcp(name) => ("mcp", name),
            Selector::Skill(name) => ("skill", name),
            Selector::Subagent(name) => ("subagent", name),
            Selector::Hook(name) => ("hook", name),
        };
        write!(f, "{kind}:{name}")
    }
}

impl FromStr for ToolFilter {
    type Err = InvalidToolFilter;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (kind, name) = text.split_once(':').ok_or(InvalidToolFilter)?;
        if name.is_empty() {
            return Err(InvalidToolFilter);
        }
        let name = name.into();
        Ok(Self(match kind {
            "builtin" => Selector::Builtin(name),
            "shell" => Selector::Shell(name),
            "mcp" => Selector::Mcp(name),
            "skill" => Selector::Skill(name),
            "subagent" => Selector::Subagent(name),
            "hook" => Selector::Hook(name),
            _ => return Err(InvalidToolFilter),
        }))
    }
}

impl ToolFilter {
    /// The condition on an existing stored step, with its name bound as a parameter.
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse query parameters"
    )]
    pub(crate) fn condition(&self) -> ToolCondition {
        let (condition, name) = match &self.0 {
            Selector::Builtin(name) => (
                "kind = 'tool_call' AND tool_kind = 'builtin' AND name = {tool_name:String}",
                name,
            ),
            Selector::Mcp(name) => (
                "kind = 'tool_call' AND tool_kind = 'mcp' AND server = {tool_name:String}",
                name,
            ),
            Selector::Skill(name) => (
                "kind = 'tool_call' AND tool_kind = 'skill' AND skill_name = {tool_name:String}",
                name,
            ),
            Selector::Subagent(name) => (
                "kind = 'tool_call' AND tool_kind = 'subagent' AND subagent_type = {tool_name:String}",
                name,
            ),
            Selector::Shell(name) => {
                let (program, subcommand) = name
                    .split_once(' ')
                    .map_or((name.as_ref(), None), |(program, subcommand)| {
                        (program, Some(subcommand))
                    });
                return ToolCondition {
                    sql: "kind = 'tool_call' AND arrayExists(stage -> stage.program = {tool_name:String} AND (NOT {tool_has_part:Bool} OR stage.subcommand = {tool_part:String}), shell_stages)",
                    params: part_params(program, subcommand),
                };
            }
            Selector::Hook(name) => {
                let (event, command) = name
                    .split_once(": ")
                    .map_or((name.as_ref(), None), |(event, command)| {
                        (event, Some(command))
                    });
                return ToolCondition {
                    sql: "kind = 'hook_run' AND event = {tool_name:String} AND (NOT {tool_has_part:Bool} OR command = {tool_part:String})",
                    params: part_params(event, command),
                };
            }
        };
        ToolCondition {
            sql: condition,
            params: vec![Param::new("tool_name", ParamValue::Text(name.to_string()))],
        }
    }
}

fn part_params(name: &str, part: Option<&str>) -> Vec<Param> {
    vec![
        Param::new("tool_name", ParamValue::Text(name.to_owned())),
        Param::new("tool_has_part", ParamValue::Bool(part.is_some())),
        Param::new(
            "tool_part",
            ParamValue::Text(part.unwrap_or_default().to_owned()),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_colons_inside_names_and_rejects_unknown_kinds() {
        assert_eq!(
            "hook:PreToolUse: check: fast".parse(),
            Ok(ToolFilter(Selector::Hook("PreToolUse: check: fast".into())))
        );
        for text in ["", "Bash", "builtin:", "other:Bash"] {
            assert_eq!(text.parse::<ToolFilter>(), Err(InvalidToolFilter));
        }
    }

    proptest::proptest! {
        #[test]
        fn arbitrary_tool_filters_never_panic(text: String) {
            if let Ok(filter) = text.parse::<ToolFilter>() {
                proptest::prop_assert_eq!(filter.to_string(), text);
            }
        }
    }
}
