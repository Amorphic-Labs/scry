//! `updates.jsonl` is Grok's resume log. `chat_history.jsonl` and the turn's
//! `agent_result` repeat conversation content (grok-build 2bdd1d6a, session/storage).

mod tools;

use std::path::Path;
use std::sync::LazyLock;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    Field, FileContext, MapOutcome, NativeIds, RawLog, RawRecord, RawSignal, RowContext, RuleName,
    SkipRule, SkippedRecord, envelope,
};
use scry_schema::{
    AttributeKey, CompactionRow, CompactionTrigger, CoreRow, CoreTable, EventId, HostPath,
    MessageRole, NativeId, RecordKind, SessionEventRow, StepHeader, StepStatus, TurnStarter,
};
use serde::Deserialize;
use serde_json::json;

use crate::rows::{Attributes, Place, Usage};
use crate::{LogRows, OWNER, Reader, UPDATES, session_row};

static TURN: LazyLock<AttributeKey> =
    LazyLock::new(|| "grok-build.turn".parse().expect("declared context key"));
static REWIND: LazyLock<AttributeKey> =
    LazyLock::new(|| "grok-build.rewind".parse().expect("declared context key"));

#[derive(Debug, Deserialize)]
struct Envelope {
    timestamp: Option<i64>,
    method: Method,
    params: Notification,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
enum Method {
    #[serde(rename = "session/update")]
    Acp,
    #[serde(rename = "_x.ai/session/update")]
    Extension,
}

#[derive(Debug, Deserialize)]
struct Notification {
    #[serde(rename = "sessionId")]
    session: NativeId,
    #[serde(rename = "_meta", default)]
    meta: Meta,
    update: Update,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    event_id: Option<NativeId>,
    agent_timestamp_ms: Option<i64>,
    prompt_id: Option<NativeId>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
enum Update {
    UserMessageChunk {
        content: Content,
        #[serde(default, rename = "_meta")]
        meta: Prompt,
    },
    AgentMessageChunk {
        content: Content,
    },
    AgentThoughtChunk {
        content: Content,
    },
    ToolCall(tools::Call),
    #[serde(rename = "tool_call_update")]
    ToolChange(tools::Change),
    TurnCompleted {
        prompt_id: NativeId,
        stop_reason: Box<str>,
        elapsed_ms: Option<u64>,
        usage: Option<Usage>,
    },
    AutoCompactCompleted {
        tokens_before: Option<u64>,
        tokens_after: u64,
        elapsed_ms: Option<u64>,
    },
    SessionSummaryGenerated {
        session_summary: Box<str>,
    },
    RewindMarker,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Content {
    Text {
        text: Box<str>,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Prompt {
    #[serde(rename = "promptIndex")]
    index: Option<u64>,
    model_id: Option<scry_schema::ModelId>,
    #[serde(default)]
    hide_from_scrollback: bool,
    #[serde(default)]
    host_turn: bool,
}

struct Timed {
    event: Notification,
    at: DateTime<Utc>,
}

impl Envelope {
    fn parse(line: &[u8]) -> Option<Timed> {
        let Self {
            timestamp,
            method,
            params,
        } = serde_json::from_slice(line).ok()?;
        let at = match params.meta.agent_timestamp_ms {
            Some(ms) => DateTime::from_timestamp_millis(ms)?,
            None => DateTime::from_timestamp(timestamp?, 0)?,
        };
        at.timestamp_nanos_opt()?;
        let expected = match &params.update {
            Update::TurnCompleted { .. }
            | Update::AutoCompactCompleted { .. }
            | Update::SessionSummaryGenerated { .. }
            | Update::RewindMarker => Method::Extension,
            Update::ToolCall(_)
            | Update::ToolChange(_)
            | Update::UserMessageChunk { .. }
            | Update::AgentMessageChunk { .. }
            | Update::AgentThoughtChunk { .. } => Method::Acp,
            Update::Other => method,
        };
        (expected == method).then_some(Timed { event: params, at })
    }
}

// `promptIndex` in the user block is the number Grok puts in OTLP `turn_number`.
// `promptId` on later chunks and OTLP's independently minted `prompt.id` are not.
// Only persist the turn key in the file cursor, never the prompt or tool input.
pub(super) fn stamp(line: &[u8], ctx: &mut FileContext) {
    if ctx.get(&TURN).is_some_and(|turn| turn.starts_with("end:")) {
        ctx.remove(&TURN);
    }
    let Some(Timed { event, .. }) = Envelope::parse(line) else {
        if matches!(
            tag(line).as_deref(),
            Some("user_message_chunk" | "turn_completed" | "rewind_marker") | None
        ) {
            ctx.remove(&TURN);
        }
        return;
    };
    if event.is_fork_copy() {
        ctx.remove(&TURN);
        return;
    }
    match event.update {
        Update::UserMessageChunk { meta, .. } => {
            if let Some(index) = meta.index {
                let key = match ctx.get(&REWIND) {
                    Some(marker) => format!("{index}@{marker}"),
                    None => index.to_string(),
                };
                ctx.set(TURN.clone(), key);
            } else if meta.host_turn || ctx.get(&TURN).is_none() {
                ctx.remove(&TURN);
                if let Some(id) = event.meta.event_id {
                    ctx.set(TURN.clone(), format!("event:{id}"));
                }
            }
        }
        Update::TurnCompleted { .. } => {
            if let Some(turn) = ctx.get(&TURN) {
                ctx.set(TURN.clone(), format!("end:{turn}"));
            }
        }
        Update::RewindMarker => {
            // Rewind restores the old prompt counter, but keeps both branches.
            // Count markers, including older ones with no event id.
            ctx.remove(&TURN);
            let generation = ctx
                .get(&REWIND)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            ctx.set(REWIND.clone(), generation.saturating_add(1).to_string());
        }
        Update::AgentMessageChunk { .. }
        | Update::AgentThoughtChunk { .. }
        | Update::ToolCall(_)
        | Update::ToolChange(_)
        | Update::AutoCompactCompleted { .. }
        | Update::SessionSummaryGenerated { .. }
        | Update::Other => {}
    }
}

fn turn(raw: &RawRecord) -> Option<NativeId> {
    let key = raw.resource.get(TURN.as_str())?;
    key.strip_prefix("end:").unwrap_or(key).parse().ok()
}

fn tag(line: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Tag {
        params: Params,
    }
    #[derive(Deserialize)]
    struct Params {
        update: Kind,
    }
    #[derive(Deserialize)]
    struct Kind {
        #[serde(rename = "sessionUpdate")]
        name: String,
    }
    Some(serde_json::from_slice::<Tag>(line).ok()?.params.update.name)
}

fn kind(raw: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &raw.signal else {
        return None;
    };
    tag(log.body.as_bytes())?.parse().ok()
}

#[derive(Clone, Copy)]
enum Destination {
    Message,
    Tool,
    ToolEnd,
    TurnEnd,
    SessionEvent,
    Compaction,
}

const KINDS: &[(&str, Destination, &[Field])] = &[
    (
        "user_message_chunk",
        Destination::Message,
        &[
            Field::column("params.update.content", "core_content_messages.blocks"),
            Field::column("params.update._meta.promptIndex", "core_turn.native_id"),
            Field::column("params.update._meta.modelId", "core_turn.attributes"),
            Field::column(
                "params.update._meta.hideFromScrollback",
                "core_message.is_injected",
            ),
            Field::column("params.update._meta.hostTurn", "core_message.is_injected"),
        ],
    ),
    (
        "agent_message_chunk",
        Destination::Message,
        &[Field::column(
            "params.update.content",
            "core_content_messages.blocks",
        )],
    ),
    (
        "agent_thought_chunk",
        Destination::Message,
        &[Field::column(
            "params.update.content",
            "core_content_messages.blocks",
        )],
    ),
    ("tool_call", Destination::Tool, tools::CALL_FIELDS),
    (
        "tool_call_update",
        Destination::ToolEnd,
        tools::CHANGE_FIELDS,
    ),
    (
        "turn_completed",
        Destination::TurnEnd,
        &[
            Field::column("params.update.prompt_id", "core_turn_end.attributes"),
            Field::column("params.update.stop_reason", "core_turn_end.status"),
            Field::column("params.update.elapsed_ms", "core_turn_end.attributes"),
            Field::column("params.update.usage", "core_turn_end.attributes"),
            Field::dropped(
                "params.update.agent_result",
                "already in the assistant chunks",
            ),
        ],
    ),
    (
        "session_summary_generated",
        Destination::SessionEvent,
        &[Field::column(
            "params.update.session_summary",
            "core_session_event.title",
        )],
    ),
    (
        "auto_compact_completed",
        Destination::Compaction,
        &[
            Field::column(
                "params.update.tokens_before",
                "core_compaction.tokens_before",
            ),
            Field::column("params.update.tokens_after", "core_compaction.tokens_after"),
            Field::column("params.update.elapsed_ms", "core_compaction.start_time"),
        ],
    ),
];

pub(super) fn reader() -> Reader {
    let fields = KINDS.iter().copied().map(|(name, table, specific)| {
        let (at, attrs) = match table {
            Destination::Tool => ("core_tool_call.ts", "core_tool_call.attributes"),
            Destination::ToolEnd => ("core_tool_call_end.ts", "core_tool_call_end.attributes"),
            Destination::TurnEnd => ("core_turn_end.ts", "core_turn_end.attributes"),
            Destination::Compaction => ("core_compaction.ts", "core_compaction.attributes"),
            Destination::SessionEvent => ("core_session_event.ts", "core_session_event.attributes"),
            Destination::Message => ("core_message.ts", "core_message.attributes"),
        };
        let fields = [
            Field::dropped("method", "the update kind selects its protocol"),
            Field::column("timestamp", at),
            Field::column("params.sessionId", "core_session.native_id"),
            Field::column("params._meta.agentTimestampMs", at),
            Field::column("params._meta.eventId", attrs),
            Field::column("params._meta.promptId", attrs),
            Field::dropped(
                "params._meta.totalTokens",
                "estimated context size, not usage",
            ),
            Field::dropped("params._meta.updateType", "display copy of sessionUpdate"),
            Field::dropped(
                "params._meta.updateParams",
                "display projection of the update",
            ),
            Field::column("params.update.sessionUpdate", attrs),
            Field::column("resource.grok-build.turn", "core_turn.native_id"),
            Field::column("resource.grok-build.rewind", "core_turn.native_id"),
        ]
        .into_iter()
        .chain(specific.iter().copied())
        .collect();
        (name, fields)
    });
    Reader::new(
        UPDATES,
        kind,
        fields,
        &[
            "plan",
            "current_mode_update",
            "available_commands_update",
            "session_info_update",
            "last_turn_summary",
            "session_recap",
            "rewind_marker",
            "compaction_checkpoint",
            "auto_compact_started",
            "session_status",
            "background_tasks",
        ],
        map,
    )
}

impl Notification {
    fn event_id(&self, raw: &RawRecord) -> Option<NativeId> {
        // Early shells lacked eventId. The append position distinguishes two
        // equal chunks written in the same second, even in a compressed copy.
        self.meta
            .event_id
            .clone()
            .or_else(|| format!("offset:{}", raw.file_offset()?).parse().ok())
    }

    fn is_fork_copy(&self) -> bool {
        // The JSONL adapter rewrites sessionId on fork but preserves eventId,
        // which the shell stamps as <original session UUID>-<counter>.
        self.meta
            .event_id
            .as_ref()
            .is_some_and(|id| original_session(id, &self.session).is_some())
    }
}

pub(super) fn original_session(event: &NativeId, holder: &NativeId) -> Option<NativeId> {
    let (session, counter) = event.as_str().rsplit_once('-')?;
    counter.parse::<u64>().ok()?;
    (session.len() == 36 && session != holder.as_str())
        .then(|| session.parse().ok())
        .flatten()
}

pub(super) fn ids(raw: &RawRecord, log: &RawLog) -> NativeIds {
    let Some(Timed { event, .. }) = Envelope::parse(log.body.as_bytes()) else {
        return NativeIds::default();
    };
    let mut ids = NativeIds {
        turn: turn(raw),
        ..NativeIds::default()
    };
    match &event.update {
        Update::ToolCall(call) => ids.tool_call = Some(call.id.clone()),
        Update::ToolChange(change) => ids.tool_call = Some(change.id.clone()),
        Update::AgentMessageChunk { .. }
        | Update::AgentThoughtChunk { .. }
        | Update::UserMessageChunk { .. } => {
            ids.message = event.event_id(raw);
        }
        Update::TurnCompleted { .. }
        | Update::SessionSummaryGenerated { .. }
        | Update::RewindMarker
        | Update::AutoCompactCompleted { .. }
        | Update::Other => {}
    }
    ids.session = Some(event.session);
    ids
}

fn cwd(log: &RawLog) -> Option<HostPath> {
    let group = Path::new(log.attributes.get(envelope::FILE)?)
        .parent()?
        .parent()?
        .file_name()?
        .to_str()?;
    // Long paths use a slug and a hash; neither identifies a folder on replay.
    if group.contains(['&', '=', '+']) {
        return None;
    }
    let (path, _) = url::form_urlencoded::parse(group.as_bytes()).next()?;
    if !path.starts_with('/') || path.contains(['\0', '\u{fffd}']) {
        return None;
    }
    path.parse().ok()
}

impl Prompt {
    fn rows(
        self,
        place: &Place<'_>,
        native: NativeId,
        content: Content,
        attributes: Attributes,
    ) -> LogRows {
        let injected = self.hide_from_scrollback || self.host_turn;
        let mut rows = Vec::new();
        if place.turn.is_some() {
            let mut fields = Attributes::new();
            if let Some(index) = self.index
                && place.record.raw().resource.contains_key(REWIND.as_str())
            {
                // A request exporter only knows the unqualified prompt index.
                let slot = index.to_string().parse().expect("decimal prompt index");
                fields.insert(
                    "grok-build.turn_slot".into(),
                    crate::turn_id(&place.session, &slot).to_string(),
                );
                if let Some(offset) = place.record.raw().file_offset() {
                    fields.insert("grok-build.offset".into(), offset.to_string());
                }
            }
            if let Some(model) = self.model_id {
                fields.insert("grok-build.model".into(), model.to_string());
            }
            let starter = if injected {
                TurnStarter::Harness
            } else {
                TurnStarter::Person
            };
            rows.extend(place.start(Some(starter), fields));
        }
        if let Content::Text { text } = content {
            rows.extend(place.message(
                native,
                MessageRole::User,
                Some(injected),
                attributes,
                json!({"type":"text","text":text}),
            ));
        } else if rows.is_empty() {
            return Err(MapOutcome::Unmapped);
        }
        Ok(rows)
    }
}

fn map(record: RowContext<'_>, log: &RawLog) -> LogRows {
    let Timed { event, at } = Envelope::parse(log.body.as_bytes()).ok_or(MapOutcome::Malformed)?;
    if event.is_fork_copy() {
        return Err(MapOutcome::Skipped(SkipRule {
            name: RuleName::new("fork_history"),
            source: "grok-build 2bdd1d6a session/storage/jsonl/mod.rs: transform_session_id_in_update",
            record: SkippedRecord::Copy,
        }));
    }
    let native = event.event_id(record.raw()).ok_or(MapOutcome::Malformed)?;
    let place = Place {
        record,
        session: event.session,
        turn: turn(record.raw()),
        at,
    };
    let mut attributes = Attributes::from([
        ("grok-build.event_id".into(), native.to_string()),
        (
            "grok-build.session_update".into(),
            event.update.name().into(),
        ),
    ]);
    if let Some(prompt) = event.meta.prompt_id {
        attributes.insert("grok-build.prompt_id".into(), prompt.to_string());
    }
    let mut rows = event.update.rows(&place, native, attributes)?;
    // A partial transcript still needs a session. The store keeps its first row.
    rows.push(session_row(
        &record,
        place.session,
        at,
        Some("grok".parse().expect("declared entrypoint")),
        cwd(log),
    ));
    Ok(rows)
}

impl Update {
    fn name(&self) -> &'static str {
        match self {
            Self::UserMessageChunk { .. } => "user_message_chunk",
            Self::AgentMessageChunk { .. } => "agent_message_chunk",
            Self::AgentThoughtChunk { .. } => "agent_thought_chunk",
            Self::ToolCall(_) => "tool_call",
            Self::ToolChange(_) => "tool_call_update",
            Self::TurnCompleted { .. } => "turn_completed",
            Self::AutoCompactCompleted { .. } => "auto_compact_completed",
            Self::SessionSummaryGenerated { .. } => "session_summary_generated",
            Self::RewindMarker => "rewind_marker",
            Self::Other => "unknown",
        }
    }

    fn rows(self, place: &Place<'_>, native: NativeId, mut attributes: Attributes) -> LogRows {
        let rows = match self {
            Update::UserMessageChunk { content, meta } => {
                return meta.rows(place, native, content, attributes);
            }
            Update::AgentMessageChunk {
                content: Content::Text { text },
            } => place
                .message(
                    native,
                    MessageRole::Assistant,
                    None,
                    attributes,
                    json!({"type":"text","text":text}),
                )
                .into(),
            Update::AgentThoughtChunk {
                content: Content::Text { text },
            } => place
                .message(
                    native,
                    MessageRole::Assistant,
                    None,
                    attributes,
                    json!({"type":"thinking","thinking":text}),
                )
                .into(),
            Update::ToolCall(call) => return call.rows(place, native, attributes),
            Update::ToolChange(change) => return change.rows(place, native, attributes),
            Update::SessionSummaryGenerated { session_summary } => {
                let id =
                    EventId::derive_in(CoreTable::SessionEvent, OWNER, &[&place.session, &native]);
                vec![CoreRow::SessionEvent(Box::new(SessionEventRow {
                    header: place.record.header(id, place.at, attributes),
                    session_id: crate::session_id(&place.session),
                    turn_id: None,
                    kind: "ai-title".parse().expect("declared title kind"),
                    title: Some(session_summary),
                }))]
            }
            Update::TurnCompleted {
                prompt_id,
                stop_reason,
                elapsed_ms,
                usage,
            } => {
                let status = match &*stop_reason {
                    "end_turn" | "stop" => StepStatus::Ok,
                    "error" => StepStatus::Error,
                    "cancelled" => StepStatus::Cancelled,
                    _ => StepStatus::Unknown,
                };
                attributes.insert("grok-build.prompt_id".into(), prompt_id.to_string());
                attributes.insert("grok-build.stop_reason".into(), stop_reason.into());
                if let Some(elapsed) = elapsed_ms {
                    attributes.insert("grok-build.elapsed_ms".into(), elapsed.to_string());
                }
                if let Some(usage) = usage {
                    usage.record(&mut attributes)?;
                }
                vec![place.end(status, attributes)?]
            }
            Update::AutoCompactCompleted {
                tokens_before,
                tokens_after,
                elapsed_ms,
            } => {
                let id =
                    EventId::derive_in(CoreTable::Compaction, OWNER, &[&place.session, &native]);
                let start = crate::start_time(place.at, elapsed_ms)?;
                vec![CoreRow::Compaction(Box::new(CompactionRow {
                    header: place.record.header(id, place.at, attributes),
                    step: StepHeader {
                        start_time: start,
                        end_time: elapsed_ms.map(|_| place.at),
                        ..place.step(StepStatus::Ok)
                    },
                    trigger: Some(CompactionTrigger::Auto),
                    llm_call_id: None,
                    tokens_before,
                    tokens_after: Some(tokens_after),
                    tokens_after_estimated: None,
                }))]
            }
            Update::AgentMessageChunk { .. }
            | Update::AgentThoughtChunk { .. }
            | Update::RewindMarker
            | Update::Other => return Err(MapOutcome::Unmapped),
        };
        Ok(rows)
    }
}
