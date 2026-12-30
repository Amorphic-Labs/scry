//! Facts common to a CLI prompt and an SDK run. A turn's ledger can include
//! several requests and even subagents. It is never a second source of calls.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use scry_pipeline::{MapOutcome, RowContext};
use scry_schema::{
    ContentMessageRow, CoreRow, CoreTable, EventId, MessageRole, MessageRow, NativeId, StepHeader,
    StepStatus, TurnEndRow, TurnRow, TurnStarter,
};
use serde::Deserialize;
use serde_json::Value;

use crate::{OWNER, session_id, turn_id};

pub(super) type Attributes = BTreeMap<String, String>;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Usage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    #[serde(alias = "cacheReadTokens")]
    cached_read_tokens: Option<u64>,
    #[serde(alias = "cacheWriteTokens")]
    cache_creation_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    total_tokens: Option<u64>,
    model_calls: Option<u64>,
    api_duration_ms: Option<u64>,
    #[serde(rename = "usageIsIncomplete")]
    is_incomplete: Option<bool>,
    cost_is_partial: Option<bool>,
    cost_usd_ticks: Option<u64>,
}

impl Usage {
    pub(super) fn record(self, attributes: &mut Attributes) -> Result<(), MapOutcome> {
        // The generated timeline client accepts only exactly representable integers.
        if [self.input_tokens, self.output_tokens]
            .into_iter()
            .flatten()
            .any(|count| count >= 1 << 53)
        {
            return Err(MapOutcome::Malformed);
        }
        for (key, count) in [
            ("input_tokens", self.input_tokens),
            ("output_tokens", self.output_tokens),
            ("cache_read_tokens", self.cached_read_tokens),
            ("cache_creation_tokens", self.cache_creation_tokens),
            ("reasoning_tokens", self.reasoning_tokens),
            ("total_tokens", self.total_tokens),
            ("model_calls", self.model_calls),
            ("api_duration_ms", self.api_duration_ms),
        ] {
            if let Some(count) = count {
                attributes.insert(format!("grok-build.{key}"), count.to_string());
            }
        }
        if self.is_incomplete == Some(true) {
            attributes.insert("grok-build.usage_is_incomplete".into(), "true".into());
        }
        if self.cost_is_partial == Some(true) {
            attributes.insert("grok-build.cost_is_partial".into(), "true".into());
        } else if self.is_incomplete != Some(true)
            && let Some(cost) = self.cost_usd_ticks
        {
            attributes.insert("grok-build.cost_usd_ticks".into(), cost.to_string());
        }
        Ok(())
    }
}

pub(super) struct Place<'r> {
    pub(super) record: RowContext<'r>,
    pub(super) session: NativeId,
    pub(super) turn: Option<NativeId>,
    pub(super) at: DateTime<Utc>,
}

impl Place<'_> {
    pub(super) fn step(&self, status: StepStatus) -> StepHeader {
        StepHeader {
            session_id: session_id(&self.session),
            turn_id: self.turn.as_ref().map(|turn| turn_id(&self.session, turn)),
            root_session_id: None,
            parent_event_id: None,
            start_time: self.at,
            end_time: None,
            status,
            trace_id: None,
            span_id: None,
        }
    }

    pub(super) fn start(
        &self,
        starter: Option<TurnStarter>,
        attributes: Attributes,
    ) -> Option<CoreRow> {
        let native = self.turn.as_ref()?;
        let id = turn_id(&self.session, native);
        Some(CoreRow::Turn(Box::new(TurnRow {
            header: self.record.header(id.into(), self.at, attributes),
            step: StepHeader {
                turn_id: None,
                ..self.step(StepStatus::Unknown)
            },
            native_id: native.clone(),
            started_by: starter,
            codex_model_context_window: None,
        })))
    }

    pub(super) fn end(
        &self,
        status: StepStatus,
        attributes: Attributes,
    ) -> Result<CoreRow, MapOutcome> {
        let id = turn_id(
            &self.session,
            self.turn.as_ref().ok_or(MapOutcome::Unmapped)?,
        );
        Ok(CoreRow::TurnEnd(Box::new(TurnEndRow {
            header: self.record.header(id.into(), self.at, attributes),
            session_id: session_id(&self.session),
            turn_id: Some(id),
            end_time: self.at,
            status,
            claude_code_fast_mode_state: None,
            codex_ttft_ms: None,
        })))
    }

    pub(super) fn message(
        &self,
        native_id: NativeId,
        role: MessageRole,
        is_injected: Option<bool>,
        attributes: Attributes,
        block: Value,
    ) -> [CoreRow; 2] {
        let id = EventId::derive_in(CoreTable::Message, OWNER, &[&self.session, &native_id]);
        let session_id = session_id(&self.session);
        let message = MessageRow {
            header: self.record.header(id, self.at, attributes),
            session_id,
            turn_id: self.turn.as_ref().map(|turn| turn_id(&self.session, turn)),
            native_id,
            parent_event_id: None,
            role,
            is_injected,
            claude_code_is_sidechain: None,
            claude_code_is_api_error: None,
            claude_code_agent_id: None,
            source_offset: self.record.raw().file_offset(),
            llm_call_id: None,
            withheld: None,
        };
        let content = ContentMessageRow {
            header: self.record.header(id, self.at, Attributes::new()),
            session_id,
            text: block
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .into(),
            blocks: Value::Array(vec![block]).to_string().into(),
            secrets: Box::default(),
        };
        [
            CoreRow::Message(Box::new(message)),
            CoreRow::ContentMessages(Box::new(content)),
        ]
    }
}
