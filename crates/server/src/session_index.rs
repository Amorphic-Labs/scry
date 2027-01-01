//! The session index: the blocks each session's records sit in, so a session's replay reads only
//! those blocks. A harness's scans write it from the records they read, and the replay runner
//! rebuilds a stream's history from raw when the stream's recorded index version isn't
//! [`SESSION_INDEX_VERSION`].

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{Harness, RawRecord, RawSignal, record_session, record_text_session};
use scry_schema::{RawTable, SessionBlockRow, SessionId, StreamName, TenantId};
use scry_store::server::replay::IndexedStream;
use scry_store::{Postgres, PostgresError};

use crate::normalize::streams_by_table;

/// The session index's version. Raising it rebuilds the index from raw, and a replay reads only
/// the current version's rows; raise it whenever a harness's `ids` would place a stored record
/// in another session, or [`record_text_session`] a line that names none. The runner also
/// rebuilds new streams, which have no recorded version yet.
pub(crate) const SESSION_INDEX_VERSION: u32 = 4;

/// Deletes the recorded index version of every stream none of `harnesses`' normalizers read, so
/// the runner rebuilds a stream that a later start reads again: its scan skips the stream's
/// records until then.
pub(crate) async fn retire_stale_index_versions(
    postgres: &Postgres,
    harnesses: &[Arc<dyn Harness>],
) -> Result<(), PostgresError> {
    let mut running = Vec::new();
    for harness in harnesses {
        for (table, streams) in streams_by_table(&harness.normalizers()) {
            let kind = &harness.def().kind;
            running.extend(streams.into_iter().map(|stream| IndexedStream {
                harness: kind.clone(),
                table,
                stream,
            }));
        }
    }
    postgres.retire_stale_index_versions(&running).await
}

/// `records`, read from `table`, counted per (tenant, session, stream, block), each row with
/// the newest of its records' times.
pub(crate) fn session_blocks(
    harness: &dyn Harness,
    table: RawTable,
    records: &[RawRecord],
) -> Vec<SessionBlockRow> {
    let mut index = SessionBlocks::default();
    for record in records {
        index.add(harness, record);
    }
    index.into_rows(harness, table)
}

type BlockKey = (TenantId, Option<SessionId>, StreamName, u64);

/// Records per session block, accumulated as a scan identifies each record's session.
#[derive(Default)]
pub(crate) struct SessionBlocks(BTreeMap<BlockKey, (u64, DateTime<Utc>)>);

impl SessionBlocks {
    /// Counts one record in the session `harness`'s ids name, which it returns, or in none. A
    /// record that names none also lists its block, without a count, under the session its file is
    /// named after: that session's purge deletes it, and no replay reads it as the session's.
    pub(crate) fn add(&mut self, harness: &dyn Harness, record: &RawRecord) -> Option<SessionId> {
        let session = record_session(harness, record);
        self.list(record, session, 1);
        if session.is_none()
            && let Some(of_file) = record_text_session(harness, record)
        {
            self.list(record, Some(of_file), 0);
        }
        session
    }

    /// Adds `count` to the records of `session` in `record`'s block, and its time.
    fn list(&mut self, record: &RawRecord, session: Option<SessionId>, count: u64) {
        let key = (
            record.tenant_id,
            session,
            record.stream.clone(),
            record.block,
        );
        let time = record_time(record);
        let (listed, newest) = self.0.entry(key).or_insert((0, time));
        *listed += count;
        *newest = (*newest).max(time);
    }

    /// The index rows for a single scan or rebuild of `table`.
    pub(crate) fn into_rows(self, harness: &dyn Harness, table: RawTable) -> Vec<SessionBlockRow> {
        self.0
            .into_iter()
            .map(
                |((tenant_id, session, stream, block), (record_count, ts))| SessionBlockRow {
                    tenant_id,
                    harness: harness.def().kind.clone(),
                    session_id: session,
                    raw_table: table,
                    stream,
                    block,
                    record_count,
                    index_version: SESSION_INDEX_VERSION,
                    ts,
                },
            )
            .collect()
    }
}

/// When a record happened: a log's time, a span's start, or a metric point's time.
pub(crate) fn record_time(record: &RawRecord) -> DateTime<Utc> {
    match &record.signal {
        RawSignal::Log(log) => log.timestamp,
        RawSignal::Span(span) => span.start,
        RawSignal::Metric(metric) => metric.time,
    }
}

#[cfg(test)]
mod tests {
    use scry_pipeline::envelope;

    use super::*;
    use crate::fixtures::{EventsHarness, transcript_record};

    #[test]
    fn a_record_that_names_no_session_lists_its_block_under_the_one_its_file_is_named_after() {
        let record = |offset, body, file: &str| {
            let mut record = transcript_record(
                offset,
                1,
                DateTime::UNIX_EPOCH,
                body,
                &[(envelope::FILE, file)],
            );
            record.stream = EventsHarness::stream();
            record
        };
        let listed = |records: &[RawRecord]| -> Vec<(Option<SessionId>, u64)> {
            session_blocks(&EventsHarness::new(1), RawTable::Logs, records)
                .into_iter()
                .map(|row| (row.session_id, row.record_count))
                .collect()
        };
        let (own, nameless) = (
            record(0, "a:1:x", "/p/a.jsonl"),
            record(1, "-:2:y", "/p/a.jsonl"),
        );
        let of_file = Some(EventsHarness::session("a"));
        assert_eq!(
            listed(std::slice::from_ref(&nameless)),
            [(None, 1), (of_file, 0)]
        );
        assert_eq!(listed(&[own, nameless]), [(None, 1), (of_file, 1)]);
    }
}
