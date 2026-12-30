//! `core_pipeline_range`: the record counts of the normalize loop's planned ranges and of
//! replays. It doesn't come from a raw record, so it carries no [`RowHeader`](super::RowHeader).

use std::collections::BTreeMap;

use chrono::{DateTime, DurationRound as _, TimeDelta, Utc};
use serde::{Deserialize, Serialize};

use crate::class::Column;
use crate::{
    EventId, HarnessVersion, NormalizerId, RawTable, RecordKind, SessionId, StreamName, TenantId,
};

/// Whose records one `core_pipeline_range` row counts within one normalize pass or replay.
///
/// One tenant's records of one stream, harness version and kind, in one session or, for records
/// that name none, in one raw block, whose time falls in one hour. A replay of a session, or of
/// the blocks of records that name none, then owns exactly the rows that count its records.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct RangeCountKey {
    /// The data owner of the records.
    pub tenant_id: TenantId,
    /// The records' stream.
    pub stream: StreamName,
    /// The harness version the records state; `None` when they state none.
    pub harness_version: Option<HarnessVersion>,
    /// The records' kind; `None` for records whose kind can't be read.
    pub record_kind: Option<RecordKind>,
    /// The records' session, or the raw block of records that name none.
    pub counted_in: CountedIn,
    /// The start of the hour the records' time falls in.
    hour: DateTime<Utc>,
}

impl RangeCountKey {
    /// The key of records of `tenant_id`, `stream`, `harness_version` and `record_kind` in
    /// `counted_in` whose time falls in the hour of `time`.
    pub fn new(
        tenant_id: TenantId,
        stream: StreamName,
        harness_version: Option<HarnessVersion>,
        record_kind: Option<RecordKind>,
        counted_in: CountedIn,
        time: DateTime<Utc>,
    ) -> Self {
        Self {
            tenant_id,
            stream,
            harness_version,
            record_kind,
            counted_in,
            // Only a time past what nanoseconds since the epoch hold fails, and it keeps its own
            // bucket.
            hour: time.duration_trunc(TimeDelta::hours(1)).unwrap_or(time),
        }
    }

    /// The start of the hour the records' time falls in.
    pub const fn hour(&self) -> DateTime<Utc> {
        self.hour
    }
}

/// Where the records of one [`RangeCountKey`] are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CountedIn {
    /// A session, as the session index places its records.
    Session(SessionId),
    /// A raw block, for a connector's records and for records that name no session.
    Block(u64),
}

impl CountedIn {
    /// The session; `None` for a raw block.
    pub const fn session_id(self) -> Option<SessionId> {
        match self {
            Self::Session(session_id) => Some(session_id),
            Self::Block(_) => None,
        }
    }
}

/// A `core_pipeline_range` row: how one normalize pass or replay counted the records of one
/// [`RangeCountKey`].
///
/// Only the normalizer that accounts for a kind counts its records, so each raw record is
/// counted once across every normalizer that reads it. A replay replaces the rows of its
/// session, or of its blocks of records that name none, whichever normalizer and version wrote
/// them, so a record counts once, under the newest version that counted it. The store inserts
/// a pass's rows only where their (`tenant_id`, `event_id`) isn't stored yet, so a retried
/// range writes once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipelineRangeRow {
    /// The data owner of the records counted; leads the sort key.
    pub tenant_id: TenantId,
    /// [`EventId::for_range_count`] of the pass's or replay's counts token and the row's
    /// [`RangeCountKey`], so a rerun gives the same id.
    pub event_id: EventId,
    /// The records' session; `None` for a connector's records and for records that name none.
    pub session_id: Option<SessionId>,
    /// The normalizer that counted the records.
    pub normalizer: NormalizerId,
    /// Its version.
    pub normalizer_version: u32,
    /// The raw table it read.
    pub raw_table: RawTable,
    /// The first block of the records counted.
    pub block_first: u64,
    /// The last block of the records counted, included.
    pub block_last: u64,
    /// The newest time of the records counted: a log's `Timestamp`, a span's start or a metric
    /// point's time, so a replay leaves each count in the hour of its records.
    pub ts: DateTime<Utc>,
    /// The oldest time in the batch, unknown on counts written before it was recorded.
    pub first_ts: Option<DateTime<Utc>>,
    /// The records' stream.
    pub stream: StreamName,
    /// The harness version the records state; `None` when they state none.
    pub harness_version: Option<HarnessVersion>,
    /// The records' kind; `None` for records whose kind can't be read (malformed or
    /// oversized).
    pub record_kind: Option<RecordKind>,
    /// Records the accounting normalizer wrote rows for, each the first writer of one of its
    /// rows, in this pass or an earlier one.
    pub mapped_count: u64,
    /// Records the accounting normalizer mapped whose rows were all stored already from other
    /// records: an agent's re-send, or a harness record that repeats a stored fact, as a resumed
    /// session's start does. A record the normalizer marked a known copy counts under its rule in
    /// `skipped_count_by_rule` instead.
    pub duplicate_count: u64,
    /// Records a named rule says write nothing, per rule name, and known copies whose rows were
    /// all stored already, under the rule they're copies under.
    pub skipped_count_by_rule: BTreeMap<String, u64>,
    /// Well-formed records no rule covers, an undeclared kind's included.
    pub unmapped_count: u64,
    /// Records that break their harness's schema.
    pub malformed_count: u64,
    /// `scry.oversized` placeholders, which the agent sent in place of a record too large.
    pub oversized_count: u64,
    /// Records that show their kind's setup flag, per flag name, whatever their outcome.
    pub flagged_count_by_flag: BTreeMap<String, u64>,
    /// Records whose harness version is newer than every tested version of its range, or whose
    /// range has none, whatever their outcome: all of the row's records or none, since they share
    /// one version, and none when they state no version.
    pub untested_version_count: u64,
    /// The extra fields past their bound on distinct paths, which the pass didn't keep, counted
    /// per record and path, a re-sent record's included.
    pub extra_path_overflow_count: u64,
}

impl PipelineRangeRow {
    /// The table range counts live in.
    pub const TABLE: &'static str = "core_pipeline_range";

    /// The table's columns with their data classes, in serde field order.
    pub const COLUMNS: &'static [Column] = &[
        Column::meta("tenant_id"),
        Column::meta("event_id"),
        Column::meta("session_id"),
        Column::meta("normalizer"),
        Column::meta("normalizer_version"),
        Column::meta("raw_table"),
        Column::meta("block_first"),
        Column::meta("block_last"),
        Column::meta("ts"),
        Column::meta("first_ts"),
        Column::meta("stream"),
        Column::meta("harness_version"),
        Column::meta("record_kind"),
        Column::meta("mapped_count"),
        Column::meta("duplicate_count"),
        Column::meta("skipped_count_by_rule"),
        Column::meta("unmapped_count"),
        Column::meta("malformed_count"),
        Column::meta("oversized_count"),
        Column::meta("flagged_count_by_flag"),
        Column::meta("untested_version_count"),
        Column::meta("extra_path_overflow_count"),
    ];
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;
    use crate::entity::fixtures::{assert_round_trip_in, id, time};

    /// The key of `kind` records in `counted_in` in the hour of `time(0)`.
    fn count_key(counted_in: CountedIn, kind: Option<&str>) -> RangeCountKey {
        RangeCountKey::new(
            TenantId::from_uuid(Uuid::from_u128(7)),
            "synthetic.transcript".parse().expect("valid stream"),
            Some("1.0.0".parse().expect("valid version")),
            kind.map(|kind| kind.parse().expect("valid kind")),
            counted_in,
            time(0),
        )
    }

    #[test]
    fn only_a_count_grouped_by_session_names_a_session() {
        let session = id("s-1");
        assert_eq!(CountedIn::Session(session).session_id(), Some(session));
        assert_eq!(CountedIn::Block(3).session_id(), None);
    }

    #[test]
    fn pipeline_range_round_trip() {
        let row = PipelineRangeRow {
            tenant_id: TenantId::from_uuid(Uuid::from_u128(7)),
            event_id: EventId::for_range_count(
                "token",
                &count_key(CountedIn::Session(id("s-1")), None),
            ),
            session_id: Some(id("s-1")),
            normalizer: "synthetic.transcript".parse().expect("valid id"),
            normalizer_version: 1,
            raw_table: RawTable::Logs,
            block_first: 10,
            block_last: 20,
            ts: time(9),
            first_ts: Some(time(5)),
            stream: "synthetic.transcript".parse().expect("valid stream"),
            harness_version: Some("1.0.0".parse().expect("valid version")),
            record_kind: Some("assistant".parse().expect("valid kind")),
            mapped_count: 80,
            duplicate_count: 3,
            skipped_count_by_rule: BTreeMap::from([("bookkeeping".to_owned(), 10)]),
            unmapped_count: 4,
            malformed_count: 2,
            oversized_count: 1,
            flagged_count_by_flag: BTreeMap::from([("redacted_prompts".to_owned(), 3)]),
            untested_version_count: 100,
            extra_path_overflow_count: 5,
        };
        assert_round_trip_in(
            PipelineRangeRow::TABLE,
            PipelineRangeRow::COLUMNS.iter().copied(),
            &row,
        );
    }

    #[test]
    fn a_range_count_keeps_its_id_across_reruns_and_apart_from_every_other_key() {
        let token = "synthetic.transcript@1:raw_otel_logs@01234567-89ab-cdef-0123-456789abcdef:\
                     1-9:core_pipeline_range";
        let session = CountedIn::Session(id("s-1"));
        let key = count_key(session, Some("assistant"));
        let counted = EventId::for_range_count(token, &key);
        let in_hour = |at| {
            RangeCountKey::new(
                key.tenant_id,
                key.stream.clone(),
                key.harness_version.clone(),
                key.record_kind.clone(),
                session,
                at,
            )
        };
        assert_eq!(in_hour(time(59) + TimeDelta::minutes(55)), key);
        let others = [
            RangeCountKey {
                harness_version: None,
                ..key.clone()
            },
            RangeCountKey {
                record_kind: None,
                ..key.clone()
            },
            count_key(CountedIn::Session(id("s-2")), Some("assistant")),
            count_key(CountedIn::Block(3), Some("assistant")),
            count_key(CountedIn::Block(4), Some("assistant")),
            in_hour(time(0) + TimeDelta::hours(1)),
        ];
        for other in &others {
            assert_ne!(counted, EventId::for_range_count(token, other), "{other:?}");
        }
        assert_ne!(counted, EventId::for_range_count("other", &key));
        // The id's bytes are fixed: a rerun after an upgrade must find the stored row.
        assert_eq!(counted.to_string(), "5d721f827b0c42d0768715be99fedb65");
    }
}
