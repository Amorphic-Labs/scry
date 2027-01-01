//! The session index: the blocks each session's records sit in, so a session's replay reads only
//! those blocks. A harness's scans write it from the records they read, and the replay runner
//! rebuilds a stream's history from raw when the stream's recorded index version isn't
//! [`SESSION_INDEX_VERSION`].

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{Harness, RawRecord, RawSignal};
use scry_schema::{Owner, RawTable, SessionBlockRow, SessionId, StreamName, TenantId};
use scry_store::server::replay::IndexedStream;
use scry_store::{Postgres, PostgresError};

use crate::normalize::streams_by_table;

/// The session index's version. Raising it rebuilds the index from raw, and a replay reads only
/// the current version's rows; raise it whenever a harness's `ids` would place a stored record
/// in another session. A stream a harness's normalizers start reading needs no raise: the
/// runner rebuilds each stream whose recorded index version isn't this one.
pub(crate) const SESSION_INDEX_VERSION: u32 = 3;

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

/// The session `harness`'s ids place `record` in, with the id its normalizers derive; `None`
/// when they name none.
pub(crate) fn record_session(harness: &dyn Harness, record: &RawRecord) -> Option<SessionId> {
    let native = harness.ids(record).session?;
    Some(SessionId::derive(
        Owner::Harness(&harness.def().kind),
        &[&native],
    ))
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
        index.add(record, record_session(harness, record));
    }
    index.into_rows(harness, table)
}

type BlockKey = (TenantId, Option<SessionId>, StreamName, u64);

/// Records per session block, accumulated as a scan identifies each record's session.
#[derive(Default)]
pub(crate) struct SessionBlocks(BTreeMap<BlockKey, (u64, DateTime<Utc>)>);

impl SessionBlocks {
    /// Counts one record, including one that names no session.
    pub(crate) fn add(&mut self, record: &RawRecord, session: Option<SessionId>) {
        let key = (
            record.tenant_id,
            session,
            record.stream.clone(),
            record.block,
        );
        let time = record_time(record);
        let (count, newest) = self.0.entry(key).or_insert((0, time));
        *count += 1;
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
