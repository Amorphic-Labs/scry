//! ACP separates a tool request from its progress and result. Calls can run in
//! parallel, so only the session and toolCallId participate in the join.

use scry_pipeline::{
    Field, MapOutcome, RuleName, SkipRule, SkippedRecord, message_template, shell_row,
};
use scry_schema::{
    ArgumentsDigest, ContentToolIoRow, ContentToolResultRow, CoreRow, CoreTable, EventId,
    FallibleRow, HarnessKind, MessageRole, NativeId, STORED_RESULT, StepStatus, StoredResult,
    ToolCallEndRow, ToolCallRow, ToolCategory, ToolKind, ToolName,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::rows::{Attributes, Place};
use crate::{LogRows, OWNER, session_id};

pub(super) const CALL_FIELDS: &[Field] = &[
    Field::column("params.update.toolCallId", "core_tool_call.native_id"),
    Field::column("params.update.kind", "core_tool_call.category"),
    Field::column("params.update._meta.x.ai/tool.name", "core_tool_call.name"),
    Field::column(
        "params.update._meta.x.ai/tool.namespace",
        "core_tool_call.attributes",
    ),
    Field::column(
        "params.update._meta.x.ai/tool.kind",
        "core_tool_call.category",
    ),
    Field::column("params.update.rawInput", "core_content_tool_io.arguments"),
    Field::column("params.update.title", "core_tool_call.name"),
    Field::dropped(
        "params.update.status",
        "the result update records the outcome",
    ),
];
pub(super) const CHANGE_FIELDS: &[Field] = &[
    Field::column("params.update.toolCallId", "core_tool_call_end.event_id"),
    Field::column("params.update.status", "core_tool_call_end.status"),
    Field::column(
        "params.update.rawOutput",
        "core_content_tool_results.result",
    ),
    Field::column("params.update.content", "core_content_tool_results.result"),
];

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Call {
    #[serde(rename = "toolCallId")]
    pub(super) id: NativeId,
    #[serde(default, rename = "_meta")]
    meta: ToolMeta,
    kind: Option<ToolName>,
    title: Option<Box<str>>,
    raw_input: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
struct ToolMeta {
    #[serde(rename = "x.ai/tool")]
    tool: Option<Identity>,
}

#[derive(Debug, Deserialize)]
struct Identity {
    name: ToolName,
    kind: Option<ToolName>,
    namespace: Option<NativeId>,
}

impl Call {
    fn classification(&self) -> (ToolKind, Option<ToolCategory>) {
        let identity = &self.meta.tool;
        let namespace = identity.as_ref().and_then(|tool| tool.namespace.as_ref());
        let category_name = identity
            .as_ref()
            .and_then(|tool| tool.kind.as_ref())
            .or(self.kind.as_ref());
        let kind = match (
            namespace.map(NativeId::as_str),
            category_name.map(ToolName::as_str),
        ) {
            (Some("mcp"), _) => ToolKind::Mcp,
            (_, Some("task")) => ToolKind::Subagent,
            (_, Some("skill")) => ToolKind::Skill,
            _ => ToolKind::Builtin,
        };
        let category = kind.category().or_else(|| match category_name?.as_str() {
            "execute" => Some(ToolCategory::Shell),
            "read" => Some(ToolCategory::FileRead),
            "edit" => Some(ToolCategory::FileEdit),
            "write" => Some(ToolCategory::FileWrite),
            "search" | "list_dir" => Some(ToolCategory::CodeSearch),
            "web_search" => Some(ToolCategory::WebSearch),
            "web_fetch" => Some(ToolCategory::WebFetch),
            "ask_user" => Some(ToolCategory::Question),
            "plan" | "enter_plan" | "exit_plan" => Some(ToolCategory::Plan),
            _ => None,
        });
        (kind, category)
    }

    pub(super) fn rows(
        self,
        place: &Place<'_>,
        event: NativeId,
        mut attributes: Attributes,
    ) -> LogRows {
        let id = EventId::derive_in(CoreTable::ToolCall, OWNER, &[&place.session, &self.id]);
        let (kind, category) = self.classification();
        let identity = self.meta.tool;
        if let Some(namespace) = identity.as_ref().and_then(|tool| tool.namespace.as_ref()) {
            attributes.insert("grok-build.tool_namespace".into(), namespace.to_string());
        }
        // Only a known wire name can stand in for missing structured identity.
        // A display title can contain arguments, including a single file name.
        let name = identity
            .map(|tool| tool.name)
            .or_else(|| {
                self.title
                    .filter(|title| {
                        matches!(
                            title.as_ref(),
                            "read_file"
                                | "write_file"
                                | "bash"
                                | "search_replace"
                                | "list_dir"
                                | "grep"
                                | "search_tool"
                                | "use_tool"
                                | "web_search"
                                | "web_fetch"
                        )
                    })?
                    .parse()
                    .ok()
            })
            .or(self.kind)
            .ok_or(MapOutcome::Malformed)?;
        let server = if kind == ToolKind::Mcp {
            name.as_str()
                .split_once("__")
                .map(|(server, _)| server.into())
        } else {
            None
        };
        let session_id = session_id(&place.session);
        let header = || place.record.header(id, place.at, Attributes::new());
        let mut rows = Vec::new();
        if category == Some(ToolCategory::Shell)
            && let Some(input) = &self.raw_input
            && let Some(command) = ["command", "cmd", "bash_command"]
                .into_iter()
                .find_map(|key| input.get(key)?.as_str())
        {
            rows.push(CoreRow::ToolCallShell(Box::new(shell_row(
                header(),
                session_id,
                command,
            ))));
        }
        let arguments = self.raw_input.as_ref().map(Value::to_string);
        let block = json!({"type":"tool_use","id":self.id,"name":name,"input":self.raw_input});
        rows.extend(place.message(
            event,
            MessageRole::Assistant,
            None,
            Attributes::new(),
            block,
        ));
        rows.push(CoreRow::ToolCall(Box::new(ToolCallRow {
            header: place.record.header(id, place.at, attributes),
            step: place.step(StepStatus::Unknown),
            native_id: self.id,
            name,
            kind,
            category,
            server,
            codex_namespace: None,
            skill_name: None,
            requested_agent_type: None,
            arguments_size_bytes: arguments
                .as_ref()
                .and_then(|args| u64::try_from(args.len()).ok()),
            arguments_digest: arguments.as_deref().map(ArgumentsDigest::of),
        })));
        if let Some(arguments) = arguments {
            rows.push(CoreRow::ContentToolIo(Box::new(ContentToolIoRow {
                header: header(),
                session_id,
                arguments: arguments.into(),
                secrets: Box::default(),
            })));
        }
        Ok(rows)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Change {
    #[serde(rename = "toolCallId")]
    pub(super) id: NativeId,
    status: Option<Status>,
    raw_output: Option<Value>,
    content: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Pending,
    InProgress,
    Completed,
    Failed,
    Cancelled,
    #[serde(other)]
    Other,
}

impl Change {
    pub(super) fn rows(
        self,
        place: &Place<'_>,
        event: NativeId,
        attributes: Attributes,
    ) -> LogRows {
        let status = match self.status {
            Some(Status::Completed) => StepStatus::Ok,
            Some(Status::Failed) => StepStatus::Error,
            Some(Status::Cancelled) => StepStatus::Cancelled,
            Some(Status::Other) => return Err(MapOutcome::Unmapped),
            None | Some(Status::Pending | Status::InProgress) => {
                return Err(MapOutcome::Skipped(SkipRule {
                    name: RuleName::new("tool_progress"),
                    source: "grok-build 2bdd1d6a session/acp_session_impl/tool_calls.rs: ToolCallUpdate",
                    record: SkippedRecord::NothingToWrite,
                }));
            }
        };
        let id = EventId::derive_in(CoreTable::ToolCall, OWNER, &[&place.session, &self.id]);
        let session_id = session_id(&place.session);
        let result = self.raw_output.or(self.content).map(|output| match output {
            Value::String(text) => text,
            other => other.to_string(),
        });
        let end = ToolCallEndRow {
            header: place.record.header(id, place.at, attributes),
            session_id,
            turn_id: place.step(status).turn_id,
            end_time: place.at,
            status,
            result_size_bytes: result
                .as_ref()
                .and_then(|text| u64::try_from(text.len()).ok()),
            spawned_session_id: None,
            spawned_agent_type: None,
            exit_code: None,
            error_fingerprint: None,
        };
        let mut rows = FallibleRow::ToolCallEnd(end).rows(&HarnessKind::GrokBuild, || {
            message_template(result.as_deref()?)
        });
        if let Some(result) = result {
            let block = json!({"type":"tool_result","tool_use_id":self.id,
                "is_error":status == StepStatus::Error, STORED_RESULT:StoredResult::Text(id)});
            rows.extend(place.message(
                event,
                MessageRole::User,
                Some(true),
                Attributes::new(),
                block,
            ));
            rows.push(CoreRow::ContentToolResults(Box::new(
                ContentToolResultRow {
                    header: place.record.header(id, place.at, Attributes::new()),
                    session_id,
                    result: result.into(),
                    secrets: Box::default(),
                },
            )));
        }
        Ok(rows)
    }
}
