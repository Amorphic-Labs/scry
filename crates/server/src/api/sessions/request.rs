//! What a Claude Code model call sent, read on demand for one model-call step, a page of its
//! messages at a time.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use scry_feature_sessions::{
    self as sessions, CallRequest, RequestHashes, RequestMessage, RequestParts, RequestSources,
    Runs,
};
use scry_query::PickedRevision;
use scry_schema::{ClaudeCodeApiRequestId, LlmCallId, NativeId, Sha256Hash};
use scry_store::{ClickHouse, ClickHouseQueryError, ReaderPool};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::{ContentBlock, ContentRevision, Message, MessageRole, message};
use crate::api::{Params, PathParams};
use crate::caller::Caller;
use crate::metrics::invalid;
use crate::session_ref::SessionRef;
use crate::{App, Problem, ProblemKind};

/// The messages a page holds when the request names no limit.
const DEFAULT_LIMIT: u64 = 50;

/// The most messages a page holds.
const LIMIT_MAX: u64 = 200;

/// The path of a model call's request.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct CallPath {
    /// The call's session.
    session_id: SessionRef,
    /// The model-call step.
    call_id: LlmCallId,
}

/// Which page of a request's messages to read.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct RequestPageParams {
    /// The index of the page's first message, from 0; 0 when absent. The page holds the
    /// messages from `start` up to `start + limit`, that one excluded.
    start: Option<u64>,
    /// The most messages to return, from 1 to 200; 50 when absent.
    #[param(minimum = 1, maximum = 200)]
    limit: Option<u64>,
}

/// What a model call sent.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum CallRequestPage {
    /// Claude Code recorded the request.
    Recorded(Box<RecordedRequestPage>),
    /// Claude Code didn't record the request.
    NotRecorded {
        /// Why Claude Code didn't record it.
        reason: NotRecordedReason,
    },
}

/// One page of a recorded request's messages: the page that starts at message 0, which carries
/// the request's `head`, or a later one, which doesn't.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
// Only ever serialized, never deserialized, so `untagged`'s one deserialization error doesn't
// arise. A first page also matches the later page's schema, so the first page is listed first:
// a client takes the first branch that parses, as the generated Zod union does.
#[serde(untagged)]
pub(crate) enum RecordedRequestPage {
    /// The page that starts at message 0.
    First(Box<FirstRequestPage>),
    /// A page that starts after message 0.
    Later(RequestMessagesPage),
}

/// The page of a recorded request that starts at message 0.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct FirstRequestPage {
    /// The request's system prompt, tools, settings and withheld fields.
    head: RequestHead,
    /// The page's messages.
    #[serde(flatten)]
    messages: RequestMessagesPage,
}

/// A page of a recorded request's messages.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct RequestMessagesPage {
    /// How many messages the request holds.
    total: u64,
    /// The index of the first message the call's own request added; the ones before it it kept
    /// from the request before it.
    own_from: u64,
    /// The page's messages, in order.
    items: Vec<RequestItem>,
    /// The next page's `start`; null on the last page.
    #[schema(required = true)]
    next_start: Option<u64>,
}

/// A recorded request's system prompt, tools, settings and withheld fields, which the page that
/// starts at message 0 carries.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct RequestHead {
    /// The system prompt and tools; null when no stored part holds them.
    #[schema(required = true)]
    shape: Option<RequestShape>,
    /// The body's other fields; null when the request recorded none.
    #[schema(required = true)]
    settings: Option<RequestSettings>,
    /// The body fields Claude Code left out of its record, such as `thinking`; empty when it left
    /// none out.
    withheld: Vec<String>,
}

/// Why a model call's request isn't recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NotRecordedReason {
    /// The call names no request record: Claude Code versions before request records began
    /// (between 2.1.297 and 2.1.312) wrote none, and no other harness writes one.
    NoRecord,
    /// The call names a request record Claude Code didn't write, as it refuses to in a forked
    /// session.
    NotWritten,
}

/// One message of a request.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum RequestItem {
    /// A run of transcript messages whose blocks together form the message, each with its own
    /// content and revision, revealed through the `message` source.
    Transcript {
        /// Its index in the request.
        index: u64,
        /// Who wrote it.
        role: MessageRole,
        /// The run's messages in file order.
        messages: Vec<Message>,
    },
    /// A message Claude Code stored in its request records, a blob, revealed through the
    /// `request_part` source by `part_id` at `revision`.
    Blob {
        /// Its index in the request.
        index: u64,
        /// Who wrote it; null when its record names no role this API knows.
        #[schema(required = true)]
        role: Option<MessageRole>,
        /// The stored part's `event_id`.
        part_id: String,
        /// Its blocks, in order, each secret as a `[secret:<rule>:<index>]` placeholder.
        blocks: Vec<ContentBlock>,
        /// The stored part's revision.
        revision: ContentRevision,
    },
    /// No stored request names the message, as when the request it kept it from isn't stored,
    /// so no stored record can resolve it.
    Unnamed {
        /// Its index in the request.
        index: u64,
    },
    /// No stored record resolves the message's hash.
    Unresolved {
        /// Its index in the request.
        index: u64,
        /// The hash the request names it by, 64 hex characters.
        hash: String,
        /// Why no stored record resolves it.
        reason: UnresolvedReason,
    },
}

/// Why no stored record resolves a request's message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UnresolvedReason {
    /// A turn of the session before the request isn't linked yet: its lines may hold the message
    /// once it settles.
    Pending,
    /// Every turn before the request is linked, and no stored blob, nor whole run before the
    /// request, holds the message.
    NotFound,
}

impl From<sessions::UnresolvedReason> for UnresolvedReason {
    fn from(reason: sessions::UnresolvedReason) -> Self {
        match reason {
            sessions::UnresolvedReason::Pending => Self::Pending,
            sessions::UnresolvedReason::NotFound => Self::NotFound,
        }
    }
}

/// A request's system prompt and tools, from the part that stores them, revealed through the
/// `request_part` source.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct RequestShape {
    /// The part's `event_id`.
    part_id: String,
    /// The system prompt, as JSON text; null when the request sent none.
    #[schema(required = true)]
    system: Option<String>,
    /// The tools, as JSON text; null when the request sent none.
    #[schema(required = true)]
    tools: Option<String>,
    /// The part's revision.
    revision: ContentRevision,
}

/// A request's body fields other than its messages, system prompt and tools, revealed through
/// the `request_settings` source.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct RequestSettings {
    /// The request attempt's `event_id`.
    attempt_id: String,
    /// The fields, such as `model` and `max_tokens`, as JSON text; null when none were recorded.
    #[schema(required = true)]
    params: Option<String>,
    /// Each `cache_control` value with the JSON path of the body object that held it, as JSON
    /// text; null when none were recorded.
    #[schema(required = true)]
    cache_control: Option<String>,
    /// The row's revision.
    revision: ContentRevision,
}

/// Reads what a model call sent: its request's messages, a page at a time, each resolved to the
/// transcript messages that hold it or the request record that stored it, and on the first page
/// the system prompt, tools and other body fields. Only Claude Code records requests. A page
/// holds the messages from index `start` (0 when absent), 50 of them unless `limit` asks for 1 to
/// 200; `next_start` is the next page's `start`.
#[utoipa::path(
    get,
    path = "/api/v0/sessions/{session_id}/llm-calls/{call_id}/request",
    tag = "sessions",
    params(
        ("session_id" = String, Path, description = "The session: its `event_id`, 32 hex characters, its harness's own id, or the start of either"),
        ("call_id" = String, Path, description = "The model-call step's `id`, 32 hex characters"),
        RequestPageParams,
    ),
    responses(
        (status = 200, description = "A page of the request, or why it isn't recorded", body = CallRequestPage),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No session has this id, or it has no model call of this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn call_request(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(CallPath {
        session_id,
        call_id,
    }): PathParams<CallPath>,
    Params(params): Params<RequestPageParams>,
) -> Result<Json<CallRequestPage>, Problem> {
    let tenant = app.content_reader_tenant(caller).await?;
    let range = params.parse()?;
    let session_id = session_id.find(&app, tenant).await?;
    let clickhouse = &app.stores.clickhouse;
    let read = CallRequest {
        tenant,
        session: session_id,
        call: call_id,
    };

    // The session, the call's attempt and the session's attempts, which the walk needs whole.
    let (native_id_query, call_query, attempts_query) =
        (read.native_id(), read.call_attempt(), read.attempts());
    let (native_ids, calls, attempts) = tokio::try_join!(
        clickhouse.fetch_in(ReaderPool::Session, &native_id_query),
        clickhouse.fetch_in(ReaderPool::Session, &call_query),
        clickhouse.fetch_in(ReaderPool::Session, &attempts_query),
    )
    .map_err(Problem::internal)?;
    let (Some(native_id), Some(call)) = (native_ids.first(), calls.first()) else {
        return Err(Problem::new(ProblemKind::NotFound));
    };
    let Some(attempt_id) = call.attempt else {
        return Ok(Json(CallRequestPage::NotRecorded {
            reason: NotRecordedReason::NoRecord,
        }));
    };
    let Some(hashes) = RequestHashes::walk(&attempts, attempt_id) else {
        return Ok(Json(CallRequestPage::NotRecorded {
            reason: NotRecordedReason::NotWritten,
        }));
    };
    let recorded = RecordedRequest {
        read,
        native_session: &native_id.native_id,
        hashes: &hashes,
    };
    let page = recorded
        .page(clickhouse, range)
        .await
        .map_err(Problem::internal)?;
    Ok(Json(CallRequestPage::Recorded(Box::new(page))))
}

/// Where a page of a request's messages starts, and how many it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PageRange {
    /// The first message's index.
    start: u64,
    /// The most messages it holds.
    limit: u64,
}

impl RequestPageParams {
    /// The page these parameters ask for; refused when the limit is out of range.
    fn parse(self) -> Result<PageRange, Problem> {
        let Self { start, limit } = self;
        let start = start.unwrap_or(0);
        let limit = match limit {
            None => DEFAULT_LIMIT,
            Some(limit @ 1..=LIMIT_MAX) => limit,
            Some(limit) => {
                return Err(invalid(format!(
                    "`limit` must be from 1 to {LIMIT_MAX}, not {limit}"
                )));
            }
        };
        Ok(PageRange { start, limit })
    }
}

/// A recorded request of a model call, its messages walked from its session's attempts.
struct RecordedRequest<'a> {
    read: CallRequest,
    /// The session's own id, which keys its request record parts.
    native_session: &'a NativeId,
    /// The request's messages, as hashes, and its own attempt.
    hashes: &'a RequestHashes,
}

impl RecordedRequest<'_> {
    /// The page of the request's messages in `range`, each resolved, with the request's head on
    /// the page that starts at message 0.
    async fn page(
        &self,
        clickhouse: &ClickHouse,
        range: PageRange,
    ) -> Result<RecordedRequestPage, ClickHouseQueryError> {
        let Self {
            read,
            native_session,
            hashes,
        } = *self;
        let attempt = hashes.attempt();
        let is_first = range.start == 0;
        let end = range.start.saturating_add(range.limit);
        let entries = hashes.page(range.start, end);

        // The page's blobs and, on the first page, the shape and settings; the session's runs,
        // which name the transcript lines to read; and whether a turn before the request is still
        // to be linked.
        let page_hashes: Vec<Sha256Hash> = entries.iter().filter_map(|entry| entry.hash).collect();
        let shape_hash = attempt.shape_hash.filter(|_| is_first);
        let (run_lines_query, parts_read, settings_query, tool_calls_query, unlinked_query) = (
            read.run_lines(),
            read.parts(native_session, &page_hashes, shape_hash),
            read.settings(attempt.id),
            sessions::tool_call_ids(read.tenant, read.session),
            read.has_unlinked_turn(attempt.source_offset),
        );
        let (run_lines, parts, settings, tool_calls, unlinked) = tokio::try_join!(
            clickhouse.fetch_in(ReaderPool::Session, &run_lines_query),
            clickhouse.fetch_in(ReaderPool::Session, &parts_read.query),
            async {
                if is_first {
                    clickhouse
                        .fetch_in(ReaderPool::Session, &settings_query)
                        .await
                } else {
                    Ok(Vec::new())
                }
            },
            clickhouse.fetch_in(ReaderPool::Session, &tool_calls_query),
            clickhouse.fetch_in(ReaderPool::Session, &unlinked_query),
        )?;
        let runs = Runs::new(&run_lines);

        // The transcript lines of the runs the page's hashes name, with their tool results.
        let line_ids = runs.lines_of(&entries);
        let transcript = read.lines(&line_ids);
        let (lines_query, results_query) = (transcript.messages(), transcript.results());
        let (lines, results) = tokio::try_join!(
            clickhouse.fetch_in(ReaderPool::Session, &lines_query),
            clickhouse.fetch_in(ReaderPool::Session, &results_query),
        )?;

        let RequestParts { blobs, shape } = parts_read.by_kind(parts);
        let sources = RequestSources {
            runs,
            blobs,
            lines: lines.into_iter().map(|line| (line.id, line)).collect(),
            tools: sessions::PageTools::new(tool_calls, results),
            has_unlinked_turns: unlinked.first().is_some_and(|row| row.has_unlinked),
        };
        let items = sources
            .items(&entries, attempt.source_offset)
            .into_iter()
            .map(|item| request_item(item, &sources.tools))
            .collect();
        let total = hashes.message_count();
        let messages = RequestMessagesPage {
            total,
            own_from: hashes.own_from(),
            items,
            next_start: (end < total).then_some(end),
        };
        if !is_first {
            return Ok(RecordedRequestPage::Later(messages));
        }
        let head = RequestHead {
            shape: shape.map(RequestShape::from),
            settings: settings
                .into_iter()
                .next()
                .map(|row| request_settings(attempt.id, row)),
            withheld: attempt.withheld.clone(),
        };
        Ok(RecordedRequestPage::First(Box::new(FirstRequestPage {
            head,
            messages,
        })))
    }
}

impl From<sessions::RequestShape> for RequestShape {
    fn from(shape: sessions::RequestShape) -> Self {
        let sessions::RequestShape {
            part,
            system,
            tools,
            revision,
        } = shape;
        Self {
            part_id: part.to_string(),
            system,
            tools,
            revision: revision.into(),
        }
    }
}

/// The wire form of attempt `attempt`'s settings `row`.
fn request_settings(
    attempt: ClaudeCodeApiRequestId,
    row: sessions::RequestSettingsRow,
) -> RequestSettings {
    let sessions::RequestSettingsRow {
        params,
        cache_control,
        normalizer_version,
        content_hash,
    } = row;
    RequestSettings {
        attempt_id: attempt.to_string(),
        params,
        cache_control,
        revision: PickedRevision {
            normalizer_version,
            content_hash,
        }
        .into(),
    }
}

/// A request's message in the wire form, its transcript messages' tool blocks joined to their
/// calls and results in `tools`.
fn request_item(item: sessions::RequestItem, tools: &sessions::PageTools) -> RequestItem {
    let sessions::RequestItem {
        index,
        message: source,
    } = item;
    match source {
        RequestMessage::Transcript { role, lines } => RequestItem::Transcript {
            index,
            role: role.into(),
            messages: lines.into_iter().map(|line| message(line, tools)).collect(),
        },
        RequestMessage::Blob {
            part,
            role,
            blocks,
            revision,
        } => RequestItem::Blob {
            index,
            role: role.map(MessageRole::from),
            part_id: part.to_string(),
            blocks: blocks.into_iter().map(ContentBlock::from).collect(),
            revision: revision.into(),
        },
        RequestMessage::Unnamed => RequestItem::Unnamed { index },
        RequestMessage::Unresolved { hash, reason } => RequestItem::Unresolved {
            index,
            hash: hash.to_string(),
            reason: reason.into(),
        },
    }
}

#[cfg(test)]
mod tests {
    use chrono::DateTime;
    use scry_schema::{EventId, HarnessKind};

    use super::*;

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "a page of every item kind and both refusals, against one fixture"
    )]
    fn a_request_page_serializes_to_the_wire_form_the_web_parses() {
        let revision = |normalizer_version, content_hash| PickedRevision {
            normalizer_version,
            content_hash,
        };
        let line = sessions::MessageRow {
            id: EventId::from_bytes([1; 16]),
            turn_id: Some(EventId::from_bytes([2; 16])),
            parent_id: None,
            ts: DateTime::UNIX_EPOCH,
            role: scry_schema::MessageRole::Assistant,
            harness: HarnessKind::ClaudeCode,
            is_sidechain: false,
            is_injected: Some(false),
            is_api_error: false,
            llm_call_id: Some(EventId::from_bytes([3; 16])),
            thread_offset: 100,
            blocks: Some(r#"[{"type":"text","text":"Done."}]"#.to_owned()),
            normalizer_version: Some(11),
            content_hash: Some(9_007_199_254_740_993),
            withheld_by: None,
            withheld_length: None,
        };
        let tools = sessions::PageTools::default();
        let items = [
            sessions::RequestItem {
                index: 0,
                message: RequestMessage::Transcript {
                    role: scry_schema::MessageRole::Assistant,
                    lines: vec![line],
                },
            },
            sessions::RequestItem {
                index: 1,
                message: RequestMessage::Blob {
                    part: EventId::from_bytes([4; 16]),
                    role: Some(scry_schema::MessageRole::System),
                    blocks: vec![sessions::ContentBlock::Text(
                        "token [secret:test-rule:0]".to_owned(),
                    )],
                    revision: revision(11, u64::MAX),
                },
            },
            sessions::RequestItem {
                index: 2,
                message: RequestMessage::Unresolved {
                    hash: Sha256Hash::from_bytes([5; 32]),
                    reason: sessions::UnresolvedReason::Pending,
                },
            },
            sessions::RequestItem {
                index: 3,
                message: RequestMessage::Unnamed,
            },
        ];
        let shape = sessions::RequestShape {
            part: EventId::from_bytes([6; 16]),
            system: Some(r#"[{"type":"text","text":"Be brief."}]"#.to_owned()),
            tools: Some("[]".to_owned()),
            revision: revision(11, 12),
        };
        let messages = |items: Vec<RequestItem>, next_start| RequestMessagesPage {
            total: 6,
            own_from: 2,
            items,
            next_start,
        };
        let first = items
            .into_iter()
            .map(|item| request_item(item, &tools))
            .collect();
        let pages = [
            CallRequestPage::Recorded(Box::new(RecordedRequestPage::First(Box::new(
                FirstRequestPage {
                    head: RequestHead {
                        shape: Some(RequestShape::from(shape)),
                        settings: Some(request_settings(
                            ClaudeCodeApiRequestId::from_bytes([8; 16]),
                            sessions::RequestSettingsRow {
                                params: Some(r#"{"model":"claude-opus-5-5"}"#.to_owned()),
                                cache_control: None,
                                normalizer_version: 11,
                                content_hash: 13,
                            },
                        )),
                        withheld: vec!["thinking".to_owned()],
                    },
                    messages: messages(first, Some(4)),
                },
            )))),
            // A later page carries no head.
            CallRequestPage::Recorded(Box::new(RecordedRequestPage::Later(messages(
                vec![RequestItem::Unnamed { index: 4 }],
                None,
            )))),
            CallRequestPage::NotRecorded {
                reason: NotRecordedReason::NoRecord,
            },
            CallRequestPage::NotRecorded {
                reason: NotRecordedReason::NotWritten,
            },
        ];
        let wire: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/llm-call-request.json"
        ))
        .expect("the fixture is JSON");
        assert_eq!(
            serde_json::to_value(pages).expect("serialize the pages"),
            wire
        );
    }

    #[test]
    fn a_page_starts_at_message_0_unless_asked_and_a_limit_out_of_range_is_refused() {
        let params = |start, limit| RequestPageParams { start, limit };
        assert_eq!(
            params(None, None).parse().ok(),
            Some(PageRange {
                start: 0,
                limit: 50
            })
        );
        assert_eq!(
            params(Some(200), Some(200)).parse().ok(),
            Some(PageRange {
                start: 200,
                limit: 200
            })
        );
        for limit in [0, 201] {
            assert!(params(None, Some(limit)).parse().is_err(), "{limit}");
        }
    }
}
