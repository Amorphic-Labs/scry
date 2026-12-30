//! A deterministic generator of synthetic transcripts and OTLP call events, with the token
//! totals the `scry.tokens` metric must report for them.

use std::collections::BTreeMap;
use std::ops::Range;

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};

use crate::normalize::CALL_EVENT;
use crate::{GENERATED_VERSION, KIND, SERVICE_NAME};

/// The generator's output: every transcript, every OTLP call event and the totals they add up
/// to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Generated {
    /// One file per session, children before their parents.
    pub transcripts: Vec<Transcript>,
    /// One OTLP latency event per call, in call order.
    pub call_events: Vec<CallEvent>,
    /// The tokens of every call, per `scry.tokens` series; a bucket a call leaves unknown adds
    /// nothing.
    pub totals: BTreeMap<TokenSeries, u64>,
    /// The day every generated time falls in.
    pub day: Range<DateTime<Utc>>,
}

/// One session's transcript file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transcript {
    /// The session's id, which also names the file (`<session>.jsonl`).
    pub session: String,
    /// Whether the session sits below a parent.
    pub has_parent: bool,
    /// The JSON lines, without their line ends.
    pub lines: Vec<String>,
}

/// One call's OTLP latency event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallEvent {
    /// The event's time, in nanoseconds since the Unix epoch.
    pub time_unix_nanos: u64,
    /// The record's body: empty, except for one event that carries [`secret`].
    pub body: String,
    /// The event's attributes: the call's ids and its latency.
    pub attributes: BTreeMap<&'static str, String>,
}

/// One `scry.tokens` series: its dimension values, in the metric's order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TokenSeries {
    /// The served model.
    pub model: String,
    /// The token bucket.
    pub kind: String,
    /// The harness.
    pub harness: String,
    /// The speed, `""` when unknown.
    pub speed: String,
}

/// 2026-10-01T00:00:00Z, the first session's start, in seconds since the Unix epoch.
const START_UNIX_SECONDS: i64 = 1_790_812_800;
const SECONDS_PER_DAY: u64 = 24 * 60 * 60;

/// Three session trees: each root has a subagent child, and the first child has its own.
const TREES: [&[&str]; 3] = [
    &["s-1", "s-1-1", "s-1-1-1"],
    &["s-2", "s-2-1"],
    &["s-3", "s-3-1"],
];
const TURNS_PER_SESSION: u64 = 2;
const CALLS_PER_TURN: u64 = 3;

/// A synthetic GitHub token, built at run time so no secret scanner flags this file: the
/// sanitizer tags it (`scry.secret.*`) wherever it appears.
pub fn secret() -> String {
    let alphabet = b"aZ3kQ9mW2xV7pL5nR8tY4cJ6hB1gF0dS";
    let token: String = (0..36_usize)
        .map(|i| char::from(alphabet[(i * 7 + i / 5) % alphabet.len()]))
        .collect();
    format!("ghp_{token}")
}

impl Generated {
    /// The same output on every call: seven sessions, two turns each, three calls a turn.
    #[expect(
        clippy::new_without_default,
        reason = "the output is one fixed corpus, not a default value"
    )]
    pub fn new() -> Self {
        let mut transcripts = Vec::new();
        let mut call_events = Vec::new();
        let mut totals = BTreeMap::new();
        let mut call_number = 0_u64;
        for tree in TREES {
            for (depth, &session) in tree.iter().enumerate() {
                let parent = depth.checked_sub(1).map(|up| tree[up]);
                let mut lines = vec![
                    json!({
                        "type": "session", "version": GENERATED_VERSION, "session_id": session,
                        "parent_session_id": parent, "ts": at(call_number),
                    })
                    .to_string(),
                ];
                for turn_number in 1..=TURNS_PER_SESSION {
                    let turn = format!("{session}-t{turn_number}");
                    lines.push(
                        json!({"type": "turn", "session_id": session, "turn_id": turn, "ts": at(call_number)})
                            .to_string(),
                    );
                    for _ in 0..CALLS_PER_TURN {
                        call_number += 1;
                        let call = Call::new(call_number);
                        call.add_to(&mut totals);
                        let call_id = format!("c-{call_number}");
                        let note = (call_number == 1).then(secret);
                        let mut line = json!({
                            "type": "call", "session_id": session, "turn_id": turn, "call_id": call_id,
                            "ts": at(call_number), "model": call.model, "speed": call.speed,
                        });
                        for (kind, tokens) in call.buckets {
                            line[kind] = tokens.into();
                        }
                        if let Some(note) = &note {
                            line["note"] = note.as_str().into();
                        }
                        lines.push(line.to_string());
                        call_events.push(CallEvent {
                            time_unix_nanos: unix_nanos(call_number),
                            body: note.unwrap_or_default(),
                            attributes: BTreeMap::from([
                                ("session_id", session.to_owned()),
                                ("turn_id", turn.clone()),
                                ("call_id", call_id),
                                ("duration_ms", (900 + call_number * 10).to_string()),
                                ("ttft_ms", (200 + call_number).to_string()),
                                ("http_status", "200".to_owned()),
                            ]),
                        });
                    }
                    lines.push(
                        json!({"type": "turn_end", "session_id": session, "turn_id": turn, "ts": at(call_number), "status": "ok"})
                            .to_string(),
                    );
                }
                lines.push(
                    json!({"type": "session_end", "session_id": session, "ts": at(call_number), "status": "ok"})
                        .to_string(),
                );
                transcripts.push(Transcript {
                    session: session.to_owned(),
                    has_parent: parent.is_some(),
                    lines,
                });
            }
        }
        // Children first, so a caller that writes files in order sends each parent after its child.
        transcripts.sort_by_key(|transcript| std::cmp::Reverse(transcript.session.len()));
        Self {
            transcripts,
            call_events,
            totals,
            day: instant(0)..instant(SECONDS_PER_DAY),
        }
    }
}

/// The OTLP/JSON logs request carrying `events`, as the synthetic harness exports them.
pub fn logs_request(events: &[CallEvent]) -> Value {
    let records: Vec<Value> = events
        .iter()
        .map(|event| {
            let attributes: Vec<Value> = event
                .attributes
                .iter()
                .map(|(key, value)| json!({"key": key, "value": {"stringValue": value}}))
                .collect();
            json!({
                "timeUnixNano": event.time_unix_nanos.to_string(),
                "eventName": CALL_EVENT,
                "body": {"stringValue": event.body},
                "attributes": attributes,
            })
        })
        .collect();
    json!({"resourceLogs": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": SERVICE_NAME}}]},
        "scopeLogs": [{"logRecords": records}],
    }]})
}

/// One call's model, speed and known token buckets, varied by its number.
struct Call {
    model: &'static str,
    speed: Option<&'static str>,
    buckets: Vec<(&'static str, u64)>,
}

impl Call {
    fn new(n: u64) -> Self {
        let buckets = [
            ("input_uncached", Some(100 + n)),
            ("cache_read", Some(1000 + 10 * n)),
            ("cache_write_5m", (!n.is_multiple_of(4)).then_some(5 * n)),
            ("cache_write_1h", (n.is_multiple_of(5)).then_some(7)),
            ("output", Some(50 + 3 * n)),
        ];
        Self {
            model: if n.is_multiple_of(2) {
                "synth-large"
            } else {
                "synth-small"
            },
            speed: (n.is_multiple_of(3)).then_some("fast"),
            buckets: buckets
                .into_iter()
                .filter_map(|(kind, tokens)| Some((kind, tokens?)))
                .collect(),
        }
    }

    fn add_to(&self, totals: &mut BTreeMap<TokenSeries, u64>) {
        for &(kind, tokens) in &self.buckets {
            let series = TokenSeries {
                model: self.model.to_owned(),
                kind: kind.to_owned(),
                harness: KIND.to_owned(),
                speed: self.speed.unwrap_or_default().to_owned(),
            };
            *totals.entry(series).or_default() += tokens;
        }
    }
}

/// The instant `seconds` after the start.
fn instant(seconds: u64) -> DateTime<Utc> {
    DateTime::from_timestamp(START_UNIX_SECONDS + seconds.cast_signed(), 0)
        .expect("within chrono's range")
}

/// The instant `seconds` after the start, as a line's RFC 3339 `ts`.
fn at(seconds: u64) -> String {
    instant(seconds).to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn unix_nanos(seconds: u64) -> u64 {
    (START_UNIX_SECONDS.cast_unsigned() + seconds) * 1_000_000_000
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use scry_pipeline::{MapOutcome, Normalizer as _, RawLog, RawRecord, RawSignal, RowContext};
    use scry_sanitizer::Policy;
    use scry_schema::CoreRow;

    use super::*;
    use crate::normalize::TranscriptNormalizer;

    #[test]
    fn the_output_is_the_same_on_every_call() {
        assert_eq!(Generated::new(), Generated::new());
    }

    #[test]
    fn every_time_falls_in_the_day() {
        let generated = Generated::new();
        let day = &generated.day;
        assert_eq!(day.end - day.start, chrono::TimeDelta::days(1));
        let line_times = generated
            .transcripts
            .iter()
            .flat_map(|transcript| &transcript.lines)
            .map(|line| {
                let line: Value = serde_json::from_str(line).expect("JSON");
                DateTime::parse_from_rfc3339(line["ts"].as_str().expect("a time"))
                    .expect("RFC 3339")
                    .to_utc()
            });
        let event_times = generated
            .call_events
            .iter()
            .map(|event| DateTime::from_timestamp_nanos(event.time_unix_nanos.cast_signed()));
        for time in line_times.chain(event_times) {
            assert!(day.contains(&time), "{time} is outside the day");
        }
    }

    #[test]
    fn each_call_has_its_own_id_and_one_line_and_one_event_carry_a_secret_the_sanitizer_tags() {
        let generated = Generated::new();
        let call_ids: BTreeSet<&str> = generated
            .call_events
            .iter()
            .map(|event| event.attributes["call_id"].as_str())
            .collect();
        assert_eq!(call_ids.len(), generated.call_events.len());

        let secret = secret();
        let lines = generated
            .transcripts
            .iter()
            .flat_map(|transcript| &transcript.lines)
            .filter(|line| line.contains(&secret))
            .count();
        let events = generated
            .call_events
            .iter()
            .filter(|event| event.body == secret)
            .count();
        assert_eq!((lines, events), (1, 1));
        let rules: Vec<Box<str>> = Policy::local()
            .scan(secret.as_bytes())
            .into_iter()
            .map(|found| found.rule)
            .collect();
        assert_eq!(rules, [Box::from("github-pat")]);
    }

    #[test]
    fn children_come_before_their_parents() {
        let generated = Generated::new();
        let position = |session: &str| {
            generated
                .transcripts
                .iter()
                .position(|transcript| transcript.session == session)
                .expect("generated")
        };
        assert!(position("s-1-1-1") < position("s-1-1"));
        assert!(position("s-1-1") < position("s-1"));
    }

    #[test]
    fn the_corpus_has_seven_sessions_and_42_calls() {
        let generated = Generated::new();
        assert_eq!(
            (generated.transcripts.len(), generated.call_events.len()),
            (7, 42)
        );
    }

    #[test]
    fn the_totals_equal_the_buckets_the_normalizer_reads() {
        let generated = Generated::new();
        let normalizer = TranscriptNormalizer::new(
            KIND.parse().expect("valid"),
            crate::TRANSCRIPT.parse().expect("valid"),
        );
        let mut totals = BTreeMap::new();
        for line in generated.transcripts.iter().flat_map(|t| &t.lines) {
            let raw = RawRecord {
                block: 1,
                offset: 0,
                tenant_id: "0b1d6f5e-3c2a-4f7b-9e8d-1a2b3c4d5e6f"
                    .parse()
                    .expect("valid"),
                stream: crate::TRANSCRIPT.parse().expect("valid"),
                resource: BTreeMap::new(),
                host: None,
                harness_version: None,
                signal: RawSignal::Log(RawLog {
                    timestamp: DateTime::UNIX_EPOCH,
                    event_name: String::new(),
                    body: line.clone(),
                    attributes: BTreeMap::new(),
                    trace_id: None,
                    span_id: None,
                }),
            };
            let MapOutcome::Mapped(rows) = normalizer.map(RowContext::new(&raw, 1)) else {
                panic!("every generated line maps: {line}");
            };
            for row in rows.as_slice() {
                let CoreRow::LlmCall(call) = row else {
                    continue;
                };
                let tokens = call.tokens;
                for (kind, count) in [
                    ("input_uncached", tokens.input_uncached),
                    ("cache_read", tokens.cache_read),
                    ("cache_write_5m", tokens.cache_write_5m),
                    ("cache_write_1h", tokens.cache_write_1h),
                    ("output", tokens.output),
                ] {
                    let Some(count) = count else { continue };
                    let series = TokenSeries {
                        model: call.served_model.as_ref().expect("set").as_str().to_owned(),
                        kind: kind.to_owned(),
                        harness: KIND.to_owned(),
                        speed: call.speed.map_or("", |speed| speed.as_str()).to_owned(),
                    };
                    *totals.entry(series).or_default() += count;
                }
            }
        }
        assert_eq!(totals, generated.totals);
        // Some calls leave a bucket unknown, so a null never reads as 0.
        assert!(totals.keys().any(|series| series.kind == "cache_write_1h"));
    }
}
