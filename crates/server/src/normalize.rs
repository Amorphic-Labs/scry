//! Mapping raw records with normalizers: the one path a scan's pass and a replay both map
//! through, routing each record to every normalizer that reads its stream and counting each
//! normalizer's outcome per record.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use scry_pipeline::{
    Counted, ExtraField, Harness, Normalized, Normalizer, RawRecord, RecordOutcome, RowContext,
    RuleName, SetupFlag, SkipRule, VersionRanges, WriterOutcome, record_session,
};
use scry_schema::{
    CoreRow, CoreTable, CountedIn, EventId, HarnessVersion, NormalizerId, PipelineRangeRow,
    RangeCountKey, RawRef, RawTable, RecordKind, SessionBlockRow, SessionId, StreamName, TableRows,
    TenantId,
};
use scry_store::Written;
use scry_store::server::purge::PurgeReach;

use crate::session_index::SessionBlocks;

/// The streams `normalizers` read, per raw table: a harness's or a connector's, which its scans
/// and replays read.
pub(crate) fn streams_by_table(
    normalizers: &[impl AsRef<dyn Normalizer>],
) -> BTreeMap<RawTable, Box<[StreamName]>> {
    let mut tables: BTreeMap<RawTable, Vec<StreamName>> = BTreeMap::new();
    for input in normalizers
        .iter()
        .flat_map(|normalizer| normalizer.as_ref().inputs())
    {
        let streams = tables.entry(input.inventory.table()).or_default();
        if !streams.contains(input.inventory.stream()) {
            streams.push(input.inventory.stream().clone());
        }
    }
    tables
        .into_iter()
        .map(|(table, streams)| (table, streams.into_boxed_slice()))
        .collect()
}

/// The records that `written`, an insert of `table`'s rows by a pass or a replay, counts as
/// first writers. Extra fields and copies supply no first writers.
pub(crate) fn writers_of(table: CoreTable, written: Written) -> BTreeSet<RawRef> {
    if !makes_writers(table) {
        return BTreeSet::new();
    }
    written.first_writers
}

/// Whether writing a row of `table` makes its record a writer.
pub(crate) fn makes_writers(table: CoreTable) -> bool {
    // Preserving extra fields or another copy of an existing fact must
    // leave the record's duplicate or skipped outcome intact.
    !matches!(table, CoreTable::ContentExtraFields | CoreTable::CallCopy)
}

/// The table, tenant and event of each row a session purge removed that [`note_purged_writers`]
/// has seen.
pub(crate) type PurgedEvents = BTreeSet<(CoreTable, TenantId, EventId)>;

/// Names the writers of `purged`, rows a session purge removed, in record order: the first record
/// of each event not in `events` yet, whose row a pass that wrote it would have counted as its
/// writer, and each later one found it stored. Adds each event to `events` and each writer to
/// `writers`.
pub(crate) fn note_purged_writers(
    purged: &[CoreRow],
    events: &mut PurgedEvents,
    writers: &mut BTreeSet<RawRef>,
) {
    for row in purged.iter().filter(|row| makes_writers(row.table())) {
        let header = row.header();
        if events.insert((row.table(), header.tenant_id, header.event_id)) {
            writers.insert(header.raw_ref);
        }
    }
}

/// A range's rows, grouped per core table for the existence check, without the rows a session
/// purge removed, and each normalizer's counts.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct MappedRange {
    pub(crate) tables: Vec<TableRows>,
    /// The session index of every harness record, including those that mapped to no rows.
    /// A connector indexes only the records a deletion still has to remove.
    pub(crate) session_blocks: Option<Vec<SessionBlockRow>>,
    pub(crate) counts: NormalizerCounts,
    /// The records that count as the writers of the rows left out: of each event, the first
    /// record whose row a session purge removed.
    pub(crate) purged_writers: BTreeSet<RawRef>,
}

/// The records each normalizer counted in one range or batch, by its id.
pub(crate) type NormalizerCounts = BTreeMap<NormalizerId, RangeCounts>;

/// The most distinct extra paths kept per (tenant, session, raw block, stream, harness version,
/// kind); the rest are counted.
const EXTRA_PATHS_MAX: usize = 256;

/// The records a normalizer counted in one range or replay, per [`RangeCountKey`], with the extra
/// paths it kept.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RangeCounts {
    by_key: BTreeMap<RangeCountKey, KindCounts>,
    /// The distinct extra paths kept of each key's records, at most [`EXTRA_PATHS_MAX`] each,
    /// whatever their hours. A pass's range holds whole blocks and a replay reads a session's
    /// records block by block, so both keep the same paths.
    extra_paths: BTreeMap<ExtraPathKey, BTreeSet<String>>,
}

/// Whose extra paths one bound of [`EXTRA_PATHS_MAX`] keeps.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ExtraPathKey {
    tenant_id: TenantId,
    stream: StreamName,
    harness_version: Option<HarnessVersion>,
    record_kind: RecordKind,
    session_id: Option<SessionId>,
    block: u64,
}

/// The records of one [`RangeCountKey`], per outcome.
#[derive(Debug, Default, PartialEq, Eq)]
struct KindCounts {
    /// The first block of the records.
    block_first: u64,
    /// The last block of the records, included.
    block_last: u64,
    /// The oldest of the records' times.
    oldest: DateTime<Utc>,
    /// The newest of the records' times.
    newest: DateTime<Utc>,
    /// Where each record that wrote rows is, with the rule it's a known copy under:
    /// [`RangeCounts::rows`] settles each one's [`WriterOutcome`].
    writers: Vec<(RawRef, Option<SkipRule>)>,
    skipped_by_rule: BTreeMap<RuleName, u64>,
    unmapped: u64,
    malformed: u64,
    oversized: u64,
    flagged_by_flag: BTreeMap<SetupFlag, u64>,
    /// Every record counted, whatever its outcome.
    records: u64,
    /// The extra fields past the bound, counted per record and path, a re-sent record's included.
    extra_path_overflow: u64,
}

impl RangeCounts {
    /// The counts of `record`, a `record_kind` record in `session_id`, holding its block and
    /// time: those of its tenant, stream, harness version, kind and session, or its block when it
    /// names no session, and the hour of its time.
    fn kind_counts(
        &mut self,
        record: &RawRecord,
        session_id: Option<SessionId>,
        record_kind: Option<RecordKind>,
    ) -> &mut KindCounts {
        let time = record.time();
        let key = RangeCountKey::new(
            record.tenant_id,
            record.stream.clone(),
            record.harness_version.clone(),
            record_kind,
            session_id.map_or(CountedIn::Block(record.block), CountedIn::Session),
            time,
        );
        let counts = self.by_key.entry(key).or_insert_with(|| KindCounts {
            block_first: record.block,
            block_last: record.block,
            oldest: time,
            newest: time,
            ..KindCounts::default()
        });
        counts.block_first = counts.block_first.min(record.block);
        counts.block_last = counts.block_last.max(record.block);
        counts.oldest = counts.oldest.min(time);
        counts.newest = counts.newest.max(time);
        counts
    }

    /// Adds one counted record, in `session_id`.
    fn add(&mut self, record: &RawRecord, session_id: Option<SessionId>, counted: &Counted) {
        let Counted {
            kind,
            outcome,
            flagged_by,
            extra_fields: _,
        } = counted;
        let counts = self.kind_counts(record, session_id, kind.clone());
        counts.records += 1;
        match *outcome {
            RecordOutcome::Mapped => counts.writers.push((record.raw_ref(), None)),
            RecordOutcome::KnownCopy(rule) => counts.writers.push((record.raw_ref(), Some(rule))),
            RecordOutcome::Skipped(rule) => {
                *counts.skipped_by_rule.entry(rule.name).or_default() += 1;
            }
            RecordOutcome::Unmapped => counts.unmapped += 1,
            RecordOutcome::Malformed => counts.malformed += 1,
            RecordOutcome::Oversized => counts.oversized += 1,
        }
        if let Some(flag) = *flagged_by {
            *counts.flagged_by_flag.entry(flag).or_default() += 1;
        }
    }

    /// The `extra_fields` of `record`, a `record_kind` record in `session_id`, that the bound
    /// keeps: each whose path is among the first [`EXTRA_PATHS_MAX`] distinct ones of the
    /// records of its kind, session and raw block, in record order. The rest are counted.
    fn keep_extra_fields(
        &mut self,
        record: &RawRecord,
        record_kind: &RecordKind,
        session_id: Option<SessionId>,
        extra_fields: Vec<ExtraField>,
    ) -> Vec<ExtraField> {
        let key = ExtraPathKey {
            tenant_id: record.tenant_id,
            stream: record.stream.clone(),
            harness_version: record.harness_version.clone(),
            record_kind: record_kind.clone(),
            session_id,
            block: record.block,
        };
        let kept_paths = self.extra_paths.entry(key).or_default();
        let mut kept = Vec::with_capacity(extra_fields.len());
        let mut overflow = 0;
        for field in extra_fields {
            // The bound remembers each path it keeps, apart from the row that takes it.
            let is_kept = kept_paths.contains(&field.path)
                || (kept_paths.len() < EXTRA_PATHS_MAX && kept_paths.insert(field.path.clone()));
            if is_kept {
                kept.push(field);
            } else {
                overflow += 1;
            }
        }
        self.kind_counts(record, session_id, Some(record_kind.clone()))
            .extra_path_overflow += overflow;
        kept
    }

    /// One `core_pipeline_range` row per counted [`RangeCountKey`], from `normalizer`'s pass or
    /// replay over `table`, each with the id `range_count_id` gives its key
    /// (`PlannedCursor::range_count_id` for a pass), its records' first and last blocks and the
    /// oldest and newest of their times. A record that wrote rows
    /// counts as its [`WriterOutcome`], a first writer when it is among `first_writers`, the
    /// records that first wrote each of the pass's rows. A row's records count as untested when
    /// their version is untested in `versions`, the normalizer's harness's; a connector's never
    /// do.
    pub(crate) fn rows(
        self,
        normalizer: &dyn Normalizer,
        versions: Option<&VersionRanges>,
        table: RawTable,
        first_writers: &BTreeSet<RawRef>,
        range_count_id: impl Fn(&RangeCountKey) -> EventId,
    ) -> Vec<PipelineRangeRow> {
        self.by_key
            .into_iter()
            .map(
                |(
                    key,
                    KindCounts {
                        block_first,
                        block_last,
                        oldest,
                        newest,
                        writers,
                        mut skipped_by_rule,
                        unmapped,
                        malformed,
                        oversized,
                        flagged_by_flag,
                        records,
                        extra_path_overflow,
                    },
                )| {
                    let (mut mapped_count, mut duplicate_count) = (0, 0);
                    for (record, copy_rule) in writers {
                        match WriterOutcome::new(copy_rule, first_writers.contains(&record)) {
                            WriterOutcome::Mapped => mapped_count += 1,
                            WriterOutcome::Duplicate => duplicate_count += 1,
                            WriterOutcome::Skipped(rule) => {
                                *skipped_by_rule.entry(rule.name).or_default() += 1;
                            }
                        }
                    }
                    let is_untested = key
                        .harness_version
                        .as_ref()
                        .zip(versions)
                        .is_some_and(|(version, versions)| versions.is_untested(version));
                    let untested_version_count = if is_untested { records } else { 0 };
                    let event_id = range_count_id(&key);
                    let RangeCountKey {
                        tenant_id,
                        stream,
                        harness_version,
                        record_kind,
                        counted_in,
                        ..
                    } = key;
                    PipelineRangeRow {
                        tenant_id,
                        event_id,
                        session_id: counted_in.session_id(),
                        normalizer: normalizer.id().clone(),
                        normalizer_version: normalizer.version(),
                        raw_table: table,
                        block_first,
                        block_last,
                        ts: newest,
                        first_ts: Some(oldest),
                        stream,
                        harness_version,
                        record_kind,
                        mapped_count,
                        duplicate_count,
                        skipped_count_by_rule: skipped_by_rule
                            .into_iter()
                            .map(|(rule, count)| (rule.as_str().to_owned(), count))
                            .collect(),
                        unmapped_count: unmapped,
                        malformed_count: malformed,
                        oversized_count: oversized,
                        flagged_count_by_flag: flagged_by_flag
                            .into_iter()
                            .map(|(flag, count)| (flag.as_str().to_owned(), count))
                            .collect(),
                        untested_version_count,
                        extra_path_overflow_count: extra_path_overflow,
                    }
                },
            )
            .collect()
    }
}

/// One `core_pipeline_range` row per key each of `normalizers` counted in `counts`, a pass's or a
/// replay's over `table`, as [`RangeCounts::rows`] builds them, each with the id that the function
/// `count_id` returns for its normalizer gives its key: `count_id` runs once per normalizer, and
/// its function once per key.
pub(crate) fn range_count_rows<CountId: Fn(&RangeCountKey) -> EventId>(
    mut counts: NormalizerCounts,
    normalizers: &[Arc<dyn Normalizer>],
    versions: Option<&VersionRanges>,
    table: RawTable,
    first_writers: &BTreeSet<RawRef>,
    count_id: impl Fn(&dyn Normalizer) -> CountId,
) -> Vec<PipelineRangeRow> {
    let mut rows = Vec::new();
    for normalizer in normalizers {
        let Some(counted) = counts.remove(normalizer.id()) else {
            continue;
        };
        let normalizer = &**normalizer;
        rows.extend(counted.rows(
            normalizer,
            versions,
            table,
            first_writers,
            count_id(normalizer),
        ));
    }
    rows
}

/// A connector can write after the purge took its last look. Index the block before the cursor
/// advances so the sweep finds it even after a crash. A record a kept session shares stays.
fn returned_blocks(
    records: &[RawRecord],
    purged: &[CoreRow],
    kept: &[CoreRow],
    reach: &PurgeReach,
) -> Option<Vec<SessionBlockRow>> {
    if purged.is_empty() {
        return None;
    }
    let shared: BTreeSet<_> = kept
        .iter()
        .filter(|row| row.session_id().is_some())
        .map(|row| row.header().raw_ref)
        .collect();
    let mut blocks = BTreeMap::new();
    for row in purged {
        let header = row.header();
        let tenant_id = header.tenant_id;
        let Some(session) = row.session_id() else {
            continue;
        };
        let Some(harness) = reach.withheld(tenant_id, session) else {
            continue;
        };
        let place = header.raw_ref;
        if shared.contains(&place) {
            continue;
        }
        let i = records
            .binary_search_by_key(&(place.block, place.offset), |r| (r.block, r.offset))
            .expect("a mapped row names its record");
        let record = &records[i];
        blocks.insert(
            (tenant_id, session, &record.stream, place.block),
            SessionBlockRow {
                tenant_id,
                harness: harness.clone(),
                session_id: Some(session),
                raw_table: place.table,
                stream: record.stream.clone(),
                block: place.block,
                record_count: 0,
                index_version: crate::session_index::SESSION_INDEX_VERSION,
                ts: record.time(),
            },
        );
    }
    (!blocks.is_empty()).then(|| blocks.into_values().collect())
}

impl MappedRange {
    /// Maps `records`, read in (`_block_number`, `_block_offset`) order, with `normalizers`, as
    /// [`map_records`] does, indexing each harness record by session and leaving out rows removed by
    /// `purge_reach` and keeping the first row per (table, tenant, `event_id`) of the rest: the
    /// output depends on the records and the reach alone.
    pub(crate) fn from_records(
        normalizers: &[Arc<dyn Normalizer>],
        harness: Option<&dyn Harness>,
        records: &[RawRecord],
        purge_reach: &PurgeReach,
    ) -> Self {
        let mut counts = NormalizerCounts::new();
        let mut index = SessionBlocks::default();
        let rows = map_records(
            normalizers,
            records,
            &mut counts,
            harness,
            Some(&mut index),
            None,
        );
        // A connector replay stages no row of a purged session from a record up to the purge's
        // reach, so the rows go before each event's first row is kept, as the replay does.
        let (purged, kept): (Vec<CoreRow>, Vec<CoreRow>) =
            rows.into_iter().partition(|row| purge_reach.is_purged(row));
        let session_blocks = match harness {
            Some(harness) => Some(records.first().map_or_else(Vec::new, |first| {
                index.into_rows(harness, first.signal.table())
            })),
            None => returned_blocks(records, &purged, &kept, purge_reach),
        };

        // The first record of each event left out is the one a pass that wrote the row would have
        // counted as its writer, as a connector replay counts it.
        let mut purged_writers = BTreeSet::new();
        note_purged_writers(&purged, &mut BTreeSet::new(), &mut purged_writers);
        Self {
            tables: TableRows::group(kept),
            session_blocks,
            counts,
            purged_writers,
        }
    }
}

/// Runs `work`, mapping or indexing a read's records, on a blocking thread and returns its result,
/// re-raising its panic in the caller. The caller holds one of the scan passes' permits for the
/// call, which bounds how many run at once.
pub(crate) async fn run_off_workers<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> T {
    // An async worker busy mapping stops polling the I/O and timer drivers it last ran, so every
    // other pass's store calls would wait for it.
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
}

/// Maps each of `records` with every one of `normalizers` that reads its stream of its table, in
/// record order. A scan indexes each record, including those no normalizer reads.
/// A replay counts records only for the sessions it is replacing. All rows
/// of a record share its session lookup and secret tags. A record is read as
/// [`RawRecord::readable`] gives it.
pub(crate) fn map_records(
    normalizers: &[Arc<dyn Normalizer>],
    records: &[RawRecord],
    counts: &mut NormalizerCounts,
    harness: Option<&dyn Harness>,
    mut index: Option<&mut SessionBlocks>,
    sessions: Option<&[SessionId]>,
) -> Vec<CoreRow> {
    let mut rows = Vec::new();
    for record in records {
        let record = &*record.readable();
        let first = rows.len();
        let session = harness.and_then(|h| record_session(h, record));
        // A record can be in scope solely because a fork holds a copy.
        // The conversation and its outcome still belong to the requester.
        let copies_only = sessions.is_some_and(|ids| !session.is_some_and(|s| ids.contains(&s)));
        for normalizer in normalizers
            .iter()
            .map(Arc::as_ref)
            .filter(|n| !copies_only || n.reads_whole_stream())
            .filter(|normalizer| is_read_by(record, *normalizer))
        {
            let counts = counts.entry(normalizer.id().clone()).or_default();
            map_record(normalizer, record, session, counts, &mut rows);
        }
        if let (Some(index), Some(harness)) = (&mut index, harness) {
            let holder = rows[first..].iter().find_map(|row| match row {
                CoreRow::CallCopy(copy) => Some(copy.session_id),
                _ => None,
            });
            index.add(harness, record, session, holder);
        }
        record.mask_secrets_in(&mut rows[first..]);
    }
    rows
}

/// Whether `normalizer` reads `record`: it declares the record's stream of the record's table.
fn is_read_by(record: &RawRecord, normalizer: &dyn Normalizer) -> bool {
    let table = record.signal.table();
    normalizer
        .inputs()
        .iter()
        .any(|input| input.inventory.table() == table && *input.inventory.stream() == record.stream)
}

/// Appends the mapped rows before masking, then the extra fields the counts keep. Only
/// a normalizer that accounts for this record needs its session.
fn map_record(
    normalizer: &dyn Normalizer,
    record: &RawRecord,
    session_id: Option<SessionId>,
    counts: &mut RangeCounts,
    rows: &mut Vec<CoreRow>,
) {
    let mapped = Normalized::new(normalizer, record);
    if let Some(mapped) = mapped.rows {
        rows.extend(mapped.into_rows());
    }
    let Some(counted) = mapped.counted else {
        return;
    };
    counts.add(record, session_id, &counted);

    let context = RowContext::new(record, normalizer.version());
    if let Some(reason) = counted.outcome.uncounted_reason(record) {
        rows.push(context.uncounted(session_id, counted.kind.clone(), None, reason));
    }

    // Only a record of a known kind has extra fields.
    let Counted {
        kind: Some(kind),
        extra_fields,
        ..
    } = counted
    else {
        return;
    };
    if extra_fields.is_empty() {
        return;
    }
    let kept = counts.keep_extra_fields(record, &kind, session_id, extra_fields);
    rows.extend(ExtraField::rows(kept, context, &kind, session_id));
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use chrono::{TimeDelta, TimeZone};
    use scry_pipeline::envelope::OVERSIZED;
    use scry_pipeline::{Connector, RawSignal, RawSpan, RawSpanEvent};
    use scry_sanitizer::TaggedField;
    use scry_schema::{
        ANTIGRAVITY_TITLE_EVENT_KIND, ContentMessageRow, GIT_BRANCH_EVENT_KIND, SessionEventRow,
        UncountedReason,
    };

    use super::*;
    use crate::fixtures::{EventsConnector, EventsHarness, SessionEnds, transcript_record};

    #[test]
    fn retained_copies_keep_counts_without_paths_text_or_tagged_values() {
        let harness = scry_harness_claude_code::ClaudeCode::default();
        let normalizers: Vec<Arc<dyn Normalizer>> = harness
            .storage_normalizers()
            .into_iter()
            .map(Arc::from)
            .collect();
        let value = "tagged-value";
        let body = serde_json::json!({
            "type": "assistant", "timestamp": "2026-01-02T03:04:05Z", "sessionId": "s",
            "requestId": "request", "message": {
                "model": "/data/local/model", "stop_reason": "end_turn",
                "usage": {"output_tokens": 5, "service_tier": value, "inference_geo": "team meeting"}
            }
        })
        .to_string();
        let start = body.find(value).expect("the tier");
        let (key, tag) =
            crate::fixtures::secret_tag("test-rule", start..start + value.len(), TaggedField::Body);
        let mut record = transcript_record(0, 1, at(), &body, &[(&key, &tag)]);
        record.stream = "claude-code.transcript".parse().expect("valid stream");
        let rows = map_records(
            &normalizers,
            &[record],
            &mut NormalizerCounts::new(),
            Some(&harness),
            None,
            None,
        );
        let copy = rows
            .iter()
            .find_map(|row| match row {
                CoreRow::CallCopy(copy) => Some(copy),
                _ => None,
            })
            .expect("a copy");
        assert_eq!(copy.output, Some(5));
        assert_eq!(
            (&copy.model, &copy.service_tier, &copy.region),
            (&None, &None, &None)
        );
    }

    #[test]
    fn replay_can_replace_a_forks_only_copy_without_recounting_the_requester() {
        let harness = scry_harness_claude_code::ClaudeCode::default();
        let normalizers: Vec<Arc<dyn Normalizer>> = harness
            .storage_normalizers()
            .into_iter()
            .map(Arc::from)
            .collect();
        let body = serde_json::json!({
            "type": "assistant", "timestamp": "2026-01-02T03:04:05Z", "sessionId": "fork",
            "uuid": "answer", "requestId": "request", "requestSessionId": "original",
            "message": {
                "id": "message", "model": "claude-opus-5-5", "role": "assistant",
                "stop_reason": "end_turn", "content": [], "usage": {"output_tokens": 5}
            }
        })
        .to_string();
        let mut record = transcript_record(0, 1, at(), &body, &[]);
        record.stream = "claude-code.transcript".parse().expect("valid stream");
        let requester = record_session(&harness, &record).expect("a requester");
        let holder = harness.call_holder(&record).expect("a copy holder");
        assert_ne!(holder, requester);
        let records = &[record];
        let scan = MappedRange::from_records(
            &normalizers,
            Some(&harness),
            records,
            &PurgeReach::default(),
        );
        let index = crate::session_index::session_blocks(&harness, RawTable::Logs, records);
        assert_eq!(index.len(), 2);
        assert!(index.iter().all(|r| r.record_count == 1));
        assert_eq!(scan.session_blocks, Some(index));
        assert!(!makes_writers(CoreTable::CallCopy));
        // Another server can already be counting a tenant this one has yet to discover.
        let counters = crate::counter::Counters::new(Vec::new());
        assert_eq!(counters.input(&scan.tables).copies.len(), 2);
        let mut counts = NormalizerCounts::new();
        let copies = map_records(
            &normalizers,
            records,
            &mut counts,
            Some(&harness),
            None,
            Some(&[holder]),
        );
        assert_eq!(copies.len(), 2, "a parent and a model");
        assert!(
            copies
                .iter()
                .all(|r| r.table() == CoreTable::CallCopy && r.session_id() == Some(holder))
        );
        assert!(counts.values().all(|c| c.by_key.is_empty()));
        assert_eq!(
            scan.tables
                .iter()
                .find(|t| t.table() == CoreTable::CallCopy)
                .expect("scan kept the copies")
                .rows(),
            copies
        );
    }

    /// A range's rows and counts, mapped by one normalizer.
    struct Mapped {
        tables: Vec<TableRows>,
        counts: RangeCounts,
    }

    /// `records` mapped by `normalizer` alone, as a scan with no other normalizer maps them.
    fn mapped_by(
        normalizer: &Arc<dyn Normalizer>,
        harness: Option<&dyn Harness>,
        records: &[RawRecord],
    ) -> Mapped {
        let MappedRange {
            tables, mut counts, ..
        } = MappedRange::from_records(
            std::slice::from_ref(normalizer),
            harness,
            records,
            &PurgeReach::default(),
        );
        Mapped {
            tables,
            counts: counts.remove(normalizer.id()).unwrap_or_default(),
        }
    }

    /// A count's id in a plan whose counts token is `token`.
    fn count_id(key: &RangeCountKey) -> EventId {
        EventId::for_range_count("token", key)
    }

    /// The time of the fixture's records.
    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
            .single()
            .expect("a valid time")
    }

    /// The key of `tenant`'s `kind` records in block 1 that name no session.
    fn block_key(tenant: u128, kind: Option<RecordKind>) -> RangeCountKey {
        RangeCountKey::new(
            TenantId::from_uuid(uuid_of(tenant)),
            "synthetic.transcript".parse().expect("valid stream"),
            None,
            kind,
            CountedIn::Block(1),
            at(),
        )
    }

    /// The counts of records in block 1 at [`at`], with `counts`'s outcomes.
    fn in_block_1(counts: KindCounts) -> KindCounts {
        KindCounts {
            block_first: 1,
            block_last: 1,
            oldest: at(),
            newest: at(),
            ..counts
        }
    }

    fn session_ends() -> Arc<dyn Normalizer> {
        Arc::new(SessionEnds::new(
            "synthetic.ends".parse().expect("valid id"),
            "synthetic.transcript".parse().expect("valid stream"),
        ))
    }

    fn uuid_of(n: u128) -> uuid::Uuid {
        uuid::Uuid::from_u128(n)
    }

    fn raw_ref(block: u64, offset: u64) -> RawRef {
        RawRef {
            table: RawTable::Logs,
            block,
            offset,
        }
    }

    /// The first writers of `range`'s rows when none was stored before: the records the rows
    /// kept are from.
    fn first_writers(range: &Mapped) -> BTreeSet<RawRef> {
        range
            .tables
            .iter()
            .flat_map(TableRows::rows)
            .map(|row| row.header().raw_ref)
            .collect()
    }

    fn offsets(range: &Mapped) -> Vec<(u128, u64)> {
        range
            .tables
            .iter()
            .flat_map(TableRows::rows)
            .map(|row| {
                let header = row.header();
                (header.tenant_id.as_uuid().as_u128(), header.raw_ref.offset)
            })
            .collect()
    }

    #[test]
    fn two_copies_of_one_record_in_a_range_map_once() {
        let records = [
            transcript_record(0, 1, at(), "7", &[]),
            transcript_record(1, 1, at(), "7", &[]),
            // Same id, other tenant: a row of its own.
            transcript_record(2, 2, at(), "7", &[]),
        ];
        let range = mapped_by(&session_ends(), None, &records);
        assert_eq!(offsets(&range), [(1, 0), (2, 2)]);
        assert_eq!(range.tables[0].table(), CoreTable::SessionEnd);
    }

    #[test]
    fn counts_each_record_once_per_tenant_kind_and_outcome() {
        let records = [
            transcript_record(0, 1, at(), "skip", &[]),
            transcript_record(1, 1, at(), "garbage", &[]),
            transcript_record(2, 1, at(), "garbage", &[(OVERSIZED, "9000000")]),
            transcript_record(3, 1, at(), "1", &[(OVERSIZED, "9000000")]),
            transcript_record(4, 2, at(), "2", &[]),
            transcript_record(5, 1, at(), "?", &[]),
        ];
        let range = mapped_by(&session_ends(), None, &records);
        let line: Option<RecordKind> = "line".parse().ok();
        assert_eq!(
            range.counts.by_key,
            BTreeMap::from([
                (
                    block_key(1, None),
                    in_block_1(KindCounts {
                        malformed: 1,
                        oversized: 2,
                        records: 3,
                        ..KindCounts::default()
                    })
                ),
                (
                    block_key(1, line.clone()),
                    in_block_1(KindCounts {
                        skipped_by_rule: BTreeMap::from([(RuleName::new("skip"), 1)]),
                        unmapped: 1,
                        flagged_by_flag: BTreeMap::from([(SetupFlag::RedactedPrompts, 1)]),
                        records: 2,
                        ..KindCounts::default()
                    })
                ),
                (
                    block_key(2, line),
                    in_block_1(KindCounts {
                        writers: vec![(raw_ref(1, 4), None)],
                        records: 1,
                        ..KindCounts::default()
                    })
                ),
            ])
        );
        // An oversized placeholder's body is empty, so it writes nothing whatever it held but that it
        // isn't counted, as each record that can't be read does. None is a file's line, so the
        // unmapped one isn't named.
        let (uncounted, rest): (Vec<_>, Vec<_>) = range
            .tables
            .iter()
            .flat_map(TableRows::rows)
            .partition(|row| row.table() == CoreTable::UncountedRecord);
        assert_eq!(
            rest.iter()
                .map(|row| row.header().raw_ref.offset)
                .collect::<Vec<_>>(),
            [4]
        );
        let reasons: Vec<_> = uncounted
            .into_iter()
            .map(|row| match row {
                CoreRow::UncountedRecord(row) => (row.header.raw_ref.offset, row.reason),
                other => panic!("an uncounted record: {other:?}"),
            })
            .collect();
        assert_eq!(
            reasons,
            [
                (2, UncountedReason::TooLarge),
                (3, UncountedReason::TooLarge),
                (5, UncountedReason::Damaged),
            ]
        );
    }

    // The `skip` record is skipped by its rule and also shows the fixture's setup flag.
    #[test]
    fn a_range_writes_one_count_row_per_kind_with_its_flagged_records() {
        let records = [
            transcript_record(0, 1, at(), "skip", &[]),
            transcript_record(1, 1, at(), "1", &[]),
        ];
        let ends = session_ends();
        let range = mapped_by(&ends, None, &records);
        let first_writers = first_writers(&range);
        let rows = range
            .counts
            .rows(&*ends, None, RawTable::Logs, &first_writers, count_id);
        let kind: RecordKind = "line".parse().expect("valid kind");
        assert_eq!(
            rows,
            [PipelineRangeRow {
                tenant_id: TenantId::from_uuid(uuid_of(1)),
                event_id: count_id(&block_key(1, Some(kind.clone()))),
                session_id: None,
                normalizer: "synthetic.ends".parse().expect("valid id"),
                normalizer_version: 1,
                raw_table: RawTable::Logs,
                block_first: 1,
                block_last: 1,
                ts: at(),
                first_ts: Some(at()),
                stream: "synthetic.transcript".parse().expect("valid stream"),
                harness_version: None,
                record_kind: Some(kind),
                mapped_count: 1,
                duplicate_count: 0,
                skipped_count_by_rule: BTreeMap::from([("skip".to_owned(), 1)]),
                unmapped_count: 0,
                malformed_count: 0,
                oversized_count: 0,
                flagged_count_by_flag: BTreeMap::from([("redacted_prompts".to_owned(), 1)]),
                untested_version_count: 0,
                extra_path_overflow_count: 0,
            }]
        );
    }

    // The store's first writers: record 0 wrote its row now, record 3 wrote its own in a pass
    // whose counts never landed, and record 2's row was stored from an earlier range's record.
    #[test]
    fn a_mapped_record_that_first_wrote_none_of_its_rows_counts_as_a_duplicate() {
        let records = [
            transcript_record(0, 1, at(), "1", &[]),
            // A copy in the same range.
            transcript_record(1, 1, at(), "1", &[]),
            transcript_record(2, 1, at(), "2", &[]),
            transcript_record(3, 1, at(), "3", &[]),
        ];
        let ends = session_ends();
        let range = mapped_by(&ends, None, &records);
        let first_writers = BTreeSet::from([raw_ref(1, 0), raw_ref(0, 9), raw_ref(1, 3)]);
        let [row] = <[PipelineRangeRow; 1]>::try_from(range.counts.rows(
            &*ends,
            None,
            RawTable::Logs,
            &first_writers,
            count_id,
        ))
        .expect("one kind");
        assert_eq!((row.mapped_count, row.duplicate_count), (2, 2));
    }

    // Session 1's end was stored from an earlier range, so neither copy of it is new; record 2
    // first writes session 2's end, so record 3, which isn't marked a copy, is a duplicate.
    #[test]
    fn a_known_copy_counts_as_mapped_when_it_first_wrote_a_row_and_else_under_its_rule() {
        let records = [
            transcript_record(0, 1, at(), "copy:1", &[]),
            transcript_record(1, 1, at(), "copy:1", &[]),
            transcript_record(2, 1, at(), "copy:2", &[]),
            transcript_record(3, 1, at(), "2", &[]),
        ];
        let ends = session_ends();
        let range = mapped_by(&ends, None, &records);
        let first_writers = BTreeSet::from([raw_ref(0, 9), raw_ref(1, 2)]);
        let [row] = <[PipelineRangeRow; 1]>::try_from(range.counts.rows(
            &*ends,
            None,
            RawTable::Logs,
            &first_writers,
            count_id,
        ))
        .expect("one kind");
        assert_eq!(
            (
                row.mapped_count,
                row.duplicate_count,
                row.skipped_count_by_rule
            ),
            (1, 1, BTreeMap::from([("copy".to_owned(), 2)]))
        );
    }

    #[test]
    fn the_outcome_counts_add_up_to_the_records_counted() {
        let records = [
            transcript_record(0, 1, at(), "skip", &[]),
            transcript_record(1, 1, at(), "garbage", &[]),
            transcript_record(2, 1, at(), "garbage", &[(OVERSIZED, "9000000")]),
            transcript_record(3, 1, at(), "1", &[(OVERSIZED, "9000000")]),
            transcript_record(4, 2, at(), "2", &[]),
            transcript_record(5, 1, at(), "?", &[]),
            transcript_record(6, 2, at(), "2", &[]),
        ];
        let ends = session_ends();
        let range = mapped_by(&ends, None, &records);
        let first_writers = first_writers(&range);
        let rows = range
            .counts
            .rows(&*ends, None, RawTable::Logs, &first_writers, count_id);
        let counted: u64 = rows
            .iter()
            .map(|row| {
                row.mapped_count
                    + row.duplicate_count
                    + row.skipped_count_by_rule.values().sum::<u64>()
                    + row.unmapped_count
                    + row.malformed_count
                    + row.oversized_count
            })
            .sum();
        assert_eq!(counted, 7);
        assert_eq!(rows.iter().map(|row| row.duplicate_count).sum::<u64>(), 1);
    }

    /// `record` with an attribute named each of `names`, each an extra field of its kind.
    fn with_attributes(mut record: RawRecord, names: &[String]) -> RawRecord {
        let RawSignal::Log(log) = &mut record.signal else {
            panic!("a log record");
        };
        log.attributes
            .extend(names.iter().map(|name| (name.clone(), "1".to_owned())));
        record
    }

    /// The `(tenant, offset)` and path of each extra field `range` keeps, in row order.
    fn extra_fields(range: &Mapped) -> Vec<((u128, u64), String)> {
        range
            .tables
            .iter()
            .flat_map(TableRows::rows)
            .filter_map(|row| match row {
                CoreRow::ContentExtraFields(field) => Some((
                    (
                        field.header.tenant_id.as_uuid().as_u128(),
                        field.header.raw_ref.offset,
                    ),
                    field.path.to_string(),
                )),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_scan_indexes_unmapped_and_sessionless_records_as_a_rebuild_does() {
        let harness = EventsHarness::new(1);
        let records = [
            transcript_record(0, 1, at(), "s-1:e:1", &[]),
            transcript_record(1, 1, at(), "s-1:f:2", &[]),
            transcript_record(2, 1, at(), "-:g:3", &[]),
        ];
        let mapped = MappedRange::from_records(
            &[session_ends()],
            Some(&harness),
            &records,
            &PurgeReach::default(),
        );
        let rebuilt = crate::session_index::session_blocks(&harness, RawTable::Logs, &records);
        assert_eq!(rebuilt.len(), 2);
        assert_eq!(mapped.session_blocks, Some(rebuilt));
    }

    #[test]
    fn a_range_masks_a_tagged_value_in_the_rows_it_writes() {
        const SECRET: &str = "tok-synthetic-value-8910";
        let mut record = transcript_record(0, 1, at(), "1", &[]);
        let RawSignal::Log(log) = &mut record.signal else {
            unreachable!("a log record")
        };
        let (key, tag) = crate::fixtures::secret_tag(
            "test-rule",
            0..SECRET.len(),
            TaggedField::Attribute("token"),
        );
        log.attributes.insert(key, tag);
        log.attributes.insert("token".to_owned(), SECRET.to_owned());

        let range = mapped_by(&session_ends(), None, &[record]);
        let token = range
            .tables
            .iter()
            .flat_map(TableRows::rows)
            .find_map(|row| match row {
                CoreRow::ContentExtraFields(field) if &*field.path == "token" => Some(field),
                _ => None,
            })
            .expect("the token's extra field");
        assert_eq!(&*token.value, r#""[secret:test-rule:0]""#);
        assert_eq!(&*token.secrets, [Box::from(SECRET)]);
    }

    // Tenant 1's first record carries 300 extra paths, past the bound; its second repeats a kept
    // path and a counted one and adds a new one. Tenant 2's record keeps its own.
    #[test]
    fn a_range_keeps_the_first_256_distinct_extra_paths_per_key_and_counts_the_rest() {
        let paths: Vec<String> = (0..301).map(|n| format!("p{n:03}")).collect();
        let records = [
            with_attributes(transcript_record(0, 1, at(), "1", &[]), &paths[..300]),
            with_attributes(
                transcript_record(1, 1, at(), "2", &[]),
                &[paths[0].clone(), paths[299].clone(), paths[300].clone()],
            ),
            with_attributes(transcript_record(2, 2, at(), "3", &[]), &paths[299..300]),
        ];
        let ends = session_ends();
        let range = mapped_by(&ends, None, &records);

        let kept: Vec<((u128, u64), String)> = paths[..256]
            .iter()
            .map(|path| ((1, 0), path.clone()))
            .chain([((1, 1), paths[0].clone()), ((2, 2), paths[299].clone())])
            .collect();
        assert_eq!(extra_fields(&range), kept);

        let first_writers = first_writers(&range);
        let overflow: Vec<(u128, u64)> = range
            .counts
            .rows(&*ends, None, RawTable::Logs, &first_writers, count_id)
            .iter()
            .map(|row| {
                (
                    row.tenant_id.as_uuid().as_u128(),
                    row.extra_path_overflow_count,
                )
            })
            .collect();
        assert_eq!(overflow, [(1, 44 + 2), (2, 0)]);
    }

    // The harness's ids name session `s-1` in the first two records, one a re-send of the other,
    // and no session in the third.
    #[test]
    fn an_extra_field_is_in_its_records_session_and_a_re_sent_record_keeps_it_once() {
        let names = ["brand_new".to_owned()];
        let records = [
            with_attributes(transcript_record(0, 1, at(), "s-1:e:1", &[]), &names),
            with_attributes(transcript_record(1, 1, at(), "s-1:e:1", &[]), &names),
            with_attributes(transcript_record(2, 1, at(), "-:e:1", &[]), &names),
        ];
        let harness = crate::fixtures::EventsHarness::new(1);
        let range = mapped_by(&session_ends(), Some(&harness), &records);
        let sessions: Vec<(u64, Option<SessionId>)> = range
            .tables
            .iter()
            .flat_map(TableRows::rows)
            .map(|row| (row.header().raw_ref.offset, row.session_id()))
            .collect();
        assert_eq!(
            sessions,
            [
                (0, Some(crate::fixtures::EventsHarness::session("s-1"))),
                (2, None)
            ]
        );
    }

    // One block holds two records of session `s-1`, at 00:59 and 01:01, each with 200 new paths:
    // the bound is per session and raw block whatever the hour, so the second keeps 56 of its own
    // and its hour's row counts the other 144.
    #[test]
    fn a_blocks_extra_paths_are_bounded_once_across_an_hour_boundary() {
        let paths: Vec<String> = (0..400).map(|n| format!("p{n:03}")).collect();
        let at_minute = |offset, minute, names: &[String]| {
            let mut record =
                with_attributes(transcript_record(offset, 1, at(), "s-1:e:1", &[]), names);
            if let RawSignal::Log(log) = &mut record.signal {
                log.timestamp += TimeDelta::minutes(minute);
            }
            record
        };
        let records = [
            at_minute(0, 59, &paths[..200]),
            at_minute(1, 61, &paths[200..]),
        ];
        let harness = crate::fixtures::EventsHarness::new(1);
        let ends = session_ends();
        let range = mapped_by(&ends, Some(&harness), &records);
        assert_eq!(extra_fields(&range).len(), 256);

        let first_writers = first_writers(&range);
        let overflow: Vec<(DateTime<Utc>, u64)> = range
            .counts
            .rows(&*ends, None, RawTable::Logs, &first_writers, count_id)
            .iter()
            .map(|row| (row.ts, row.extra_path_overflow_count))
            .collect();
        let minutes = |minutes| at() + TimeDelta::minutes(minutes);
        assert_eq!(overflow, [(minutes(59), 0), (minutes(61), 144)]);
    }

    // Session `s-1`'s records fall in two hours, the second hour's two records in two blocks, the
    // newer one first; records that name no session count per block.
    #[test]
    fn a_range_counts_a_sessions_records_per_hour_and_others_per_block() {
        let timed = |offset, block, body, minutes| {
            let mut record = RawRecord {
                block,
                ..transcript_record(offset, 1, at(), body, &[])
            };
            if let RawSignal::Log(log) = &mut record.signal {
                log.timestamp += TimeDelta::minutes(minutes);
            }
            record
        };
        let records = [
            timed(0, 1, "s-1:e:1", 7),
            timed(1, 1, "s-1:e:2", 112),
            timed(0, 2, "s-1:e:3", 67),
            timed(2, 1, "-:e:4", 7),
            timed(1, 2, "-:e:5", 7),
        ];
        let harness = crate::fixtures::EventsHarness::new(1);
        let ends = session_ends();
        let range = mapped_by(&ends, Some(&harness), &records);
        let first_writers = first_writers(&range);
        let rows: Vec<_> = range
            .counts
            .rows(&*ends, None, RawTable::Logs, &first_writers, count_id)
            .into_iter()
            .map(|row| {
                // The fixture's normalizer leaves these bodies unmapped.
                let records = row.unmapped_count;
                (
                    row.session_id,
                    row.block_first,
                    row.block_last,
                    row.first_ts,
                    row.ts,
                    records,
                )
            })
            .collect();
        let session = Some(crate::fixtures::EventsHarness::session("s-1"));
        let minutes = |minutes| at() + TimeDelta::minutes(minutes);
        assert_eq!(
            rows,
            [
                (session, 1, 1, Some(minutes(7)), minutes(7), 1),
                (session, 1, 2, Some(minutes(67)), minutes(112), 2),
                (None, 1, 1, Some(minutes(7)), minutes(7), 1),
                (None, 2, 2, Some(minutes(7)), minutes(7), 1),
            ]
        );
    }

    // Session `s-a` writes 300 distinct paths in block 1 and 200 new ones in block 2, which a
    // bound per session alone would drop. Between its two records in block 1, session `s-b`
    // writes 200 of its own, which a bound per range would let crowd out `s-a`'s second record.
    #[test]
    fn a_sessions_extra_fields_are_bounded_alike_in_a_range_and_in_a_replay_of_it_alone() {
        let paths = |prefix: &str, numbers: std::ops::Range<u32>| -> Vec<String> {
            numbers.map(|n| format!("{prefix}{n:03}")).collect()
        };
        let in_block = |block, record: RawRecord| RawRecord { block, ..record };
        let session_a = [
            with_attributes(
                transcript_record(0, 1, at(), "s-a:e:1", &[]),
                &paths("p", 0..200),
            ),
            with_attributes(
                transcript_record(2, 1, at(), "s-a:e:2", &[]),
                &paths("p", 200..300),
            ),
            in_block(
                2,
                with_attributes(
                    transcript_record(0, 1, at(), "s-a:e:3", &[]),
                    &paths("p", 300..500),
                ),
            ),
        ];
        let session_b = with_attributes(
            transcript_record(1, 1, at(), "s-b:e:1", &[]),
            &paths("q", 0..200),
        );
        let [first, second, third] = session_a.clone();
        let range = [first, session_b, second, third];

        let harness = crate::fixtures::EventsHarness::new(1);
        let session = crate::fixtures::EventsHarness::session("s-a");
        let rows_of_a = |records: &[RawRecord]| -> Vec<CoreRow> {
            mapped_by(&session_ends(), Some(&harness), records)
                .tables
                .iter()
                .flat_map(TableRows::rows)
                .filter(|row| row.session_id() == Some(session))
                .cloned()
                .collect()
        };
        let alone = rows_of_a(&session_a);
        assert_eq!(alone.len(), 256 + 200);
        assert_eq!(rows_of_a(&range), alone);
    }

    #[test]
    fn an_events_first_row_in_block_order_wins_whichever_normalizer_maps_it() {
        // The normalizer listed first reads only block 2's stream, the other only block 1's.
        let [late, early]: [StreamName; 2] = ["synthetic.late", "synthetic.early"]
            .map(|stream| stream.parse().expect("a valid stream"));
        let listed_first =
            SessionEnds::new("synthetic.first".parse().expect("a valid id"), late.clone());
        let listed_second = SessionEnds::new(
            "synthetic.second".parse().expect("a valid id"),
            early.clone(),
        );
        // Both records end session 7, so their rows share an `event_id`; the reasons differ.
        let records =
            [(1, early, "7+1"), (2, late, "7+2")].map(|(block, stream, body)| RawRecord {
                block,
                stream,
                ..transcript_record(0, 1, at(), body, &[])
            });

        let normalizers: [Arc<dyn Normalizer>; 2] =
            [Arc::new(listed_first), Arc::new(listed_second)];
        let range = MappedRange::from_records(&normalizers, None, &records, &PurgeReach::default());
        let reasons: Vec<Option<&str>> = range
            .tables
            .iter()
            .flat_map(TableRows::rows)
            .map(|row| match row {
                CoreRow::SessionEnd(end) => end.reason.as_deref(),
                other => panic!("a session end, got {other:?}"),
            })
            .collect();
        assert_eq!(reasons, [Some("x")]);
        assert_eq!(
            range.counts.keys().collect::<Vec<_>>(),
            [normalizers[0].id(), normalizers[1].id()],
            "each normalizer counts the record it read"
        );
    }

    // A session purge's reach leaves out its tenant's rows of the session from records up to it,
    // keeps the rows of a later record, another session and another tenant, and names the first
    // record of each event left out as its writer.
    #[test]
    fn a_purge_reach_leaves_out_the_sessions_rows_up_to_it_and_names_their_first_writers() {
        let normalizers: Vec<Arc<dyn Normalizer>> = EventsConnector::new(1)
            .normalizers()
            .into_iter()
            .map(Arc::from)
            .collect();
        let on = |block, offset, tenant, body: &str| RawRecord {
            block,
            stream: EventsConnector::stream(),
            ..transcript_record(offset, tenant, at(), body, &[])
        };
        let records = [
            on(1, 0, 1, "a:7:first"),
            on(1, 1, 2, "a:7:other-tenant"),
            on(2, 0, 1, "a:7:resent"),
            on(2, 1, 1, "b:7:other-session"),
            on(3, 0, 1, "a:8:after"),
        ];
        let reach = PurgeReach::for_tenant(
            TenantId::from_uuid(uuid_of(1)),
            BTreeMap::from([(EventsHarness::session("a"), 2)]),
        );

        let range = MappedRange::from_records(&normalizers, None, &records, &reach);
        let mut kept: Vec<RawRef> = range
            .tables
            .iter()
            .flat_map(TableRows::rows)
            .map(|row| row.header().raw_ref)
            .collect();
        kept.sort();
        assert_eq!(kept, [raw_ref(1, 1), raw_ref(2, 1), raw_ref(3, 0)]);
        assert_eq!(range.purged_writers, BTreeSet::from([raw_ref(1, 0)]));
    }

    #[test]
    fn every_record_of_a_row_whose_version_is_untested_counts_as_untested() {
        let versioned = |offset, version: &str| RawRecord {
            harness_version: Some(version.parse().expect("a valid version")),
            ..transcript_record(offset, 1, at(), "skip", &[])
        };
        let records = [
            versioned(0, "1.0"),
            versioned(1, "1.1"),
            versioned(2, "1.1"),
            RawRecord {
                harness_version: Some("1.1".parse().expect("a valid version")),
                ..transcript_record(4, 1, at(), "1", &[(OVERSIZED, "9000000")])
            },
            transcript_record(3, 1, at(), "skip", &[]),
        ];
        let ends = session_ends();
        let range = mapped_by(&ends, None, &records);
        let versions =
            VersionRanges::single(Box::new([])).tested(["1.0".parse().expect("a valid version")]);
        let rows = range.counts.rows(
            &*ends,
            Some(&versions),
            RawTable::Logs,
            &BTreeSet::new(),
            count_id,
        );
        // The oversized record counts in a row of its own, with no kind.
        let mut untested = BTreeMap::new();
        for row in &rows {
            let version = row.harness_version.as_ref().map(HarnessVersion::as_str);
            *untested.entry(version).or_default() += row.untested_version_count;
        }
        assert_eq!(
            untested,
            BTreeMap::from([(None, 0), (Some("1.0"), 0), (Some("1.1"), 3)])
        );
    }

    /// A content row and a title row from `record`, each holding `text`.
    fn rows_holding(record: &RawRecord, text: &str) -> Vec<CoreRow> {
        let session = crate::fixtures::EventsHarness::session("s-1");
        let header = RowContext::new(record, 1).header(session.into(), at(), BTreeMap::new());
        vec![
            CoreRow::ContentMessages(Box::new(ContentMessageRow::from_text(
                header.clone(),
                session,
                text,
            ))),
            CoreRow::SessionEvent(Box::new(SessionEventRow {
                header,
                session_id: session,
                turn_id: None,
                kind: "title".parse().expect("a valid kind"),
                title: Some(text.into()),
            })),
        ]
    }

    #[test]
    fn content_rows_mask_each_value_their_records_tags_name_and_keep_it() {
        const SECRET: &str = "tok-synthetic-value-0123";
        let body = format!("key={SECRET} and again {SECRET}");
        let mut record = transcript_record(0, 1, at(), &body, &[]);
        let RawSignal::Log(log) = &mut record.signal else {
            unreachable!("a log record")
        };
        let (key, tag) =
            crate::fixtures::secret_tag("test-rule", 4..4 + SECRET.len(), TaggedField::Body);
        log.attributes.insert(key, tag);

        let mut rows = rows_holding(&record, &body);
        record.mask_secrets_in(&mut rows);
        let [
            CoreRow::ContentMessages(content),
            CoreRow::SessionEvent(title),
        ] = &rows[..]
        else {
            panic!("the two rows, got {rows:?}");
        };
        let masked = "key=[secret:test-rule:0] and again [secret:test-rule:0]";
        assert_eq!(&*content.text, masked);
        assert!(content.blocks.contains(masked), "{}", content.blocks);
        assert_eq!(&*content.secrets, [Box::from(SECRET)]);
        assert_eq!(
            title.title.as_deref(),
            Some(&*body),
            "a meta column keeps its text"
        );
    }

    #[test]
    fn titles_and_branches_mask_each_value_without_keeping_it() {
        const SECRET: &str = "tok-synthetic-value-0123";
        let body = format!("rotate {SECRET} now");
        let mut record = transcript_record(0, 1, at(), &body, &[]);
        let RawSignal::Log(log) = &mut record.signal else {
            unreachable!("a log record")
        };
        let (key, tag) =
            crate::fixtures::secret_tag("test-rule", 7..7 + SECRET.len(), TaggedField::Body);
        log.attributes.insert(key, tag);

        for (kind, is_masked) in [
            ("custom-title", true),
            (GIT_BRANCH_EVENT_KIND, true),
            (ANTIGRAVITY_TITLE_EVENT_KIND, true),
            ("relocated", false),
        ] {
            let mut rows = rows_holding(&record, &body);
            let Some(CoreRow::SessionEvent(event)) = rows.last_mut() else {
                panic!("an event row, got {rows:?}");
            };
            event.kind = kind.parse().expect("a valid kind");
            // As an event of a session that entered a worktree holds its branch.
            let attributes = &mut event.header.attributes;
            attributes.insert("claude-code.worktree_branch".to_owned(), body.clone());
            record.mask_secrets_in(&mut rows);
            let Some(CoreRow::SessionEvent(event)) = rows.last() else {
                panic!("an event row, got {rows:?}");
            };
            let masked = "rotate [secret:test-rule] now";
            let expected = if is_masked { masked } else { &*body };
            assert_eq!(event.title.as_deref(), Some(expected), "{kind}");
            assert_eq!(
                event.header.attributes["claude-code.worktree_branch"], masked,
                "{kind}"
            );
        }
    }

    /// Raw stores a list or map as its JSON text, which a tag names a range of like any other.
    #[test]
    fn a_tag_in_a_list_and_one_in_the_resource_mask_the_records_content() {
        const LISTED: &str = "tok-synthetic-value-2345";
        const STARTED_WITH: &str = "key-synthetic-digits-6789";
        let tagged_list = |field: &str, secret: &str| {
            let text = format!(r#"["--key","{secret}"]"#);
            let start = text.find(secret).expect("the list holds it");
            let tag = crate::fixtures::secret_tag(
                "test-rule",
                start..start + secret.len(),
                TaggedField::Attribute(field),
            );
            [(field.to_owned(), text), tag]
        };
        let mut record = transcript_record(0, 1, at(), "", &[]);
        record
            .resource
            .extend(tagged_list("process.command_args", STARTED_WITH));
        let RawSignal::Log(log) = &mut record.signal else {
            unreachable!("a log record")
        };
        log.attributes.extend(tagged_list("arguments", LISTED));

        let mut rows = rows_holding(&record, &format!("{LISTED} then {STARTED_WITH}"));
        record.mask_secrets_in(&mut rows);
        let CoreRow::ContentMessages(content) = &rows[0] else {
            panic!("a content row first, got {rows:?}");
        };
        assert_eq!(
            &*content.text,
            "[secret:test-rule:0] then [secret:test-rule:1]"
        );
    }

    #[test]
    fn a_span_events_tag_masks_the_content_its_span_makes() {
        const SECRET: &str = "tok-synthetic-value-4567";
        let (key, tag) = crate::fixtures::secret_tag(
            "test-rule",
            0..SECRET.len(),
            TaggedField::Attribute("prompt"),
        );
        let record = RawRecord {
            signal: RawSignal::Span(Box::new(RawSpan {
                start: at(),
                duration_ns: 1,
                trace_id: "0".repeat(32).parse().expect("a valid trace id"),
                span_id: "0".repeat(16).parse().expect("a valid span id"),
                parent_span_id: None,
                name: "test".to_owned(),
                status_code: String::new(),
                attributes: BTreeMap::new(),
                events: Box::new([RawSpanEvent {
                    timestamp: at(),
                    name: "prompt".to_owned(),
                    attributes: BTreeMap::from([
                        ("prompt".to_owned(), SECRET.to_owned()),
                        (key, tag),
                    ]),
                }]),
            })),
            ..transcript_record(0, 1, at(), "", &[])
        };
        let mut rows = rows_holding(&record, &format!("say {SECRET}"));
        record.mask_secrets_in(&mut rows);
        let CoreRow::ContentMessages(content) = &rows[0] else {
            panic!("a content row first, got {rows:?}");
        };
        assert_eq!(&*content.text, "say [secret:test-rule:0]");
    }
}
