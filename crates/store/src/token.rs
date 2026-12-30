//! Insert deduplication tokens, and the replay's counts token, which no insert carries: the one
//! place each is spelled.

use std::fmt::{self, Write as _};

use scry_schema::{
    CoreTable, LinkBatch, NormalizerId, PipelineRangeRow, SessionBlockRow, SessionId,
};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use crate::clickhouse::CORE_INSERT_BUDGET_BYTES;
use crate::clickhouse::DaysBatch;
use crate::server::replay::{IndexRebuild, IndexedStream, NormalizerTable, ReplayInsertGroup};
use crate::{BlockRange, ConsumerBatch, CursorKey};

/// An `insert_deduplication_token`: two inserts with one token count once.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DedupToken(Box<str>);

impl DedupToken {
    /// The insert token of chunk `chunk_index` of a planned range's rows of `target`,
    /// `<consumer>[@<version>]:<read table>@<read table uuid>:<done_hi + 1>-<plan_hi>:<target table>:bytes=<budget>:chunk=<chunk_index>`;
    /// for a normalizer, the read table is its raw table. `table_uuid` is the read table's
    /// `system.tables.uuid`, so a recreated table, whose block numbers start again, never
    /// repeats an old range's token, and the budget ([`CORE_INSERT_BUDGET_BYTES`]) keeps a
    /// changed budget, which cuts other chunks, from reusing one.
    pub(crate) fn for_range(
        key: &CursorKey,
        table_uuid: Uuid,
        range: BlockRange,
        target: CoreTable,
        chunk_index: usize,
    ) -> Self {
        let range = range_target(key, table_uuid, range, target);
        Self(format!("{range}:bytes={CORE_INSERT_BUDGET_BYTES}:chunk={chunk_index}").into())
    }

    /// The insert token of a planned range's record counts,
    /// `<consumer>[@<version>]:<read table>@<read table uuid>:<done_hi + 1>-<plan_hi>:core_pipeline_range`:
    /// a pass counts its whole range in one insert, so a rerun's counts are the same rows.
    pub(crate) fn for_range_counts(key: &CursorKey, table_uuid: Uuid, range: BlockRange) -> Self {
        Self(range_target(key, table_uuid, range, PipelineRangeRow::TABLE).into())
    }

    /// The insert token of a scan's session index rows of its planned range,
    /// `<consumer>[@<version>]:<read table>@<read table uuid>:<done_hi + 1>-<plan_hi>:core_session_block`:
    /// the range's rows go in one insert, a few per block.
    pub(crate) fn for_session_blocks(key: &CursorKey, table_uuid: Uuid, range: BlockRange) -> Self {
        let (consumer, read) = (key.versioned_consumer(), key.source_table());
        let (lo, hi) = (range.lo(), range.hi());
        let target = SessionBlockRow::TABLE;
        Self(format!("{consumer}:{read}@{table_uuid}:{lo}-{hi}:{target}").into())
    }

    /// The insert token of `rebuild`'s session index rows of `range`,
    /// `rebuild:<harness>/<stream>@<version>:<read table>@<read table uuid>:<lo>-<hi>:core_session_block`:
    /// the rows of one stream's records in the same blocks are the same rows.
    pub(crate) fn for_index_rebuild(rebuild: &IndexRebuild, range: BlockRange) -> Self {
        let IndexRebuild {
            stream:
                IndexedStream {
                    harness,
                    table,
                    stream,
                },
            version,
            table_uuid,
        } = rebuild;
        let (lo, hi) = (range.lo(), range.hi());
        let target = SessionBlockRow::TABLE;
        Self(
            format!("rebuild:{harness}/{stream}@{version}:{table}@{table_uuid}:{lo}-{hi}:{target}")
                .into(),
        )
    }

    /// The insert token of chunk `chunk_index` of group `group` of a replay step's rows of
    /// `target`, `replay:<run key>:<ordinal>:<attempt>:<target>:group=<group>:bytes=<budget>:chunk=<chunk_index>`.
    /// The attempt rises before each try deletes the step's rows, so a later try never reuses a
    /// token whose rows the delete took back, which the deduplication log would drop; the run
    /// key is random per run, so a run started after Postgres was restored or recreated never
    /// spells an earlier run's tokens.
    pub(crate) fn for_replay(
        group: &ReplayInsertGroup,
        target: CoreTable,
        chunk_index: usize,
    ) -> Self {
        let ReplayInsertGroup {
            run_key,
            ordinal,
            attempt,
            group,
        } = group;
        Self(
            format!(
                "replay:{run_key}:{ordinal}:{attempt}:{target}:group={group}:bytes={CORE_INSERT_BUDGET_BYTES}:chunk={chunk_index}"
            )
            .into(),
        )
    }

    /// The token of a batch of one consumer's sessions stored by one statement,
    /// `sessions:<consumer>@<version>:<tenant>:<generation>:<sessions digest>`, the digest the
    /// first 16 bytes of a SHA-256 over the sessions in order of id: a retried insert of the
    /// batch is dropped, and a batch of other sessions under the same generation lands beside it.
    pub(crate) fn for_sessions(batch: &ConsumerBatch) -> Self {
        let ConsumerBatch {
            tenant_id,
            consumer,
            linker_version,
            generation,
            sessions,
        } = batch;
        let mut sorted: Vec<&SessionId> = sessions.iter().collect();
        sorted.sort_unstable();
        let digest = sorted
            .iter()
            .fold(Sha256::new(), |hasher, session| {
                hasher.chain_update(session.as_bytes())
            })
            .finalize();
        let mut token = format!("sessions:{consumer}@{linker_version}:{tenant_id}:{generation}:");
        for byte in &digest[..16] {
            write!(token, "{byte:02x}").expect("writes to a String");
        }
        Self(token.into())
    }

    /// The token of a batch of the slow thresholds consumer's days stored by one statement,
    /// `days:<consumer>@<version>:<tenant>:<generation>:<days>`, the days in order: a retried
    /// insert of the batch is dropped.
    pub(crate) fn for_days(batch: &DaysBatch) -> Self {
        let DaysBatch {
            tenant_id,
            consumer,
            linker_version,
            generation,
            days,
        } = batch;
        let mut sorted = days.to_vec();
        sorted.sort_unstable();
        let days: Vec<String> = sorted.iter().map(ToString::to_string).collect();
        Self(
            format!(
                "days:{consumer}@{linker_version}:{tenant_id}:{generation}:{}",
                days.join(",")
            )
            .into(),
        )
    }

    /// A link batch's token, `<linker>@<version>:<tenant>:<unit>:<generation>:<unit_digest>`.
    /// The tenant keeps two tenants' equal units apart in the shared `core_link`. The generation
    /// lets a later settle pass insert even when its digest returns to an older batch's, as
    /// after a normalizer rollback; two passes on one generation and the same rows count once.
    pub(crate) fn for_batch(batch: &LinkBatch) -> Self {
        let (linker, version, tenant) = (batch.linker(), batch.linker_version(), batch.tenant_id());
        let (unit, generation, digest) = (batch.unit(), batch.generation(), batch.unit_digest());
        Self(format!("{linker}@{version}:{tenant}:{unit}:{generation}:{digest}").into())
    }
}

/// The counts token of a replay's record counts of `cursor`'s normalizer,
/// `<normalizer>@<version>:<raw table>:replay:core_pipeline_range`, which keys their ids
/// ([`NormalizerTable::replay_count_id`]). It is no [`DedupToken`], since no insert carries it: a
/// replay's swap inserts its counts with deduplication off. It keeps their ids apart from every
/// pass's, whose counts token names the read table's uuid and a range, since a pass's insert
/// drops a count whose id is stored.
pub(crate) fn replay_counts_token(cursor: &NormalizerTable) -> String {
    let NormalizerTable {
        normalizer,
        version,
        table,
    } = cursor;
    let target = PipelineRangeRow::TABLE;
    format!("{normalizer}@{version}:{table}:replay:{target}")
}

/// The counts token of `normalizer`'s record counts in a planned range,
/// `<counts token>:<normalizer>`, of the plan's insert token `counts`
/// ([`DedupToken::for_range_counts`]), which keys their ids
/// ([`PlannedCursor::range_count_id`](crate::PlannedCursor::range_count_id)). A scan's pass
/// counts for each of its normalizers under one insert, so the normalizer keeps two normalizers'
/// counts of the same records apart.
pub(crate) fn pass_counts_token(counts: &DedupToken, normalizer: &NormalizerId) -> String {
    format!("{counts}:{normalizer}")
}

/// What every token of a planned range's inserts starts with, the range and the table it writes:
/// `<consumer>[@<version>]:<read table>@<read table uuid>:<done_hi + 1>-<plan_hi>:<target table>`,
/// without the version for a scan, which has none.
fn range_target(
    key: &CursorKey,
    table_uuid: Uuid,
    range: BlockRange,
    target: impl fmt::Display,
) -> String {
    let (consumer, read) = (key.versioned_consumer(), key.source_table());
    let (lo, hi) = (range.lo(), range.hi());
    format!("{consumer}:{read}@{table_uuid}:{lo}-{hi}:{target}")
}

impl fmt::Display for DedupToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use scry_schema::{ExtId, HarnessKind, RawTable, SessionId, TenantId, Unit};

    use super::*;
    use crate::server::replay::ReplayKey;

    fn scan() -> CursorKey {
        CursorKey::Scan {
            owner: ExtId::from(&HarnessKind::ClaudeCode),
            table: RawTable::Logs,
        }
    }

    /// A normalizer of [`scan`]'s, as a replay counts its records.
    fn replayed() -> NormalizerTable {
        NormalizerTable {
            normalizer: "claude-code.otel".parse().expect("valid id"),
            version: 1,
            table: RawTable::Logs,
        }
    }

    fn batch(tenant: u128, generation: u64) -> LinkBatch {
        LinkBatch::new(
            TenantId::from_uuid(Uuid::from_u128(tenant)),
            "synthetic.root_session".parse().expect("valid id"),
            2,
            Unit::Session(SessionId::from_bytes([0xab; 16])),
            generation,
            [],
        )
    }

    /// A batch of `sessions`, each named by one repeated byte, at `generation`.
    fn session_batch(generation: u64, sessions: &[u8]) -> ConsumerBatch {
        ConsumerBatch {
            tenant_id: TenantId::from_uuid(Uuid::from_u128(7)),
            consumer: "core.call_lines".parse().expect("valid id"),
            linker_version: 5,
            generation,
            sessions: sessions
                .iter()
                .map(|&byte| SessionId::from_bytes([byte; 16]))
                .collect(),
        }
    }

    #[test]
    fn a_sessions_batch_token_names_its_sessions_in_any_order() {
        let token = |generation, sessions: &[u8]| {
            DedupToken::for_sessions(&session_batch(generation, sessions)).to_string()
        };
        assert!(
            token(41, &[0xab])
                .starts_with("sessions:core.call_lines@5:00000000-0000-0000-0000-000000000007:41:"),
            "{}",
            token(41, &[0xab])
        );
        assert_eq!(
            token(41, &[0xab, 0xcd]),
            token(41, &[0xcd, 0xab]),
            "a retry"
        );
        assert_ne!(token(41, &[0xab]), token(41, &[0xcd]), "other sessions");
        assert_ne!(
            token(41, &[0xab]),
            token(41, &[0xab, 0xcd]),
            "more sessions"
        );
        assert_ne!(token(41, &[0xab]), token(42, &[0xab]), "another attempt");
    }

    #[test]
    fn a_token_spells_out_its_parts() {
        let range = BlockRange::new(1201, 1350).expect("non-empty");
        let token = DedupToken::for_range(
            &scan(),
            Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef),
            range,
            CoreTable::LlmCallOtel,
            3,
        );
        // A scan has no version, and its consumer spells no other cursor's.
        assert_eq!(
            token.to_string(),
            "claude-code/scan:raw_otel_logs@01234567-89ab-cdef-0123-456789abcdef:1201-1350:core_llm_call_otel:bytes=1048576:chunk=3"
        );
        let table_uuid = Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
        assert_eq!(
            DedupToken::for_range_counts(&scan(), table_uuid, range).to_string(),
            "claude-code/scan:raw_otel_logs@01234567-89ab-cdef-0123-456789abcdef:1201-1350:core_pipeline_range"
        );
        assert_eq!(
            pass_counts_token(
                &DedupToken::for_range_counts(&scan(), table_uuid, range),
                &replayed().normalizer
            ),
            "claude-code/scan:raw_otel_logs@01234567-89ab-cdef-0123-456789abcdef:1201-1350:core_pipeline_range:claude-code.otel"
        );
        assert_eq!(
            replay_counts_token(&replayed()),
            "claude-code.otel@1:raw_otel_logs:replay:core_pipeline_range"
        );

        // The digest of no rows is the head of SHA-256 over nothing.
        assert_eq!(
            DedupToken::for_batch(&batch(7, 41)).to_string(),
            "synthetic.root_session@2:00000000-0000-0000-0000-000000000007:abababababababababababababababab:41:e3b0c44298fc1c149afbf4c8996fb924"
        );

        let group = ReplayInsertGroup {
            run_key: ReplayKey(Uuid::from_u128(12)),
            ordinal: 3,
            attempt: 2,
            group: 5,
        };
        assert_eq!(
            DedupToken::for_replay(&group, CoreTable::Message, 1).to_string(),
            "replay:00000000-0000-0000-0000-00000000000c:3:2:core_message:group=5:bytes=1048576:chunk=1"
        );

        assert_eq!(
            DedupToken::for_session_blocks(&scan(), Uuid::from_u128(1), range).to_string(),
            "claude-code/scan:raw_otel_logs@00000000-0000-0000-0000-000000000001:1201-1350:core_session_block"
        );
        assert_eq!(
            DedupToken::for_index_rebuild(
                &IndexRebuild {
                    stream: IndexedStream {
                        harness: HarnessKind::ClaudeCode,
                        table: RawTable::Logs,
                        stream: "claude-code.otel".parse().expect("valid stream"),
                    },
                    version: 2,
                    table_uuid: Uuid::from_u128(1),
                },
                range,
            )
            .to_string(),
            "rebuild:claude-code/claude-code.otel@2:raw_otel_logs@00000000-0000-0000-0000-000000000001:1201-1350:core_session_block"
        );
    }

    #[test]
    fn a_recreated_raw_table_gets_new_range_tokens() {
        let scan = scan();
        let range = BlockRange::new(1, 1).expect("non-empty");
        let token = |uuid| {
            DedupToken::for_range(&scan, Uuid::from_u128(uuid), range, CoreTable::LlmCall, 0)
        };
        assert_ne!(token(1), token(2));
    }

    #[test]
    fn a_replays_counts_token_is_apart_from_every_pass_token_of_its_scan() {
        let replay = replay_counts_token(&replayed());
        for (uuid, lo, hi) in [(0, 1, 1), (1, 1, 9), (u128::MAX, 7, u64::MAX)] {
            let range = BlockRange::new(lo, hi).expect("non-empty");
            let pass = DedupToken::for_range_counts(&scan(), Uuid::from_u128(uuid), range);
            assert_ne!(replay, pass.to_string());
            assert_ne!(replay, pass_counts_token(&pass, &replayed().normalizer));
        }
    }

    #[test]
    fn two_tenants_get_different_batch_tokens() {
        assert_ne!(
            DedupToken::for_batch(&batch(1, 5)),
            DedupToken::for_batch(&batch(2, 5))
        );
    }

    #[test]
    fn two_consumers_of_one_session_and_generation_get_different_batch_tokens() {
        let consumer = |id: &str| {
            LinkBatch::new(
                TenantId::from_uuid(Uuid::from_u128(1)),
                id.parse().expect("valid id"),
                1,
                Unit::Session(SessionId::from_bytes([0xab; 16])),
                5,
                [],
            )
        };
        assert_ne!(
            DedupToken::for_batch(&consumer("core.call_lines")),
            DedupToken::for_batch(&consumer("core.session_facts"))
        );
    }

    #[test]
    fn a_later_generation_of_the_same_rows_gets_a_new_token() {
        assert_ne!(
            DedupToken::for_batch(&batch(1, 5)),
            DedupToken::for_batch(&batch(1, 6))
        );
    }
}
