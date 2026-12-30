//! OTel log events to each call's `response.completed` tier facet, each turn's reported cost,
//! each session's billing facet and each prompt's user message; and the spans of each sampling
//! try the call join keeps.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, SecondsFormat, Utc};
use scry_pipeline::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawLog, RawSignal, RawSpan, RowContext, RuleName,
    SkipRule, SkippedRecord,
};
use scry_schema::{
    AuthMode, ClaudeCodeAttribution, CodexLlmCallSpanRow, CodexSpanKind, CodexTurnCostRow, CoreRow,
    CoreTable, EventId, LlmCallOtelRow, NativeId, NormalizerId, OtelPrompt, PromptText, Provider,
    ServiceTier, SessionBillingRow, Speed, TokenCheck, Withheld,
};

use super::{Usage, owner, session_id, speed_of, token_check, turn_id};
use crate::capture;
use crate::normalize::{Identity, inventory};

/// Maps the log events and spans this module reads (`inventory::OTEL_LOG_KINDS`, `OTEL_SPAN_KINDS`);
/// one without an attribute Codex always writes on it is malformed. It owns the stream's metric
/// points too, every one of which a rule skips, so it counts them.
pub(super) struct OtelNormalizer(Identity);

impl OtelNormalizer {
    pub(super) fn new() -> Self {
        Self(Identity::new(
            inventory::CONVERSATION_OTEL,
            [
                Arc::clone(&inventory::OTEL_LOG_KINDS),
                Arc::clone(&inventory::OTEL_SPAN_KINDS),
                Arc::clone(&inventory::METRIC_SUM_KINDS),
                Arc::clone(&inventory::METRIC_HISTOGRAM_KINDS),
                Arc::clone(&inventory::METRIC_EXPONENTIAL_HISTOGRAM_KINDS),
                Arc::clone(&inventory::METRIC_GAUGE_KINDS),
            ],
        ))
    }
}

impl Normalizer for OtelNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        12
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        match &record.raw().signal {
            RawSignal::Log(log) => OtelLog { record, log }.outcome(),
            RawSignal::Span(span) => OtelSpan { record, span }.outcome(),
            // Every metric point's kind is skipped, so none reaches it.
            RawSignal::Metric(_) => MapOutcome::Malformed,
        }
    }
}

/// A record's row, or malformed when an attribute Codex always writes on it is missing or
/// doesn't parse.
fn mapped(row: Option<CoreRow>) -> MapOutcome {
    row.map_or(MapOutcome::Malformed, |row| {
        MapOutcome::Mapped(MappedRows::from(row))
    })
}

/// A `codex.sse_event` other than a call's `response.completed`: per-event stream timing, which
/// Codex also logs for a `response.completed`, with its `duration_ms` and no usage.
pub(super) const STREAM_EVENT: SkipRule = SkipRule {
    name: RuleName::new("stream_event"),
    source: "otel/src/events/session_telemetry.rs:1057-1113",
    record: SkippedRecord::NothingToWrite,
};

/// A failed try's `response.completed`, whose `PostModelRequest` hook writes its error.
pub(super) const FAILED_TRY: SkipRule = SkipRule {
    name: RuleName::new("failed_try"),
    source: "otel/src/events/session_telemetry.rs:1115-1129",
    record: SkippedRecord::Copy,
};

/// A websocket warm-up's `response.completed`, which no call matches: the warm-up asks for no
/// output, and Codex logs it with the session's telemetry, which carries no requested tier or
/// effort.
pub(super) const WARM_UP: SkipRule = SkipRule {
    name: RuleName::new("warm_up"),
    source: "core/src/client.rs:2066-2071,2187 (a warm-up sends `generate: false` and logs with \
             the session's telemetry, not `session_telemetry_for_request`), 2358-2369 (its \
             `Completed` is consumed with no rollout record); \
             otel/src/events/session_telemetry.rs:161-169,626-627,1131-1146 (only \
             `with_inference_request` sets `service_tier` and `model_reasoning_effort`)",
    record: SkippedRecord::NothingToWrite,
};

/// What Codex logs in place of a prompt's text while `log_user_prompt` is off
/// (otel/src/events/session_telemetry.rs:1173-1184).
pub(crate) const REDACTED_PROMPT: &str = "[REDACTED]";

/// A `handle_responses` span of a stream event that carries no usage: Codex opens one per
/// event, and only the last carries the call's.
pub(super) const STREAM_EVENT_SPAN: SkipRule = SkipRule {
    name: RuleName::new("stream_event_span"),
    source: "core/src/session/turn.rs:2803-2822",
    record: SkippedRecord::NothingToWrite,
};

scry_pipeline::read_kinds! {
    /// A log event this normalizer reads, by `event.name`.
    pub(crate) enum ReadEvent {
        SseEvent => "codex.sse_event",
        TurnCost => "codex.turn_cost",
        ConversationStarts => "codex.conversation_starts",
        UserPrompt => "codex.user_prompt",
    }
}

scry_pipeline::read_kinds! {
    /// A span this normalizer reads, by name: the spans of a sampling try the call join keeps.
    pub(crate) enum ReadSpan {
        TryRunSamplingRequest => "try_run_sampling_request",
        Sampling => "codex.sampling",
        ReceivingStream => "receiving_stream",
        HandleResponses => "handle_responses",
    }
}

/// One log event being mapped.
struct OtelLog<'r> {
    record: RowContext<'r>,
    log: &'r RawLog,
}

impl OtelLog<'_> {
    fn outcome(&self) -> MapOutcome {
        let Some(event) = ReadEvent::parse(capture::event_name(self.log)) else {
            return MapOutcome::Unmapped;
        };
        match event {
            ReadEvent::SseEvent => match self.text("event.kind") {
                Some("response.completed") => self.response_completed(),
                _ => MapOutcome::Skipped(STREAM_EVENT),
            },
            ReadEvent::TurnCost => mapped(self.turn_cost()),
            ReadEvent::ConversationStarts => mapped(self.billing()),
            ReadEvent::UserPrompt => self
                .user_prompt()
                .map_or(MapOutcome::Malformed, MapOutcome::Mapped),
        }
    }

    fn text(&self, key: &str) -> Option<&str> {
        self.log.attributes.get(key).map(String::as_str)
    }

    fn native(&self, key: &str) -> Option<NativeId> {
        self.text(key)?.parse().ok()
    }

    fn count(&self, key: &str) -> Option<u64> {
        self.text(key)?.parse().ok()
    }

    /// A call's `response.completed`; a warm-up's or a failed attempt's, which no rollout call
    /// matches, is skipped.
    fn response_completed(&self) -> MapOutcome {
        if self.text("error.message").is_some() {
            return MapOutcome::Skipped(FAILED_TRY);
        }
        let Some(tokens) = self.usage() else {
            // A timing log carries its duration and no token count; a completion missing only
            // some of its counts, or with one unreadable, is malformed.
            let is_timing_log = self.text("duration_ms").is_some()
                && [
                    "input_token_count",
                    "cached_token_count",
                    "output_token_count",
                ]
                .iter()
                .all(|key| self.text(key).is_none());
            return if is_timing_log {
                MapOutcome::Skipped(STREAM_EVENT)
            } else {
                MapOutcome::Malformed
            };
        };
        let is_unstamped = ["service_tier", "model_reasoning_effort"]
            .iter()
            .all(|key| self.text(key).is_none());
        if tokens.output_tokens == 0 && is_unstamped {
            return MapOutcome::Skipped(WARM_UP);
        }
        mapped(self.tier_facet(tokens))
    }

    fn usage(&self) -> Option<Usage> {
        Some(Usage {
            input_tokens: self.count("input_token_count")?,
            cached_input_tokens: self.count("cached_token_count")?,
            cache_write_input_tokens: self.count("cache_write_token_count").unwrap_or(0),
            output_tokens: self.count("output_token_count")?,
            reasoning_output_tokens: self.count("reasoning_token_count"),
        })
    }

    /// A call's tier facet, keyed on its thread and event time, carrying the tier requested and
    /// the buckets the session join checks, and what prices the call when its session has no
    /// rollout: its model, effort and reasoning tokens.
    fn tier_facet(&self, tokens: Usage) -> Option<CoreRow> {
        let thread = self.native("conversation.id")?;
        let at_text = self.native("event.timestamp")?;
        let at = DateTime::parse_from_rfc3339(at_text.as_str())
            .ok()?
            .with_timezone(&Utc);
        let tier = self.text("service_tier");
        let id = EventId::derive_in(CoreTable::LlmCallOtel, owner(), &[&thread, &at_text]);
        Some(CoreRow::LlmCallOtel(Box::new(LlmCallOtelRow {
            header: self.record.header(id, at, BTreeMap::new()),
            session_id: session_id(&thread),
            turn_id: None,
            duration_ms: None,
            ttft_ms: self.count("ttft_ms"),
            http_status: None,
            requested_model: self.text("model").and_then(|model| model.parse().ok()),
            reasoning_effort: self
                .text("model_reasoning_effort")
                .and_then(|effort| effort.parse().ok()),
            output_reasoning: tokens.reasoning_output_tokens,
            cost_reported_nano_usd: None,
            service_tier: tier.and_then(|tier| tier.parse::<ServiceTier>().ok()),
            // No tier means the default one.
            requested_speed: tier.map_or(Some(Speed::Standard), speed_of),
            account: self
                .native("user.account_id")
                .map(|account| account.as_str().into()),
            user_email: self.text("user.email").map(Box::from),
            claude_code_organization_id: None,
            claude_code_user_id: None,
            person: self.record.raw().person().map(Box::from),
            claude_code_attribution: ClaudeCodeAttribution::default(),
            check: token_check(tokens.buckets()),
        })))
    }

    /// A turn's cost as Codex reports it, under the turn's `event_id`.
    fn turn_cost(&self) -> Option<CoreRow> {
        let thread = self.native("conversation.id")?;
        let turn = turn_id(&self.native("turn.id")?);
        Some(CoreRow::CodexTurnCost(Box::new(CodexTurnCostRow {
            header: self
                .record
                .header(turn.into(), self.log.timestamp, BTreeMap::new()),
            session_id: session_id(&thread),
            turn_id: turn,
            cost_reported_nano_usd: nano_usd(self.text("usage.estimated_usd")?)?,
            speed: self.text("speed").and_then(speed_of),
        })))
    }

    /// How a session bills: its model provider and sign-in, from its start event, under the
    /// session's `event_id`.
    fn billing(&self) -> Option<CoreRow> {
        let thread = self.native("conversation.id")?;
        Some(CoreRow::SessionBilling(Box::new(SessionBillingRow {
            header: self.record.header(
                session_id(&thread).into(),
                self.log.timestamp,
                BTreeMap::new(),
            ),
            provider: self
                .text("provider_name")
                .and_then(|name| name.parse::<Provider>().ok()),
            auth_mode: self
                .text("auth_mode")
                .and_then(|mode| mode.parse::<AuthMode>().ok()),
            claude_code_fast_mode_state: None,
            claude_code_fast_mode_disabled_reason: None,
        })))
    }

    /// A prompt's user message, under its own id: the event names no message, item or turn id
    /// (otel/src/events/session_telemetry.rs:1150-1195), so the rollout's copy of the prompt,
    /// keyed on its response item, never collapses onto it, and the shared message relation
    /// shows it only in a session with no rollout user message. A prompt Codex redacted has no
    /// content row and names the setting and the length it logs; a prompt with no text has
    /// neither.
    fn user_prompt(&self) -> Option<MappedRows> {
        let thread = self.native("conversation.id")?;
        let at_text = self.native("event.timestamp")?;
        let at = DateTime::parse_from_rfc3339(at_text.as_str())
            .ok()?
            .with_timezone(&Utc);
        let prompt = self.text("prompt")?;
        let length = self.count("prompt_length")?;
        // `event.timestamp` counts milliseconds, and Codex logs each input it accepts from one
        // batch in a loop (0.169.0: core/src/session/turn.rs:1047-1074;
        // core/src/hook_runtime.rs:765-766), so the key takes the record's own
        // time: Codex sets none, so the exporter stores the time the SDK read from the clock in
        // nanoseconds as it emitted the record (opentelemetry_sdk 0.31.0 src/logs/logger.rs:51-52,
        // clickhouseexporter v0.164.1 exporter_logs.go:144-146), which a re-sent record keeps.
        let logged_at: NativeId = self
            .log
            .timestamp
            .to_rfc3339_opts(SecondsFormat::Nanos, true)
            .parse()
            .expect("a timestamp is a valid native id");
        let id = EventId::derive_in(CoreTable::Message, owner(), &[&thread, &logged_at]);
        // Codex builds the prompt from the input's text items alone, so an input of only images,
        // skills or mentions logs length 0, the setting on or off
        // (otel/src/events/session_telemetry.rs:1152-1185).
        let prompt_text = match (prompt, length) {
            (_, 0) => PromptText::Empty,
            // A prompt typed as the marker logs the same event as a withheld one of length 10.
            (REDACTED_PROMPT, _) => PromptText::Withheld(Withheld {
                by: capture::setting_key("otel", capture::LOG_USER_PROMPT)
                    .parse()
                    .expect("the setting's name is valid"),
                length,
            }),
            _ => PromptText::Sent(prompt),
        };
        let message = OtelPrompt {
            header: self.record.header(id, at, BTreeMap::new()),
            session_id: session_id(&thread),
            turn_id: None,
            native_id: at_text,
            claude_code_agent_id: None,
            // `codex.user_prompt` logs a person's input alone.
            is_injected: Some(false),
            text: prompt_text,
        };
        Some(MappedRows::new(message.rows()).expect("the message row is always there"))
    }
}

/// One span being mapped.
struct OtelSpan<'r> {
    record: RowContext<'r>,
    span: &'r RawSpan,
}

impl OtelSpan<'_> {
    /// One of the four spans of a sampling try the call join keeps.
    fn outcome(&self) -> MapOutcome {
        let Some(span) = ReadSpan::parse(&self.span.name) else {
            return MapOutcome::Unmapped;
        };
        let (kind, turn, check) = match span {
            ReadSpan::TryRunSamplingRequest => (
                CodexSpanKind::TryRunSamplingRequest,
                self.text("turn_id"),
                None,
            ),
            ReadSpan::Sampling => (CodexSpanKind::Sampling, self.text("turn.id"), None),
            ReadSpan::ReceivingStream => (CodexSpanKind::ReceivingStream, None, None),
            // Codex opens one `handle_responses` per stream event; only the last carries the
            // usage, and its own name is lost on export.
            ReadSpan::HandleResponses if self.text("gen_ai.usage.input_tokens").is_some() => {
                let Some(usage) = self.usage() else {
                    return MapOutcome::Malformed;
                };
                (
                    CodexSpanKind::HandleResponsesUsage,
                    None,
                    Some(token_check(usage.buckets())),
                )
            }
            ReadSpan::HandleResponses => return MapOutcome::Skipped(STREAM_EVENT_SPAN),
        };
        mapped(self.row(kind, turn, check))
    }

    fn text(&self, key: &str) -> Option<&str> {
        self.span.attributes.get(key).map(String::as_str)
    }

    fn count(&self, key: &str) -> Option<u64> {
        self.text(key)?.parse().ok()
    }

    fn usage(&self) -> Option<Usage> {
        Some(Usage {
            input_tokens: self.count("gen_ai.usage.input_tokens")?,
            cached_input_tokens: self.count("gen_ai.usage.cache_read.input_tokens")?,
            cache_write_input_tokens: self
                .count("gen_ai.usage.cache_write.input_tokens")
                .unwrap_or(0),
            output_tokens: self.count("gen_ai.usage.output_tokens")?,
            // The call's own row or facet holds them.
            reasoning_output_tokens: None,
        })
    }

    /// The span's row, keyed on its trace and span ids. Only `codex.sampling` names the thread;
    /// the linking stage finds the others through the turn's traces.
    fn row(
        &self,
        kind: CodexSpanKind,
        turn: Option<&str>,
        check: Option<TokenCheck>,
    ) -> Option<CoreRow> {
        let span = self.span;
        let turn = turn.map(str::parse::<NativeId>).transpose().ok()?;
        let session = self
            .text("conversation.id")
            .map(str::parse::<NativeId>)
            .transpose()
            .ok()?;
        let end_time = span.end()?;
        let id = EventId::for_span(
            CoreTable::CodexLlmCallSpan,
            owner(),
            &span.trace_id,
            &span.span_id,
        );
        Some(CoreRow::CodexLlmCallSpan(Box::new(CodexLlmCallSpanRow {
            header: self.record.header(id, span.start, BTreeMap::new()),
            session_id: session.as_ref().map(session_id),
            turn_id: turn.as_ref().map(turn_id),
            kind,
            trace_id: span.trace_id.clone(),
            span_id: span.span_id.clone(),
            parent_span_id: span.parent_span_id.clone(),
            start_time: span.start,
            end_time,
            check: check.unwrap_or_default(),
        })))
    }
}

/// Dollars as Codex writes them (`0.012345`) in nano-dollars, digits past the ninth dropped;
/// `None` for text that isn't a plain decimal.
fn nano_usd(dollars: &str) -> Option<u64> {
    let (whole, fraction) = dollars.split_once('.').unwrap_or((dollars, ""));
    if whole.is_empty() || !fraction.bytes().all(|digit| digit.is_ascii_digit()) {
        return None;
    }
    let fraction = fraction.get(..9).unwrap_or(fraction);
    let nanos = format!("{fraction:0<9}").parse::<u64>().ok()?;
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(nanos)
}
