//! OTel `api_request` events to the call's `core_llm_call_otel` facet, and a compaction's
//! summary call, which only OTel records, to its `core_llm_call` row; every span scry reads to
//! its `core_claude_code_span` row; a failed request no transcript line records to its
//! `core_error` row and message template; a `user_prompt` event to its user message, and its
//! repository remote to a session event; failed compactions write nothing yet, and count as a
//! gap.

mod remote;
mod span;

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use scry_count::call_tokens_max;
use scry_pipeline::{
    MapOutcome, MappedRows, NativeIds, Normalizer, RawInput, RawLog, RawRecord, RawSignal,
    RowContext, RuleName, SkipRule, SkippedRecord, message_template,
};
use scry_schema::{
    CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE, CLAUDE_CODE_UNKEYED_CALL_ATTRIBUTE,
    ClaudeCodeAttribution, CoreRow, CoreTable, ErrorRow, EventId, FallibleRow,
    GIT_REPOSITORY_URL_EVENT_KIND, LlmCallOtelRow, LlmCallRow, ModelId, NativeId, NormalizerId,
    OtelPrompt, PromptText, ReasoningEffort, SessionEventRow, SessionId, Speed, StepHeader,
    StepStatus, TokenBuckets, TokenCheck, UncountedReason, Withheld,
};

use super::{CacheWrites, KIND, call_id, ended_step, owner, session_id, turn_id};
use crate::capture::{self, ids};
use crate::normalize::Identity;
use crate::normalize::inventory::{
    CONVERSATION_OTEL, OTEL_KINDS, SPAN_KINDS, TRANSCRIPT_COPY, event_name,
};

/// The attribute that holds the session's repository remote, as `https://<host>/<path>`, which
/// Claude Code 2.1.312 and 2.1.325 add to every event only while `OTEL_METRICS_INCLUDE_REPOSITORY`
/// is on.
pub(crate) const REPOSITORY_URL: &str = "vcs.repository.url.full";

/// The attribute that says why a reply was cut short, `failed` or `cancelled`; the `api_request`
/// event of a complete reply has none (Claude Code 2.1.357).
const REQUEST_STATUS: &str = "request_status";

/// The `query_source` of a compaction's summary request.
const COMPACT: &str = "compact";

scry_pipeline::read_kinds! {
    /// An OTel event this normalizer reads, by `event.name`.
    pub(crate) enum ReadEvent {
        ApiRequest => "api_request",
        ApiError => "api_error",
        Compaction => "compaction",
        UserPrompt => "user_prompt",
    }
}

/// Maps `api_request` events, the spans scry reads, the `api_error` events no transcript line
/// records and `user_prompt` events, and counts the failed compactions as a gap.
pub(crate) struct OtelNormalizer(Identity);

impl OtelNormalizer {
    pub(crate) fn new() -> Self {
        Self(Identity::new(
            CONVERSATION_OTEL,
            [Arc::clone(&OTEL_KINDS), Arc::clone(&SPAN_KINDS)],
        ))
    }
}

impl Normalizer for OtelNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        17
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let log = match &record.raw().signal {
            RawSignal::Log(log) => log,
            RawSignal::Span(span) => return span::span_row(record, span),
            // Its inputs are the logs and traces tables, which hold no metric point.
            RawSignal::Metric(_) => return MapOutcome::Malformed,
        };
        let attribute = |key: &str| log.attributes.get(key).map(String::as_str);
        let Some(event) = ReadEvent::parse(event_name(log)) else {
            return MapOutcome::Unmapped;
        };
        match event {
            ReadEvent::ApiRequest => {}
            ReadEvent::ApiError => {
                return if attribute("query_source").is_some_and(is_transcript_query) {
                    MapOutcome::Skipped(TRANSCRIPT_COPY)
                } else {
                    api_error(record, log)
                };
            }
            // A compaction that succeeded writes its `compact_boundary` line; a failed one, none.
            ReadEvent::Compaction => {
                return if attribute("success") == Some("true") {
                    MapOutcome::Skipped(TRANSCRIPT_COPY)
                } else {
                    MapOutcome::Unmapped
                };
            }
            ReadEvent::UserPrompt => return user_prompt(record, log),
        }
        // An event without the session it is in or anything that keys its call has nothing to
        // attach to.
        let (Some(place), Some(event)) = (Place::of(record.raw()), ApiRequest::parse(log)) else {
            return MapOutcome::Unmapped;
        };
        let Some(key) = event.call_key(&place) else {
            return MapOutcome::Unmapped;
        };
        let session = place.session;
        let turn = event.prompt.as_ref().map(turn_id);
        let TokenBuckets {
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            output,
        } = event.tokens;
        // pipeline.compactions_without_otel_call reads every Claude Code call from OTel as a
        // compaction's, so a call row for another `query_source` changes that metric too.
        let compaction = event
            .is_compaction
            .then(|| CoreRow::LlmCall(Box::new(event.compaction_call(record, log, &place, &key))));
        let has_implausible_tokens = event.has_implausible_tokens;
        // A side request no transcript line records counts through its facet, so the facet keeps
        // what the request asked for and its tokens. No event counts reasoning apart.
        let mut rows = vec![CoreRow::LlmCallOtel(Box::new(LlmCallOtelRow {
            header: record.header(key.event_id.into(), log.timestamp, event.facet_attributes()),
            session_id: session,
            turn_id: turn,
            duration_ms: event.duration_ms,
            ttft_ms: event.ttft_ms,
            http_status: None,
            requested_model: event.model.clone(),
            reasoning_effort: event.effort.clone(),
            output_reasoning: None,
            cost_reported_nano_usd: event.cost_nano_usd,
            service_tier: None,
            requested_speed: event.requested_speed,
            account: event.account,
            user_email: event.user_email,
            claude_code_organization_id: event.organization,
            claude_code_user_id: event.user_id,
            person: record.raw().person().map(Box::from),
            claude_code_attribution: event.attribution,
            check: TokenCheck {
                input_uncached,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                output,
            },
        }))];
        rows.extend(compaction);
        if has_implausible_tokens {
            rows.push(record.uncounted(
                Some(session),
                ReadEvent::ApiRequest.as_str().parse().ok(),
                Some(key.event_id),
                UncountedReason::ImplausibleTokens,
            ));
        }
        MapOutcome::Mapped(MappedRows::new(rows).expect("the facet row is always there"))
    }
}

/// How a call ended, by its event's [`REQUEST_STATUS`].
fn step_status(request_status: Option<&str>) -> StepStatus {
    match request_status {
        None => StepStatus::Ok,
        Some("failed") => StepStatus::Error,
        Some("cancelled") => StepStatus::Cancelled,
        Some(_) => StepStatus::Unknown,
    }
}

/// The session an OTel record was made in and, when that session is a subagent's, the session
/// tree's root and the agent: `capture::ids` names a subagent's session by its agent, under the
/// root.
struct Place {
    session: SessionId,
    /// The native id `session` is derived from, which keys a row placed in it.
    native_session: NativeId,
    root: Option<SessionId>,
    agent: Option<NativeId>,
}

impl Place {
    /// The record's place; `None` when it names no session.
    fn of(record: &RawRecord) -> Option<Self> {
        let NativeIds {
            session,
            parent_session,
            ..
        } = ids(record);
        let session = session?;
        Some(Self {
            root: parent_session.as_ref().map(session_id),
            agent: parent_session.is_some().then(|| session.clone()),
            session: session_id(&session),
            native_session: session,
        })
    }
}

/// An `api_error` event's `core_error` row: a request of a call no transcript line records that
/// failed for good, after its last attempt (Claude Code 2.1.312), in the session or subagent it was
/// made in (`capture::ids`). Keyed on the last attempt's `client_request_id`, else the
/// `request_id`; an event with neither has nothing to key on. Its `error` is an internal class or
/// the API's message, so it is read only as a template.
fn api_error(record: RowContext<'_>, log: &RawLog) -> MapOutcome {
    let text = |key: &str| log.attributes.get(key).map(String::as_str);
    let id = |key: &str| text(key)?.parse::<NativeId>().ok();
    let (Some(place), Some(key)) = (
        Place::of(record.raw()),
        id("client_request_id").or_else(|| id("request_id")),
    ) else {
        return MapOutcome::Unmapped;
    };
    let error = ErrorRow {
        header: record.header(
            EventId::derive_in(CoreTable::Error, owner(), &[&key]),
            log.timestamp,
            BTreeMap::new(),
        ),
        session_id: place.session,
        turn_id: id("prompt.id").as_ref().map(turn_id),
        llm_call_id: id("request_id").as_ref().map(call_id),
        class: None,
        http_status: text("status_code").and_then(|status| status.parse().ok()),
        api_error_code: None,
        error_fingerprint: None,
        provider: None,
        is_retryable: None,
        requested_speed: requested_speed(text("speed")),
        is_cost_unknown: false,
        claude_code_agent_id: place.agent,
        source_offset: None,
    };
    MapOutcome::Mapped(
        MappedRows::new(
            FallibleRow::Error(error).rows(&KIND, || text("error").and_then(message_template)),
        )
        .expect("the error row is always there"),
    )
}

/// What Claude Code 2.1.312 sends in place of a prompt's text while `OTEL_LOG_USER_PROMPTS` is off,
/// and for a prompt that never entered the session; 2.1.325 also sends it for a machine-origin
/// prompt while `OTEL_LOG_ASSISTANT_RESPONSES` is off.
pub(crate) const REDACTED_PROMPT: &str = "<REDACTED>";

/// A `user_prompt` event of a prompt that never entered the session, which writes no transcript
/// line: a hook dropped it or an interrupt cut it first, so it has no text, setting on or off.
pub(crate) const DROPPED_PROMPT: SkipRule = SkipRule {
    name: RuleName::new("dropped_prompt"),
    source: "for a prompt interrupted, or dropped by a hook, before it entered the session, Claude \
             Code 2.1.312 and 2.1.325 send `user_prompt` with a `prompt_length` of 0 and \
             `<REDACTED>` as `prompt` and `prompt_text`",
    record: SkippedRecord::NothingToWrite,
};

/// A `user_prompt` event's user message, under its own id: the transcript writes the prompt's
/// line too, and the shared message relation shows this one only in a session with no
/// transcript user message. It names the turn the transcript line does, from the same
/// `prompt.id`, and the line's `uuid` as `message.uuid`, which a slash command's event lacks;
/// 2.1.325's event for a queued prompt delivered inside a turn names its `queued_command` line's
/// `source_uuid` there instead. A prompt Claude Code redacted has no content row and names the
/// setting and its length; a dropped prompt is skipped. An event that carries the repository
/// remote also writes the session event that holds it.
fn user_prompt(record: RowContext<'_>, log: &RawLog) -> MapOutcome {
    let text = |key: &str| log.attributes.get(key).map(String::as_str);
    let id = |key: &str| text(key)?.parse::<NativeId>().ok();
    let (Some(prompt), Some(length)) = (
        text("prompt"),
        text("prompt_length").and_then(|length| length.parse::<u64>().ok()),
    ) else {
        return MapOutcome::Malformed;
    };
    // A prompt typed as the marker sends the same event as a withheld one of length 10.
    let is_withheld = prompt == REDACTED_PROMPT;
    if is_withheld && length == 0 {
        return MapOutcome::Skipped(DROPPED_PROMPT);
    }
    let Some(place) = Place::of(record.raw()) else {
        return MapOutcome::Unmapped;
    };
    // `event.sequence` counts every event of a Claude Code process, and `event.timestamp` tells
    // two processes of one session apart. The key names the session the row is placed in, so two
    // subagents' prompts under one parent don't share it.
    let (Some(at), Some(sequence)) = (id("event.timestamp"), id("event.sequence")) else {
        return MapOutcome::Malformed;
    };
    let event_id = EventId::derive_in(
        CoreTable::Message,
        owner(),
        &[&place.native_session, &at, &sequence],
    );
    let repository = text(REPOSITORY_URL)
        .and_then(remote::sanitized)
        .map(|url| repository_event(record, &place, &at, &sequence, url, log.timestamp));
    let prompt_text = if is_withheld {
        PromptText::Withheld(Withheld {
            by: capture::LOG_USER_PROMPTS
                .parse()
                .expect("the setting's name is valid"),
            length,
        })
    } else {
        PromptText::Sent(prompt)
    };
    let message = OtelPrompt {
        header: record.header(event_id, log.timestamp, BTreeMap::new()),
        session_id: place.session,
        turn_id: id("prompt.id").as_ref().map(turn_id),
        native_id: id("message.uuid").unwrap_or(at),
        claude_code_agent_id: place.agent,
        // `user_prompt` also fires for a task notification and names no origin, so it can't say.
        is_injected: None,
        text: prompt_text,
    };
    let mut rows = message.rows();
    rows.extend(repository);
    MapOutcome::Mapped(MappedRows::new(rows).expect("the message row is always there"))
}

/// The session event of `place` that holds the repository remote `url` its prompt states, keyed
/// as the prompt's message is, on the prompt's `event.timestamp` (`at`) and `event.sequence`.
/// Each prompt keeps its own event at its own time, so the session's first remote doesn't depend
/// on which prompt arrives first. It is not a `core_session` row: only a transcript writes that,
/// and the store keeps one row per `event_id`.
fn repository_event(
    record: RowContext<'_>,
    place: &Place,
    at: &NativeId,
    sequence: &NativeId,
    url: Box<str>,
    timestamp: DateTime<Utc>,
) -> CoreRow {
    let event_id = EventId::derive_in(
        CoreTable::SessionEvent,
        owner(),
        &[
            &place.native_session,
            &GIT_REPOSITORY_URL_EVENT_KIND
                .parse()
                .expect("a valid native id"),
            at,
            sequence,
        ],
    );
    CoreRow::SessionEvent(Box::new(SessionEventRow {
        header: record.header(event_id, timestamp, BTreeMap::new()),
        session_id: place.session,
        turn_id: None,
        kind: GIT_REPOSITORY_URL_EVENT_KIND
            .parse()
            .expect("a valid session event kind"),
        title: Some(url),
    }))
}

/// The speed a request asked for from its `speed`, `fast` or `normal`.
pub(crate) fn requested_speed(speed: Option<&str>) -> Option<Speed> {
    match speed {
        Some("fast") => Some(Speed::Fast),
        Some("normal") => Some(Speed::Standard),
        _ => None,
    }
}

/// Whether a call of `query_source` writes transcript lines: the main session's
/// (`repl_main_thread*` and `sdk`) and a subagent's (`agent:*` and `hook_agent`) do. An auxiliary
/// call, such as `hook_prompt`, writes none (Claude Code 2.1.312).
pub(crate) fn is_transcript_query(query_source: &str) -> bool {
    query_source.starts_with("repl_main_thread")
        || query_source.starts_with("agent:")
        || matches!(query_source, "sdk" | "hook_agent")
}

/// What keys the call an `api_request` event describes.
struct CallKey {
    event_id: EventId<LlmCallRow>,
    /// The native id the call row keeps: the request id, else the event's `event.timestamp`.
    native_id: NativeId,
}

/// The attributes of one `api_request` event that this module reads.
struct ApiRequest {
    prompt: Option<NativeId>,
    /// None when the API's response had no `request-id` header, as a gateway's can.
    request_id: Option<NativeId>,
    /// `event.timestamp` and `event.sequence`, which key an event as in [`user_prompt`].
    at: Option<NativeId>,
    sequence: Option<NativeId>,
    model: Option<ModelId>,
    effort: Option<ReasoningEffort>,
    /// None known when it names a count its model can't have, so that no total takes one.
    tokens: TokenBuckets,
    has_implausible_tokens: bool,
    duration_ms: Option<u64>,
    ttft_ms: Option<u64>,
    cost_nano_usd: Option<u64>,
    requested_speed: Option<Speed>,
    /// Only a claude.ai login's events carry it, its organization and its email.
    account: Option<Box<str>>,
    user_email: Option<Box<str>>,
    organization: Option<Box<str>>,
    user_id: Option<Box<str>>,
    attribution: ClaudeCodeAttribution,
    is_compaction: bool,
    /// Whether a transcript line holds the reply too.
    is_transcript_call: bool,
    status: StepStatus,
}

impl ApiRequest {
    /// The facet's attributes: the status of a reply that ended early, and the mark of a reply whose
    /// transcript line can't share the facet's key, since its response had no request id.
    fn facet_attributes(&self) -> BTreeMap<String, String> {
        let status = (self.status != StepStatus::Ok).then(|| {
            (
                CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE,
                self.status.as_str().to_owned(),
            )
        });
        let is_unkeyed = self.request_id.is_none() && self.is_transcript_call;
        let unkeyed = is_unkeyed.then(|| (CLAUDE_CODE_UNKEYED_CALL_ATTRIBUTE, "true".to_owned()));
        status
            .into_iter()
            .chain(unkeyed)
            .map(|(key, value)| (key.to_owned(), value))
            .collect()
    }

    /// The call's key; `None` when nothing keys it. Its event keys a call the API gave no request
    /// id, whose transcript line is keyed on the message the event doesn't name.
    fn call_key(&self, place: &Place) -> Option<CallKey> {
        if let Some(request_id) = &self.request_id {
            return Some(CallKey {
                event_id: call_id(request_id),
                native_id: request_id.clone(),
            });
        }
        let (at, sequence) = (self.at.as_ref()?, self.sequence.as_ref()?);
        Some(CallKey {
            event_id: EventId::derive(owner(), &[&place.native_session, at, sequence]),
            native_id: at.clone(),
        })
    }

    /// The call row of a compaction's summary request, in `place` under `key`, which only the event
    /// `log` records.
    fn compaction_call(
        &self,
        record: RowContext<'_>,
        log: &RawLog,
        place: &Place,
        key: &CallKey,
    ) -> LlmCallRow {
        let turn = self.prompt.as_ref().map(turn_id);
        LlmCallRow {
            header: record.header(key.event_id.into(), log.timestamp, BTreeMap::new()),
            step: StepHeader {
                root_session_id: place.root,
                status: self.status,
                ..ended_step(place.session, turn, log.timestamp, self.duration_ms)
            },
            request_id: key.native_id.clone(),
            claude_code_api_request_id: None,
            claude_code_agent_id: place.agent.clone(),
            claude_code_agent_name: None,
            source_offset: None,
            requested_model: self.model.clone(),
            served_model: None,
            reasoning_effort: self.effort.clone(),
            output_reasoning: None,
            tokens: self.tokens,
            service_tier: None,
            claude_code_inference_geo: None,
            speed: None,
            requested_speed: self.requested_speed,
        }
    }

    /// The event, or `None` when a number doesn't parse.
    fn parse(log: &RawLog) -> Option<Self> {
        let text = |key: &str| log.attributes.get(key).map(String::as_str);
        let id = |key: &str| text(key)?.parse::<NativeId>().ok();
        let count = |key: &str| text(key).map(str::parse::<u64>).transpose();
        let readings = readings(log);
        let has_implausible_tokens = readings.is_err();
        Some(Self {
            prompt: id("prompt.id"),
            request_id: id("request_id"),
            at: id("event.timestamp"),
            sequence: id("event.sequence"),
            model: text("model").and_then(|model| model.parse().ok()),
            effort: text("effort").and_then(|effort| effort.parse().ok()),
            tokens: readings.unwrap_or_default(),
            has_implausible_tokens,
            duration_ms: count("duration_ms").ok()?,
            ttft_ms: count("ttft_ms").ok()?,
            cost_nano_usd: match text("cost_usd") {
                Some(dollars) => Some(nano_usd(dollars)?),
                None => None,
            },
            requested_speed: requested_speed(text("speed")),
            account: id("user.account_uuid").map(|account| account.as_str().into()),
            user_email: text("user.email").map(Box::from),
            organization: id("organization.id").map(|organization| organization.as_str().into()),
            user_id: id("user.id").map(|user| user.as_str().into()),
            attribution: ClaudeCodeAttribution {
                skill: text("skill.name").map(Box::from),
                mcp_server: text("mcp_server.name").map(Box::from),
                mcp_tool: text("mcp_tool.name").map(Box::from),
                agent: text("agent.name").and_then(|agent| agent.parse().ok()),
                plugin: text("plugin.name").map(Box::from),
            },
            is_compaction: text("query_source") == Some(COMPACT),
            is_transcript_call: text("query_source").is_some_and(is_transcript_query),
            status: step_status(text(REQUEST_STATUS).filter(|status| !status.is_empty())),
        })
    }
}

pub(crate) fn readings(log: &RawLog) -> Result<TokenBuckets, UncountedReason> {
    let text = |key: &str| log.attributes.get(key).map(String::as_str);
    // Check the reported parts before splitting. An overflowing sum or a clamped part can
    // hide an impossible count, leaving only the smaller numbers on the facet.
    let tokens = |key: &str| {
        let mut number = serde_json::Deserializer::from_str(text(key)?);
        let tokens = scry_pipeline::token_count(&mut number).ok().flatten();
        Some(tokens.filter(|_| number.end().is_ok()).unwrap_or(u64::MAX))
    };
    let counts = [
        tokens("input_tokens"),
        tokens("cache_read_tokens"),
        tokens("cache_creation_tokens"),
        tokens("cache_creation_5m_tokens"),
        tokens("cache_creation_1h_tokens"),
        tokens("output_tokens"),
    ];
    let tokens_max = call_tokens_max(text("model"));
    let has_implausible_tokens = counts.into_iter().flatten().any(|count| count > tokens_max);
    if has_implausible_tokens {
        return Err(UncountedReason::ImplausibleTokens);
    }
    let [input_uncached, cache_read, total, five, one, output] = counts;
    let cache_writes = CacheWrites::split(total, five, one);
    Ok(TokenBuckets {
        input_uncached,
        cache_read,
        cache_write_5m: cache_writes.five_minutes,
        cache_write_1h: cache_writes.one_hour,
        output,
    })
}

/// A dollar amount as Claude Code writes it (`0.0123`, `1e-7`) in nano-dollars; `None` when it
/// isn't a finite, non-negative amount below 2^53 nano-dollars.
fn nano_usd(dollars: &str) -> Option<u64> {
    const LIMIT: f64 = 9_007_199_254_740_992.0;
    let nanos = (dollars.parse::<f64>().ok()? * 1e9).round();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked to be a whole number in 0..2^53, which u64 holds exactly"
    )]
    (0.0..LIMIT).contains(&nanos).then_some(nanos as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dollars_become_nano_dollars_and_bad_amounts_none() {
        assert_eq!(nano_usd("0.25"), Some(250_000_000));
        assert_eq!(nano_usd("1e-7"), Some(100));
        assert_eq!(nano_usd("0.0000000014"), Some(1));
        for bad in ["-0.1", "NaN", "inf", "", "1e300"] {
            assert_eq!(nano_usd(bad), None, "{bad}");
        }
    }
}
