//! A compaction's summary request to its compaction. Claude Code 2.1.312 writes no transcript line
//! for the request, and neither the `compact_boundary` line nor the OTel `compaction` event names
//! it, so the compaction row can't: OTel's `api_request` with `query_source` `compact` is its only
//! record, which the OTel normalizer writes as a call.

use std::time::Duration;

use scry_pipeline::{LinkInput, Linker, Related};
use scry_schema::{CoreRow, CoreTable, EdgeKind, Link, LinkerId, StepStatus, UnitKind};

use crate::OTEL;

/// Links each compaction of a settled session to the one OTel call of the session that ended
/// within it and neither failed nor was cancelled. A compaction runs from its start (its
/// `durationMs` before its boundary line) to its end, both included: the request ends after the
/// compaction starts and before its boundary line is built. A compaction without a `durationMs`
/// spans only its boundary line's instant. A compaction with no such call or several stays
/// unlinked, never guessed.
pub(crate) struct Summary {
    id: LinkerId,
}

impl Summary {
    pub(crate) fn new() -> Self {
        Self {
            id: "claude-code.summary".parse().expect("a valid linker id"),
        }
    }
}

impl Linker for Summary {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Session
    }

    // The session end settles the unit before the idle timeout.
    fn reads(&self) -> &[CoreTable] {
        &[
            CoreTable::LlmCall,
            CoreTable::Compaction,
            CoreTable::SessionEnd,
        ]
    }

    fn related(&self) -> Related {
        Related::Nothing
    }

    // An agent can work for hours without the idle wait's pause, compacting many times, and
    // each compaction's cost stays apart from it until its request links.
    fn wait_max(&self) -> Option<Duration> {
        Some(Duration::from_mins(30))
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        // Only a compaction's summary request is a Claude Code call from OTel; a try that failed
        // or was cancelled wrote no summary.
        let requests: Vec<_> = input
            .rows
            .iter()
            .filter_map(|row| match row {
                CoreRow::LlmCall(call)
                    if call.header.stream.as_str() == OTEL
                        && !matches!(
                            call.step.status,
                            StepStatus::Error | StepStatus::Cancelled
                        ) =>
                {
                    Some((call.header.event_id, call.step.end_time?))
                }
                _ => None,
            })
            .collect();
        let mut links = Vec::new();
        for row in input.rows {
            let CoreRow::Compaction(compaction) = row else {
                continue;
            };
            let Some(end) = compaction.step.end_time else {
                continue;
            };
            let within = compaction.step.start_time..=end;
            let mut inside = requests.iter().filter(|(_, ended)| within.contains(ended));
            if let (Some(&(request, _)), None) = (inside.next(), inside.next()) {
                links.push(Link::Edge {
                    kind: EdgeKind::SummaryOf,
                    child: request,
                    parent: compaction.header.event_id,
                });
            }
        }
        links
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use scry_pipeline::RawSignal;
    use serde_json::json;

    use super::*;
    use crate::TRANSCRIPT;
    use crate::capture::fixture::log_record;
    use crate::link::conversation::link_session;
    use crate::normalize::conversation::records::{rows, transcript};

    fn at(second: u32) -> DateTime<Utc> {
        format!("2026-11-02T17:00:{second:02}Z")
            .parse()
            .expect("a valid time")
    }

    /// The `compact_boundary` line `uuid` of session `s-1`, written at `second` after a
    /// compaction of `duration_ms`, when given.
    fn boundary(uuid: &str, second: u32, duration_ms: Option<u64>) -> String {
        let mut metadata = json!({ "trigger": "auto", "preTokens": 18_812 });
        if let Some(duration_ms) = duration_ms {
            metadata["durationMs"] = duration_ms.into();
        }
        json!({
            "type": "system", "subtype": "compact_boundary", "uuid": uuid, "sessionId": "s-1",
            "timestamp": at(second).to_rfc3339(), "compactMetadata": metadata,
        })
        .to_string()
    }

    /// The transcript assistant line `uuid` of session `s-1`, answering call `request_id` at
    /// `second`.
    fn answer(uuid: &str, request_id: &str, second: u32) -> String {
        json!({
            "type": "assistant", "uuid": uuid, "sessionId": "s-1", "requestId": request_id,
            "timestamp": at(second).to_rfc3339(),
            "message": {
                "id": format!("msg_{request_id}"), "model": "claude-haiku-5-5", "role": "assistant",
                "content": [{ "type": "text", "text": "42" }], "stop_reason": "end_turn",
                "usage": { "input_tokens": 9, "output_tokens": 3 },
            },
        })
        .to_string()
    }

    /// The OTel `api_request` of summary request `id` of session `s-1`, sent at `second`.
    fn request(id: &str, second: u32) -> scry_pipeline::RawRecord {
        log_record(
            OTEL,
            "",
            &[
                ("event.name", "api_request"),
                ("session.id", "s-1"),
                ("request_id", id),
                ("query_source", "compact"),
                ("input_tokens", "18000"),
                ("output_tokens", "2100"),
            ],
            at(second),
        )
    }

    /// The `event_id` of the first row of `table` that `records` map to.
    fn id_of(records: &[scry_pipeline::RawRecord], table: CoreTable) -> scry_schema::EventId {
        rows(records)
            .iter()
            .find(|row| row.table() == table)
            .expect("a row of the table")
            .header()
            .event_id
    }

    #[test]
    fn a_compaction_links_the_one_summary_request_that_ended_within_it() {
        let lines = transcript(&[
            answer("u-0", "req_hook", 15),
            boundary("u-1", 20, Some(10_000)),
            boundary("u-2", 50, Some(10_000)),
        ]);
        let summary = request("req_summary", 19);
        // A failed compaction's request, before the second compaction started.
        let earlier = request("req_failed", 30);
        let records: Vec<_> = lines.iter().cloned().chain([summary, earlier]).collect();
        // A transcript call, such as a post-compact hook's, that ended within the first
        // compaction: the transcript records no call's end, so give it its line's time, and its
        // stream alone keeps it out.
        let mut read = rows(&records);
        for row in &mut read {
            if let CoreRow::LlmCall(call) = row
                && call.header.stream.as_str() == TRANSCRIPT
            {
                call.step.end_time = Some(call.step.start_time);
            }
        }
        assert_eq!(
            link_session(&Summary::new(), &read, &[]),
            [Link::Edge {
                kind: EdgeKind::SummaryOf,
                child: id_of(&[request("req_summary", 19)], CoreTable::LlmCall),
                parent: id_of(&lines[1..2], CoreTable::Compaction),
            }]
        );
    }

    #[test]
    fn a_compaction_with_two_requests_within_it_links_nothing() {
        let two: Vec<_> = transcript(&[boundary("u-1", 20, Some(10_000))])
            .into_iter()
            .chain([request("req_a", 12), request("req_b", 19)])
            .collect();
        assert_eq!(link_session(&Summary::new(), &rows(&two), &[]), Vec::new());
    }

    #[test]
    fn a_compaction_links_the_try_that_wrote_its_summary_beside_one_that_ended_early() {
        for status in ["failed", "cancelled"] {
            let lines = transcript(&[boundary("u-1", 20, Some(10_000))]);
            let mut early = request("req_a", 12);
            let RawSignal::Log(log) = &mut early.signal else {
                panic!("a log record");
            };
            log.attributes
                .insert("request_status".to_owned(), status.to_owned());
            let whole = request("req_b", 19);
            let records: Vec<_> = lines
                .iter()
                .cloned()
                .chain([early, whole.clone()])
                .collect();
            assert_eq!(
                link_session(&Summary::new(), &rows(&records), &[]),
                [Link::Edge {
                    kind: EdgeKind::SummaryOf,
                    child: id_of(&[whole], CoreTable::LlmCall),
                    parent: id_of(&lines, CoreTable::Compaction),
                }]
            );
        }
    }

    #[test]
    fn a_compaction_without_a_duration_links_only_a_request_that_ended_at_its_boundary() {
        let lines = transcript(&[boundary("u-1", 20, None)]);
        let at_boundary = request("req_a", 20);
        let records: Vec<_> = lines
            .iter()
            .cloned()
            .chain([request("req_before", 19), at_boundary.clone()])
            .collect();
        assert_eq!(
            link_session(&Summary::new(), &rows(&records), &[]),
            [Link::Edge {
                kind: EdgeKind::SummaryOf,
                child: id_of(&[at_boundary], CoreTable::LlmCall),
                parent: id_of(&lines, CoreTable::Compaction),
            }]
        );
    }
}
