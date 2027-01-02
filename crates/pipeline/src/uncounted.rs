//! The row of a record no total counts, which says where the record is and why.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use scry_schema::{
    CoreRow, EventId, LlmCallId, RecordKind, SessionId, UncountedReason, UncountedRecordRow,
};

use crate::fields::content_digest;
use crate::{RawLog, RawRecord, RawSignal, RecordOutcome, RowContext, envelope};

impl RowContext<'_> {
    /// The `core_uncounted_record` row of the record, a `record_kind` record in `session_id`, which
    /// isn't counted for `reason`, and whose reply is `llm_call_id`'s when it names one. A re-sent
    /// record gives the same row.
    pub fn uncounted(
        self,
        session_id: Option<SessionId>,
        record_kind: Option<RecordKind>,
        llm_call_id: Option<LlmCallId>,
        reason: UncountedReason,
    ) -> CoreRow {
        let raw = self.raw();
        let source_offset = raw.file_offset();
        let event_id = EventId::for_uncounted_record(
            &raw.stream,
            session_id,
            source_offset,
            reason,
            &content_digest(raw),
        );
        let (file, line) = match &raw.signal {
            RawSignal::Log(log) => (
                log.attributes
                    .get(envelope::FILE)
                    .and_then(|file| file.parse().ok()),
                log.attributes
                    .get(envelope::LINE)
                    .and_then(|line| line.parse().ok()),
            ),
            RawSignal::Span(_) | RawSignal::Metric(_) => (None, None),
        };
        CoreRow::UncountedRecord(Box::new(UncountedRecordRow {
            header: self.header(
                event_id,
                raw.uncounted_time().unwrap_or_else(|| raw.time()),
                BTreeMap::new(),
            ),
            session_id,
            record_kind,
            llm_call_id,
            reason,
            file,
            line,
            source_offset,
        }))
    }
}

impl RecordOutcome {
    /// Why `record`, whose outcome this is, counts toward no total; `None` for one that is counted,
    /// for one a rule says holds nothing to count, and for an unmapped record of no file: a harness's
    /// telemetry repeats what its files hold, and pipeline health counts it by kind.
    pub fn uncounted_reason(self, record: &RawRecord) -> Option<UncountedReason> {
        match self {
            Self::Malformed => Some(UncountedReason::Damaged),
            Self::Oversized => Some(UncountedReason::TooLarge),
            Self::Unmapped => record.file_offset().map(|_| UncountedReason::UnknownKind),
            Self::Mapped | Self::KnownCopy(_) | Self::Skipped(_) => None,
        }
    }
}

impl RawRecord {
    /// When an uncounted line was written, else when the line before it was.
    pub fn uncounted_time(&self) -> Option<DateTime<Utc>> {
        let RawSignal::Log(log) = &self.signal else {
            return None;
        };
        written_at(log).or_else(|| self.preceding_time())
    }
}

/// When the line was written. A cut line can still give the time if it is the first field.
fn written_at(log: &RawLog) -> Option<DateTime<Utc>> {
    #[derive(serde::Deserialize)]
    struct Written {
        timestamp: DateTime<Utc>,
    }
    let at = if let Ok(line) = serde_json::from_str::<Written>(&log.body) {
        line.timestamp
    } else {
        let first = log.body.trim_start().strip_prefix('{')?.trim_start();
        let time = first
            .strip_prefix(r#""timestamp""#)?
            .trim_start()
            .strip_prefix(':')?;
        serde_json::Deserializer::from_str(time)
            .into_iter()
            .next()?
            .ok()?
    };
    at.timestamp_nanos_opt().map(|_| at)
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use scry_schema::TenantId;
    use uuid::Uuid;

    use super::*;

    /// A line of a file with `body`, read on 2 January 2026.
    fn line(offset: &str, body: &str) -> RawRecord {
        RawRecord {
            block: 1,
            offset: 0,
            tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
            stream: "test.lines".parse().expect("a valid stream"),
            resource: BTreeMap::new(),
            host: None,
            harness_version: None,
            signal: RawSignal::Log(RawLog {
                timestamp: day(2),
                event_name: String::new(),
                body: body.to_owned(),
                attributes: [
                    (envelope::FILE, "/work/s-1.jsonl"),
                    (envelope::LINE, "3"),
                    (envelope::OFFSET, offset),
                ]
                .map(|(key, value)| (key.to_owned(), value.to_owned()))
                .into(),
                trace_id: None,
                span_id: None,
            }),
        }
    }

    fn day(day: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, day, 0, 0, 0)
            .single()
            .expect("a valid time")
    }

    fn damaged(record: &RawRecord) -> UncountedRecordRow {
        match RowContext::new(record, 1).uncounted(None, None, None, UncountedReason::Damaged) {
            CoreRow::UncountedRecord(row) => *row,
            other => panic!("an uncounted record: {other:?}"),
        }
    }

    #[test]
    fn an_uncounted_line_names_its_file_its_line_and_when_it_was_written() {
        let cut = r#"{"timestamp":"2026-01-01T00:00:00.000Z","type":"assist"#;
        let row = damaged(&line("80", cut));
        assert_eq!(
            row.file.map(|file| file.to_string()).as_deref(),
            Some("/work/s-1.jsonl")
        );
        assert_eq!((row.line, row.source_offset), (Some(3), Some(80)));
        assert_eq!(row.header.ts, day(1));
    }

    #[test]
    fn a_nested_time_cannot_move_a_record_to_another_day() {
        let text = r#"{"payload":{"timestamp":"2026-01-03T00:00:00Z"}, "timestamp": "2026-01-01T00:00:00Z"}"#;
        assert_eq!(damaged(&line("0", text)).header.ts, day(1));
        let nested = r#"{"payload":{"timestamp":"2026-01-03T00:00:00Z"}}"#;
        assert_eq!(damaged(&line("0", nested)).header.ts, day(2));
    }

    #[test]
    fn an_undated_record_keeps_the_preceding_time_even_when_json_is_cut() {
        for harness in ["claude-code", "codex"] {
            for body in [
                "{",
                r#"{"type":"new","payload":{"timestamp":"2026-01-03T00:00:00Z"}}"#,
            ] {
                let mut record = line("80", body);
                record.stream = format!("{harness}.lines").parse().expect("stream");
                record
                    .resource
                    .insert(format!("{harness}.preceding_time"), day(1).to_rfc3339());
                let row = damaged(&record);
                assert_eq!(row.header.ts, day(1));
                let replay = record.readable().into_owned();
                assert_eq!(damaged(&replay).header.ts, day(1));
                assert_eq!(replay.readable().as_ref(), &replay);
                let RawSignal::Log(log) = &replay.signal else {
                    unreachable!()
                };
                if body == "{" {
                    assert_eq!(log.body, body);
                } else {
                    assert_eq!(written_at(log), Some(day(1)));
                    assert_eq!(log.timestamp, day(1));
                }
                assert_eq!(record.time(), day(2));
            }
        }
    }

    #[test]
    fn a_line_without_a_time_a_row_can_store_takes_when_it_was_read() {
        for body in [
            "not json",
            r#"{"timestamp":"9999-01-01T00:00:00Z"}"#,
            r#"{"timestamp":"soon"}"#,
        ] {
            assert_eq!(damaged(&line("0", body)).header.ts, day(2), "{body}");
        }
    }

    #[test]
    fn two_lines_cut_to_the_same_text_are_two_records_and_a_line_sent_again_is_one() {
        let id = |offset| damaged(&line(offset, "{")).header.event_id;
        assert_ne!(id("0"), id("80"));
        assert_eq!(id("80"), id("80"));
    }
}
