//! One agy step per record. Native step indices are unique only in their conversation.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    Field, KindDeclaration, MapOutcome, MappedRows, Normalizer, RawInput, RawRecord, RawSignal,
    RowContext, StreamInventory, envelope, message_template, shell_row,
};
use scry_schema::{
    ArgumentsDigest, ContentMessageRow, ContentToolIoRow, ContentToolResultRow, CoreRow, CoreTable,
    Entrypoint, EventId, FallibleRow, HarnessKind, LlmCallId, LlmCallRow, MessageRole, MessageRow,
    ModelId, NativeId, NormalizerId, Owner, RawTable, RecordKind, RowHeader, STORED_RESULT,
    SessionId, SessionRow, StepHeader, StepStatus, StoredResult, TokenBuckets, ToolCallEndRow,
    ToolCallRow, ToolCategory, ToolKind, ToolName, TurnId, TurnRow, TurnStarter,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Conversation, Kind, SESSION_START, STREAM, step_id, tool_id, tool_result_id, turn};

const OWNER: Owner<'static> = Owner::Harness(&HarnessKind::Antigravity);

const USER: &[Field] = &[
    Field::column("created_at", "core_message.ts"),
    Field::column("content", "core_content_messages.text"),
    Field::dropped(
        "resource.antigravity.turn",
        "the prompt already names its own step index",
    ),
];
const SYSTEM: &[Field] = &[
    Field::column("created_at", "core_message.ts"),
    Field::column("content", "core_content_messages.text"),
    Field::column("resource.antigravity.turn", "core_message.turn_id"),
];
const PLANNER: &[Field] = &[
    Field::column("created_at", "core_llm_call.ts"),
    Field::column("resource.antigravity.turn", "core_llm_call.turn_id"),
    Field::dropped(
        "resource.antigravity.tool_batch",
        "the planner already names the batch; only later results need its indices",
    ),
    Field::column("content", "core_content_messages.text"),
    Field::column("model", "core_llm_call.requested_model"),
    Field::column("input_tokens", "core_llm_call.input_uncached"),
    Field::column("cache_read_tokens", "core_llm_call.cache_read"),
    Field::column("output_tokens", "core_llm_call.output"),
    Field::column("tool_calls", "core_tool_call.native_id"),
    Field::column("tool_calls[].name", "core_tool_call.name"),
    Field::column("tool_calls[].args", "core_content_tool_io.arguments"),
];
const RESULT: &[Field] = &[
    Field::column("created_at", "core_tool_call_end.ts"),
    Field::column("resource.antigravity.turn", "core_tool_call_end.turn_id"),
    Field::column(
        "resource.antigravity.tool_batch",
        "core_tool_call_end.event_id",
    ),
    Field::column("content", "core_content_tool_results.result"),
    Field::column("error", "core_content_errors.message_template"),
];

fn transcript_kind(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    step_kind(log.body.as_bytes())
}

/// The step's type even if the rest of its fields fail validation.
pub(super) fn step_kind(line: &[u8]) -> Option<RecordKind> {
    #[derive(Debug, Deserialize)]
    struct Tag {
        #[serde(rename = "type")]
        kind: RecordKind,
    }

    Some(serde_json::from_slice::<Tag>(line).ok()?.kind)
}

/// The full transcript's only normalizer and record counter.
pub(super) struct Transcript {
    id: NormalizerId,
    inputs: [RawInput; 1],
}

impl Default for Transcript {
    fn default() -> Self {
        let id: NormalizerId = STREAM.parse().expect("valid normalizer id");
        let kinds = Kind::ALL.map(|kind| {
            let (target, fields) = match kind {
                Kind::UserInput => ("core_message.attributes", USER),
                Kind::SystemMessage => ("core_message.attributes", SYSTEM),
                Kind::PlannerResponse => ("core_llm_call.attributes", PLANNER),
                Kind::Generic => ("core_tool_call_end.attributes", RESULT),
            };
            let fields = [
                Field::column("type", target),
                Field::column("step_index", target),
                Field::column("status", target),
                Field::column("source", target),
                Field::column("resource.antigravity.session_start", "core_session.ts"),
            ]
            .into_iter()
            .chain(fields.iter().copied())
            .collect();
            (
                kind.as_str().parse().expect("valid step kind"),
                KindDeclaration::read(id.clone(), [], fields),
            )
        });
        let inventory = StreamInventory::new(
            RawTable::Logs,
            STREAM.parse().expect("valid stream"),
            transcript_kind,
            id.clone(),
            kinds,
        );
        Self {
            id,
            inputs: [RawInput {
                inventory: Arc::new(inventory),
            }],
        }
    }
}

impl Normalizer for Transcript {
    fn id(&self) -> &NormalizerId {
        &self.id
    }

    fn version(&self) -> u32 {
        3
    }

    fn inputs(&self) -> &[RawInput] {
        &self.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let raw = record.raw();
        let RawSignal::Log(log) = &raw.signal else {
            return MapOutcome::Malformed;
        };
        let Some(Conversation {
            session,
            entrypoint,
        }) = Conversation::from_log(log)
        else {
            return MapOutcome::Malformed;
        };
        let Some(step) = Step::parse(log.body.as_bytes()) else {
            return MapOutcome::Malformed;
        };
        let index = step_id(step.index);
        let turn_id = turn(raw).map(|id| TurnId::derive(OWNER, &[&session, &id]));
        let place = Place {
            record,
            session_id: SessionId::derive(OWNER, &[&session]),
            session,
            turn_id,
            index,
            at: step.created_at,
            offset: log
                .attributes
                .get(envelope::OFFSET)
                .and_then(|offset| offset.parse().ok()),
        };
        let meta = Metadata {
            index: step.index,
            source: step.source,
            status: step.status,
        };
        // A transcript can start mid-conversation or have a malformed first line.
        // The first writer supplies the raw reference, never the delivery time.
        let session = place.session_row(entrypoint);
        let rows = match step.body {
            Body::UserInput { content } => Ok(place.prompt(&meta, &content)),
            Body::SystemMessage { content } => Ok(place
                .message(&content, Author::System(&meta), Vec::new())
                .into()),
            Body::PlannerResponse(planner) => place.response(&meta, planner),
            Body::Generic { content, error } => place.result(&meta, content, error.as_deref()),
            Body::Other => return MapOutcome::Unmapped,
        };
        match rows {
            Ok(mut rows) => {
                rows.push(session);
                MapOutcome::Mapped(MappedRows::new(rows).expect("a handled step writes rows"))
            }
            Err(outcome) => outcome,
        }
    }
}

/// Capture and replay validate the same parent before using its turn or tool ids.
#[derive(Debug, Deserialize)]
pub(super) struct Step {
    #[serde(rename = "step_index")]
    pub(super) index: u64,
    pub(super) created_at: DateTime<Utc>,
    source: NativeId,
    status: NativeId,
    #[serde(flatten)]
    pub(super) body: Body,
}

impl Step {
    /// A record whose creation time fits a core row.
    pub(super) fn parse(line: &[u8]) -> Option<Self> {
        let step: Self = serde_json::from_slice(line).ok()?;
        step.created_at.timestamp_nanos_opt()?;
        Some(step)
    }
}

/// Fields outside a step's own schema stay available for extra-field accounting.
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
pub(super) enum Body {
    UserInput {
        content: Box<str>,
    },
    SystemMessage {
        content: Box<str>,
    },
    PlannerResponse(Planner),
    Generic {
        content: Box<str>,
        error: Option<Box<str>>,
    },
    #[serde(other)]
    Other,
}

/// One model request, including requests which only called tools.
#[derive(Debug, Deserialize)]
pub(super) struct Planner {
    content: Option<Box<str>>,
    model: Option<ModelId>,
    input_tokens: Option<u64>,
    cache_read_tokens: Option<u64>,
    output_tokens: Option<u64>,
    #[serde(default)]
    tool_calls: Box<[Tool]>,
}

impl Planner {
    /// A tool-only response also writes a conversation message.
    pub(super) fn has_message(&self) -> bool {
        self.content.is_some() || !self.tool_calls.is_empty()
    }

    /// The number of contiguous results a planner step can own.
    pub(super) fn tool_count(&self) -> usize {
        self.tool_calls.len()
    }
}

#[derive(Debug)]
struct Metadata {
    index: u64,
    source: NativeId,
    status: NativeId,
}

impl Metadata {
    fn is_explicit_user_input(&self) -> bool {
        self.source.as_str() == "USER_EXPLICIT"
    }

    fn attributes(&self, kind: Kind) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("antigravity.type".into(), kind.as_str().into()),
            ("antigravity.step_index".into(), self.index.to_string()),
            ("antigravity.source".into(), self.source.to_string()),
            ("antigravity.status".into(), self.status.to_string()),
        ])
    }

    fn status(&self) -> StepStatus {
        match self.status.as_str() {
            "DONE" => StepStatus::Ok,
            "CANCELED" => StepStatus::Cancelled,
            "ERROR" => StepStatus::Error,
            _ => StepStatus::Unknown,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Tool {
    name: ToolName,
    args: serde_json::Map<String, serde_json::Value>,
}

#[derive(Clone, Copy, Debug)]
enum Author<'a> {
    User(&'a Metadata),
    System(&'a Metadata),
    Assistant(LlmCallId),
    Tool,
}

struct Place<'r> {
    record: RowContext<'r>,
    session: NativeId,
    session_id: SessionId,
    turn_id: Option<TurnId>,
    index: NativeId,
    at: DateTime<Utc>,
    offset: Option<u64>,
}

impl Place<'_> {
    fn header(&self, id: EventId) -> RowHeader {
        self.record.header(id, self.at, BTreeMap::new())
    }

    fn step(&self, status: StepStatus) -> StepHeader {
        StepHeader {
            session_id: self.session_id,
            turn_id: self.turn_id,
            root_session_id: None,
            parent_event_id: None,
            start_time: self.at,
            end_time: None,
            status,
            trace_id: None,
            span_id: None,
        }
    }

    fn session_row(&self, entrypoint: Entrypoint) -> CoreRow {
        let start = self
            .record
            .raw()
            .resource
            .get(SESSION_START.as_str())
            .and_then(|at| at.parse().ok())
            .unwrap_or(self.at);
        CoreRow::Session(Box::new(SessionRow {
            header: self
                .record
                .header(self.session_id.into(), start, BTreeMap::new()),
            native_id: self.session.clone(),
            harness: HarnessKind::Antigravity,
            entrypoint: Some(entrypoint),
            cwd: None,
            git_branch: None,
            codex_git_commit: None,
            git_repository_url: None,
            parent_session_id: None,
            root_session_id: None,
            relation: None,
            spawned_by: None,
            agent_type: None,
        }))
    }

    fn prompt(mut self, step: &Metadata, content: &str) -> Vec<CoreRow> {
        let mut rows = Vec::new();
        let turn_id = TurnId::derive(OWNER, &[&self.session, &self.index]);
        rows.push(CoreRow::Turn(Box::new(TurnRow {
            header: self.header(turn_id.into()),
            step: StepHeader {
                turn_id: None,
                ..self.step(StepStatus::Unknown)
            },
            native_id: self.index.clone(),
            started_by: step.is_explicit_user_input().then_some(TurnStarter::Person),
            codex_model_context_window: None,
        })));
        self.turn_id = Some(turn_id);
        rows.extend(self.message(content, Author::User(step), Vec::new()));
        rows
    }

    fn message(&self, text: &str, author: Author<'_>, mut blocks: Vec<Value>) -> [CoreRow; 2] {
        let (role, is_injected, llm_call_id, attributes) = match author {
            Author::User(meta) => (
                MessageRole::User,
                meta.is_explicit_user_input().then_some(false),
                None,
                meta.attributes(Kind::UserInput),
            ),
            Author::System(meta) => (
                MessageRole::System,
                Some(true),
                None,
                meta.attributes(Kind::SystemMessage),
            ),
            Author::Assistant(call) => (MessageRole::Assistant, None, Some(call), BTreeMap::new()),
            Author::Tool => (MessageRole::User, Some(true), None, BTreeMap::new()),
        };
        let id = EventId::derive_in(CoreTable::Message, OWNER, &[&self.session, &self.index]);
        let message = MessageRow {
            header: self.record.header(id, self.at, attributes),
            session_id: self.session_id,
            turn_id: self.turn_id,
            native_id: self.index.clone(),
            parent_event_id: None,
            role,
            is_injected,
            claude_code_is_sidechain: None,
            claude_code_is_api_error: None,
            claude_code_agent_id: None,
            source_offset: self.offset,
            llm_call_id,
            withheld: None,
        };
        if !text.is_empty() || blocks.is_empty() {
            blocks.insert(0, json!({"type": "text", "text": text}));
        }
        let content = ContentMessageRow {
            header: self.header(id),
            session_id: self.session_id,
            blocks: Value::Array(blocks).to_string().into(),
            text: text.into(),
            secrets: Box::default(),
        };
        [
            CoreRow::Message(Box::new(message)),
            CoreRow::ContentMessages(Box::new(content)),
        ]
    }

    fn response(&self, meta: &Metadata, step: Planner) -> Result<Vec<CoreRow>, MapOutcome> {
        let call = LlmCallId::derive(OWNER, &[&self.session, &self.index]);
        let has_message = step.has_message();
        // agy 1.5.30 reports input excluding cache hits (a hit can exceed input).
        // Its model is a selection, not the provider's confirmation of what ran.
        let row = LlmCallRow {
            header: self.record.header(
                call.into(),
                self.at,
                meta.attributes(Kind::PlannerResponse),
            ),
            step: self.step(meta.status()),
            request_id: self.index.clone(),
            source_offset: self.offset,
            requested_model: step.model,
            served_model: None,
            tokens: TokenBuckets {
                input_uncached: step.input_tokens,
                cache_read: step.cache_read_tokens,
                cache_write_5m: None,
                cache_write_1h: None,
                output: step.output_tokens,
            },
            claude_code_api_request_id: None,
            claude_code_agent_id: None,
            claude_code_agent_name: None,
            claude_code_inference_geo: None,
            reasoning_effort: None,
            output_reasoning: None,
            service_tier: None,
            speed: None,
            requested_speed: None,
        };
        let mut rows = vec![CoreRow::LlmCall(Box::new(row))];
        let mut blocks = Vec::with_capacity(step.tool_calls.len());
        for (ordinal, tool) in (0_u64..).zip(step.tool_calls) {
            let id = tool_id(meta.index, ordinal);
            blocks.push(self.add_tool(&mut rows, id, call, tool)?);
        }
        if has_message {
            rows.extend(self.message(
                step.content.as_deref().unwrap_or_default(),
                Author::Assistant(call),
                blocks,
            ));
        }
        Ok(rows)
    }

    fn add_tool(
        &self,
        rows: &mut Vec<CoreRow>,
        native_id: NativeId,
        call: LlmCallId,
        tool: Tool,
    ) -> Result<Value, MapOutcome> {
        let id = EventId::derive_in(CoreTable::ToolCall, OWNER, &[&self.session, &native_id]);
        let category = match tool.name.as_str() {
            "run_command" => Some(ToolCategory::Shell),
            "read_file" | "view_file" => Some(ToolCategory::FileRead),
            "write_to_file" | "write_file" => Some(ToolCategory::FileWrite),
            "replace_file_content" | "multi_replace_file_content" | "edit_file" => {
                Some(ToolCategory::FileEdit)
            }
            "grep_search" | "find_by_name" | "list_dir" => Some(ToolCategory::CodeSearch),
            "search_web" => Some(ToolCategory::WebSearch),
            "read_url_content" => Some(ToolCategory::WebFetch),
            _ => None,
        };
        if category == Some(ToolCategory::Shell)
            && let Some(command) = tool
                .args
                .get("CommandLine")
                .and_then(serde_json::Value::as_str)
        {
            rows.push(CoreRow::ToolCallShell(Box::new(shell_row(
                self.header(id),
                self.session_id,
                command,
            ))));
        }
        let arguments = serde_json::to_string(&tool.args).map_err(|_| MapOutcome::Malformed)?;
        let block = json!({
            "type": "tool_use", "id": native_id, "name": tool.name, "input": tool.args
        });
        rows.push(CoreRow::ToolCall(Box::new(ToolCallRow {
            header: self.header(id),
            step: StepHeader {
                parent_event_id: Some(call.into()),
                ..self.step(StepStatus::Unknown)
            },
            native_id,
            name: tool.name,
            kind: ToolKind::Builtin,
            category,
            server: None,
            codex_namespace: None,
            skill_name: None,
            requested_agent_type: None,
            arguments_size_bytes: u64::try_from(arguments.len()).ok(),
            arguments_digest: Some(ArgumentsDigest::of(&arguments)),
        })));
        rows.push(CoreRow::ContentToolIo(Box::new(ContentToolIoRow {
            header: self.header(id),
            session_id: self.session_id,
            arguments: arguments.into(),
            secrets: Box::default(),
        })));
        Ok(block)
    }

    fn result(
        &self,
        step: &Metadata,
        content: Box<str>,
        error: Option<&str>,
    ) -> Result<Vec<CoreRow>, MapOutcome> {
        let native = tool_result_id(self.record.raw(), step.index).ok_or(MapOutcome::Unmapped)?;
        let id = EventId::derive_in(CoreTable::ToolCall, OWNER, &[&self.session, &native]);
        let header = self
            .record
            .header(id, self.at, step.attributes(Kind::Generic));
        let status = step.status();
        let result = ToolResult::parse(&content, self.at).ok_or(MapOutcome::Unmapped)?;
        // Match the pipeline's malformed count before building any result rows.
        result
            .end
            .timestamp_nanos_opt()
            .ok_or(MapOutcome::Malformed)?;
        let end = ToolCallEndRow {
            header,
            session_id: self.session_id,
            turn_id: self.turn_id,
            end_time: result.end,
            status,
            result_size_bytes: u64::try_from(result.payload.len()).ok(),
            spawned_session_id: None,
            spawned_agent_type: None,
            exit_code: None,
            error_fingerprint: None,
        };
        let mut rows = FallibleRow::ToolCallEnd(end)
            .rows(&HarnessKind::Antigravity, || message_template(error?));
        // Keep the body and its secret placeholders in one result row. The
        // conversation reader resolves this reference using the same raw record.
        let block = json!({
            "type": "tool_result", "tool_use_id": native,
            "is_error": status == StepStatus::Error, STORED_RESULT: StoredResult::Text(id)
        });
        rows.extend(self.message("", Author::Tool, vec![block]));
        rows.push(CoreRow::ContentToolResults(Box::new(
            ContentToolResultRow {
                header: self.header(id),
                session_id: self.session_id,
                result: content,
                secrets: Box::default(),
            },
        )));
        Ok(rows)
    }
}

#[derive(Debug)]
struct ToolResult<'a> {
    end: DateTime<Utc>,
    payload: &'a str,
}

impl<'a> ToolResult<'a> {
    fn parse(content: &'a str, created: DateTime<Utc>) -> Option<Self> {
        // Only the two envelope lines carry times. Keep every byte after them,
        // including leading blanks and trailing newlines, for context attribution.
        let mut lines = content.splitn(3, '\n');
        let mut timestamp = |prefix: &str| {
            let line = lines.next()?;
            line.strip_suffix('\r')
                .unwrap_or(line)
                .strip_prefix(prefix)?
                .parse::<DateTime<Utc>>()
                .ok()
        };
        let start = timestamp("Created At: ")?;
        let end = timestamp("Completed At: ")?;
        (start == created && end >= start).then(|| Self {
            end,
            payload: lines.next().unwrap_or_default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn the_payload_preserves_whitespace_and_can_be_empty() {
        let header = "Created At: 1970-01-01T00:00:00Z\r\nCompleted At: 1970-01-01T00:00:01Z";
        for (suffix, expected) in [("", ""), ("\r\n", ""), ("\r\n\né\r\n", "\né\r\n")] {
            let content = format!("{header}{suffix}");
            let result = ToolResult::parse(&content, DateTime::UNIX_EPOCH).expect("valid envelope");
            assert_eq!(result.payload, expected);
        }
    }

    proptest! {
        #[test]
        fn arbitrary_tool_times_never_panic(start in any::<String>(), end in any::<String>()) {
            let envelope = format!("Created At: {start}\nCompleted At: {end}");
            let _ = ToolResult::parse(&envelope, DateTime::UNIX_EPOCH);
        }
    }
}
