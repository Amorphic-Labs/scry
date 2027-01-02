//! Claude Code's running total of a session's tokens, its transcript's `cost-state` lines, to
//! `core_session_metric` rows.
//!
//! The transcript doesn't list every call Claude Code makes: a compaction's and a web search
//! helper's leave no `assistant` line. This total counts them, and the calls of the session's
//! subagents, so what it holds past the listed calls is theirs (scry-query's call lines).

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use scry_count::{CallKey, CallLine, Held, LineOrigin, ModelCallLine, Tokens};
use scry_pipeline::{
    CallReading, MapOutcome, MappedRows, RawLog, RawRecord, RowContext, RuleName, SkipRule,
    SkippedRecord, call_tokens, token_count,
};
use scry_schema::{
    CLAUDE_CODE_SESSION_TOKENS_METRIC, CLAUDE_CODE_SOURCE_OFFSET_ATTRIBUTE, CoreRow, CoreTable,
    EventId, MetricPoint, ModelId, NativeId, PointValue, SessionMetricRow, SessionTokenType,
    Temporality, TokenBuckets, UncountedReason, UsageSource,
};
use serde::Deserialize;

use super::{owner, session_id};
use crate::capture::COPIED_ANSWER_AT;

/// A total of no tokens, which a session writes before its first call.
pub(crate) const NO_TOKENS: SkipRule = SkipRule {
    name: RuleName::new("no_tokens"),
    source: "Claude Code 2.1.312 writes `cost-state` with an empty `modelUsage` when the session \
             has called no model",
    record: SkippedRecord::NothingToWrite,
};

/// A fork's total that goes on from its original's, whose calls it holds beside the fork's own.
pub(crate) const CARRIED_TOTAL: SkipRule = SkipRule {
    name: RuleName::new("carried_total"),
    source: "Claude Code 2.1.332 and 2.1.358: `--fork-session` restores the original's `cost-state`, its \
             `startTime` included, so the fork's total starts before the answers it copied; a fork made \
             in the session itself starts its count after them",
    record: SkippedRecord::NothingToWrite,
};

/// Above this an `f64`, the point's value, can't hold every whole number.
const MAX_EXACT: u64 = 1 << 53;

/// A `cost-state` line: the session's totals since `start_time`. A session that starts its count
/// again states a new one.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CostState {
    session_id: NativeId,
    #[serde(with = "chrono::serde::ts_milliseconds")]
    start_time: DateTime<Utc>,
    model_usage: BTreeMap<ModelId, ModelUsage>,
}

/// One model's totals.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[expect(clippy::struct_field_names, reason = "Claude Code names the fields")]
struct ModelUsage {
    #[serde(default, deserialize_with = "token_count")]
    input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    output_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    cache_read_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default, deserialize_with = "token_count")]
    cache_creation_ephemeral_1h_input_tokens: Option<u64>,
}

impl ModelUsage {
    fn counts(&self) -> [(SessionTokenType, u64); 5] {
        [
            (SessionTokenType::Input, self.input_tokens),
            (SessionTokenType::CacheRead, self.cache_read_input_tokens),
            (
                SessionTokenType::CacheWrite,
                self.cache_creation_input_tokens,
            ),
            (
                SessionTokenType::CacheWriteOneHour,
                self.cache_creation_ephemeral_1h_input_tokens,
            ),
            (SessionTokenType::Output, self.output_tokens),
        ]
        .map(|(token_type, count)| (token_type, count.unwrap_or(0)))
    }
}

/// Keep cumulative readings until the listed replies and their copies have been resolved.
pub(crate) fn readings(raw: &RawRecord, log: &RawLog, at: Option<DateTime<Utc>>) -> CallReading {
    let total: CostState = serde_json::from_str(&log.body).map_err(|_| UncountedReason::Damaged)?;
    let offset = raw.file_offset().ok_or(UncountedReason::Damaged)?;
    let session = session_id(&total.session_id);
    let position = raw.file_position(session);
    let mut lines = Vec::new();
    let start = total.start_time;
    if start.timestamp_nanos_opt().is_none() {
        return Err(UncountedReason::Damaged);
    }
    let resumed = raw.resource.contains_key(crate::capture::RESUMED.as_str());
    let carried = total.is_carried(raw);
    for (model, usage) in total.model_usage {
        let series = format!("cost-state:{start}:{model}")
            .parse()
            .expect("a nonempty id");
        let call = EventId::derive(owner(), &[&total.session_id, &series]);
        let writes = usage.cache_creation_input_tokens.unwrap_or_default();
        let long = usage
            .cache_creation_ephemeral_1h_input_tokens
            .unwrap_or_default();
        let counts = call_tokens(
            TokenBuckets {
                input_uncached: usage.input_tokens,
                cache_read: usage.cache_read_input_tokens,
                cache_write_5m: Some(writes.checked_sub(long).ok_or(UncountedReason::Damaged)?),
                cache_write_1h: Some(long),
                output: usage.output_tokens,
            },
            None,
        )?;
        let reading = |time, offset, model, tokens| CallLine {
            session,
            at: time,
            holds: Held::Model(ModelCallLine {
                position: position.map(|(file, _)| (file, offset)),
                id: CallKey::RunningTotal { call, offset },
                model: Some(model),
                tokens,
                reasoning: 0,
                parts: Box::default(),
                // An undated or restored total is only a starting balance.
                is_finished: at.is_some() && !resumed,
                origin: LineOrigin::Own,
                source: UsageSource::Unlisted,
                speed: None,
                service_tier: None,
                region: None,
            }),
        };
        // Only a fresh series has a known zero. Repeated snapshots share this initial reading.
        if !carried && !resumed && at.is_some() && offset > 0 {
            lines.push(reading(start, 0, model.clone(), Some(Tokens::from([0; 6]))));
        }
        // With no preceding time a restored total is a baseline only.
        lines.push(reading(at.unwrap_or(start), offset, model, counts));
    }
    Ok(lines)
}

/// Maps a `cost-state` line to one point for each model and type with tokens.
pub(super) fn map(record: RowContext<'_>, log: &RawLog) -> MapOutcome {
    let Ok(total) = serde_json::from_str::<CostState>(&log.body) else {
        return MapOutcome::Malformed;
    };
    if total.is_carried(record.raw()) {
        return MapOutcome::Skipped(CARRIED_TOTAL);
    }
    let counts: Vec<_> = total
        .model_usage
        .iter()
        .flat_map(|(model, usage)| usage.counts().map(|(kind, count)| (model, kind, count)))
        .filter(|&(_, _, count)| count > 0)
        .collect();
    if counts.iter().any(|&(_, _, count)| count > MAX_EXACT) {
        return MapOutcome::Malformed;
    }
    let rows = counts
        .into_iter()
        .map(|(model, kind, count)| total.point(record, log.timestamp, model, kind, count))
        .collect();
    MappedRows::new(rows).map_or(MapOutcome::Skipped(NO_TOKENS), MapOutcome::Mapped)
}

impl CostState {
    fn is_carried(&self, raw: &RawRecord) -> bool {
        raw.resource
            .get(COPIED_ANSWER_AT.as_str())
            .and_then(|at| at.parse::<DateTime<Utc>>().ok())
            .is_some_and(|at| self.start_time <= at)
    }

    fn point(
        &self,
        record: RowContext<'_>,
        ts: DateTime<Utc>,
        model: &ModelId,
        kind: SessionTokenType,
        count: u64,
    ) -> CoreRow {
        // A repeated count after a late reply can reduce the remainder. Only a retry of the
        // same line says nothing new.
        let key = serde_json::json!([
            CLAUDE_CODE_SESSION_TOKENS_METRIC,
            self.session_id,
            self.start_time,
            record.raw().file_offset(),
            model,
            kind,
            count,
        ]);
        let key: NativeId = key
            .to_string()
            .parse()
            .expect("a JSON array is a non-empty key part");
        #[expect(
            clippy::cast_precision_loss,
            reason = "checked to be a count that f64 holds exactly"
        )]
        let value = PointValue(count as f64);
        CoreRow::SessionMetric(Box::new(SessionMetricRow {
            header: record.header(
                EventId::derive_in(CoreTable::SessionMetric, owner(), &[&key]),
                ts,
                record
                    .raw()
                    .file_offset()
                    .map(|offset| {
                        (
                            CLAUDE_CODE_SOURCE_OFFSET_ATTRIBUTE.to_owned(),
                            offset.to_string(),
                        )
                    })
                    .into_iter()
                    .collect(),
            ),
            session_id: session_id(&self.session_id),
            metric: CLAUDE_CODE_SESSION_TOKENS_METRIC
                .parse()
                .expect("the metric's name is valid"),
            point: MetricPoint::Sum {
                start: self.start_time,
                temporality: Temporality::Cumulative,
                is_monotonic: true,
            },
            value,
            metric_attributes: BTreeMap::from([
                ("model".to_owned(), model.to_string()),
                ("type".to_owned(), kind.to_string()),
            ]),
        }))
    }
}

#[cfg(test)]
mod tests {
    use scry_pipeline::{Harness as _, RecordOutcome};
    use serde_json::{Value, json};

    use super::super::records::{native, outcome, rows, transcript};
    use super::*;

    /// The running total of session `s-1` since `start`, in milliseconds, with `usage` by model.
    fn total(start: i64, usage: &Value) -> String {
        json!({
            "type": "cost-state", "sessionId": "s-1", "startTime": start, "modelUsage": usage,
            "totalCostUSD": 0.5,
        })
        .to_string()
    }

    /// Each row's id, model, type and value, all of them cumulative points of `s-1`.
    fn points(lines: &[String]) -> Vec<(EventId, String, String, f64)> {
        let records = transcript(lines);
        rows(&records)
            .into_iter()
            .map(|row| {
                let CoreRow::SessionMetric(row) = row else {
                    panic!("only session metrics, got {row:?}");
                };
                assert_eq!(row.session_id, session_id(&native("s-1")));
                assert_eq!(row.header.ts, records[0].time());
                assert_eq!(row.metric.as_str(), CLAUDE_CODE_SESSION_TOKENS_METRIC);
                // Its place tells which calls it counts.
                assert_eq!(
                    row.header.attributes[CLAUDE_CODE_SOURCE_OFFSET_ATTRIBUTE],
                    records[0].file_offset().expect("a file's line").to_string()
                );
                let attribute = |key: &str| row.metric_attributes[key].clone();
                (
                    row.header.event_id,
                    attribute("model"),
                    attribute("type"),
                    row.value.0,
                )
            })
            .collect()
    }

    #[test]
    fn each_models_tokens_are_a_point_of_their_type() {
        let line = total(
            1_000,
            &json!({
                "claude-opus-5-5[1m]": {
                    "inputTokens": 3, "outputTokens": 1000.0, "thinkingTokens": 9,
                    "cacheReadInputTokens": 20, "cacheCreationInputTokens": 30,
                    "cacheCreationEphemeral5mInputTokens": 10,
                    "cacheCreationEphemeral1hInputTokens": 20, "webSearchRequests": 2,
                    "costUSD": 0.5,
                },
                "claude-haiku-4-5": { "inputTokens": 7, "outputTokens": 0 },
            }),
        );
        let read: Vec<(String, String, f64)> = points(&[line])
            .into_iter()
            .map(|(_, model, kind, value)| (model, kind, value))
            .collect();
        let of = |model: &str, kind: &str, value: f64| (model.to_owned(), kind.to_owned(), value);
        assert_eq!(
            read,
            [
                of("claude-haiku-4-5", "input", 7.0),
                of("claude-opus-5-5[1m]", "input", 3.0),
                of("claude-opus-5-5[1m]", "cache_read", 20.0),
                of("claude-opus-5-5[1m]", "cache_write", 30.0),
                of("claude-opus-5-5[1m]", "cache_write_1h", 20.0),
                of("claude-opus-5-5[1m]", "output", 1000.0),
            ]
        );
    }

    /// Stored without a count, the first reading would be read back as none, and the tokens up to
    /// the next one would have nothing to count from.
    #[test]
    fn a_fresh_total_is_stored_from_a_reading_of_zero() {
        let prompt = json!({
            "type": "user", "sessionId": "s-1", "uuid": "u-1",
            "timestamp": "2026-11-02T17:00:02.000Z", "version": "2.1.358",
        });
        let usage = json!({ "claude-opus-5-5": { "inputTokens": 5 } });
        let records = transcript(&[prompt.to_string(), total(1_000, &usage)]);
        let readers: Vec<_> = crate::ClaudeCode::default()
            .storage_normalizers()
            .into_iter()
            .filter(|normalizer| normalizer.reads_whole_stream())
            .collect();
        let read: Vec<_> = scry_pipeline::test_util::rows(&readers, &records[1])
            .into_iter()
            .map(|row| {
                let CoreRow::CallCopy(row) = row else {
                    panic!("only copies, got {row:?}");
                };
                (row.source_offset == Some(0), row.input_uncached, row.output)
            })
            .collect();
        assert_eq!(read, [(true, Some(0), Some(0)), (false, Some(5), None)]);
    }

    #[test]
    fn a_later_reading_can_confirm_a_call_even_when_its_count_did_not_rise() {
        let usage = json!({ "claude-m": { "inputTokens": 30 } });
        let line = total(1_000, &usage);
        let records = transcript(&[line.clone(), line]);
        assert_eq!(rows(&records).len(), 2);
        assert_eq!(rows(&[records[0].clone(), records[0].clone()]).len(), 1);
    }

    #[test]
    fn a_total_that_rose_or_started_again_is_another_point_and_one_read_twice_isnt() {
        let id = |start: i64, count: u64| {
            let usage = json!({ "claude-opus-5-5": { "inputTokens": count } });
            let points = points(&[total(start, &usage)]);
            points[0].0
        };
        assert_eq!(id(1_000, 5), id(1_000, 5));
        assert_ne!(id(1_000, 5), id(1_000, 6));
        assert_ne!(id(1_000, 5), id(2_000, 5));
    }

    #[test]
    fn a_forks_total_counts_when_it_starts_after_the_answers_it_copied() {
        let answer = |requester: &str| {
            json!({
                "type": "assistant", "sessionId": "s-1", "requestSessionId": requester,
                "timestamp": "2026-11-02T17:00:02.000Z", "version": "2.1.358",
            })
            .to_string()
        };
        let usage = json!({ "claude-opus-5-5": { "inputTokens": 5 } });
        let answered_at = 1_793_638_802_000;
        let of = |requester: &str, start: i64| {
            let records = transcript(&[answer(requester), total(start, &usage)]);
            outcome(&records[1])
        };
        assert_eq!(
            of("s-0", answered_at - 60_000),
            RecordOutcome::Skipped(CARRIED_TOTAL)
        );
        assert_eq!(of("s-0", answered_at + 1_000), RecordOutcome::Mapped);
        // An answer that names its own session is no copy.
        assert_eq!(of("s-1", answered_at - 60_000), RecordOutcome::Mapped);
    }

    #[test]
    fn a_total_without_tokens_writes_nothing_and_one_with_no_count_is_damaged() {
        let of = |usage: &Value| outcome(&transcript(&[total(1_000, usage)])[0]);
        for empty in [
            json!({}),
            json!({ "claude-opus-5-5": { "inputTokens": 0, "costUSD": 0 } }),
        ] {
            assert_eq!(of(&empty), RecordOutcome::Skipped(NO_TOKENS), "{empty}");
        }
        for count in [json!(-1), json!(1.5), json!(1e300), json!("5")] {
            let usage = json!({ "claude-opus-5-5": { "inputTokens": count } });
            assert_eq!(of(&usage), RecordOutcome::Malformed, "{usage}");
        }
    }
}
