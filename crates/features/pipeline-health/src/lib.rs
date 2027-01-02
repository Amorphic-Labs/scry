//! The pipeline-health feature: each record's outcome per stream and kind, what the pipeline
//! couldn't attach, and the collector queue. Its metric definitions, logic and SQL live here; the
//! server's `features.rs` collects them and serves its endpoints.

mod uncounted;

use scry_pipeline::SetupFlag;
use scry_query::{
    Dimension, EmptyBucket, HARNESS_SQL, MetricDef, MetricSource, MetricUnit, MetricValue,
    RANGE_END_SQL, RANGE_START_SQL, TENANT_SQL, calls_without_otel_facet_sql,
    raw_line_read_fallbacks_sql, tenant_and_range_sql, ts_in_range_sql, unlinked_rows_sql,
    unresolved_tail_hashes_sql,
};
use scry_schema::DataClass;
pub use uncounted::{UncountedRecord, uncounted_records};

/// The feature's metric definitions.
pub fn metrics() -> impl Iterator<Item = MetricDef> {
    [
        record_outcomes(),
        unmapped(),
        malformed(),
        orphan_forks(),
        calls_without_otel_facet(),
        unlinked_rows(),
        unresolved_tail_hashes(),
        unrecorded_requests(),
        raw_line_read_fallbacks(),
        compactions_without_otel_call(),
        redacted_tool_details(),
        redacted_prompts(),
        missing_request_bodies(),
        requests_without_body_logging(),
        agent_state_disk_free_bytes(),
        agent_dropped_records(),
        agent_held_records(),
        agent_refusals(),
        agent_tagged_values(),
        agent_distinct_tagged_values(),
        agent_suppressed_values(),
        data_disk_free_bytes(),
        collector_queue_size(),
        loop_failures(),
        clickhouse_memory_share(),
        clickhouse_patch_share(),
        part_cpu(),
        part_memory(),
        part_unread(),
        store_disk(),
        clickhouse_parts(),
        postgres_pool(),
        collector_export_failures(),
        ingest_lag(),
    ]
    .into_iter()
}

/// The stream of Claude Code's OTel log events, whose kind is the event name.
const CLAUDE_CODE_OTEL: &str = "claude-code.otel";

/// The stream of Codex's OTel log events, whose kind is the event name.
const CODEX_OTEL: &str = "codex.otel";

/// The (stream, kind) pairs whose records the metric of `flag` reads: every pair a harness
/// inventory flags with it.
pub const fn flagged_kinds(flag: SetupFlag) -> &'static [(&'static str, &'static str)] {
    match flag {
        SetupFlag::RedactedToolDetails => &[(CLAUDE_CODE_OTEL, "tool_result")],
        SetupFlag::RedactedPrompts => &[
            (CLAUDE_CODE_OTEL, "user_prompt"),
            (CODEX_OTEL, "codex.user_prompt"),
        ],
    }
}

/// Records of every record of the (stream, kind) pairs `kinds` that the normalize loop counted
/// in range, whatever its outcome, with `sample` as each one's sample, then `columns`.
///
/// The feature reader reads no raw table, so each record is unrolled from its
/// `core_pipeline_range` row as `record`, numbered from 0 there, and [`RECORD_ID_SQL`] is its id.
/// A record's time is its row's: the newest time of the records the row counts, all in one hour.
fn counted_records(kinds: &[(&str, &str)], sample: &str, columns: &str) -> String {
    let kinds = kinds
        .iter()
        .map(|(stream, kind)| format!("(stream = '{stream}' AND record_kind = '{kind}')"))
        .collect::<Vec<_>>()
        .join(" OR ");
    // An oversized record has no kind, so no kind filter reads its row.
    format!(
        "SELECT tenant_id, ts, {sample} AS sample, nullIf({HARNESS_SQL}, '') AS harness, {columns} \
         FROM core_pipeline_range \
         ARRAY JOIN range({KIND_COUNT_SQL}) \
            AS record \
         WHERE {} AND ({kinds})",
        tenant_and_range_sql()
    )
}

/// The number of records of a named kind. Oversized records have no kind.
const KIND_COUNT_SQL: &str = "mapped_count + duplicate_count \
    + arraySum(mapValues(skipped_count_by_rule)) + unmapped_count + malformed_count";

/// A counted record's id: its range row's, then its number there.
const RECORD_ID_SQL: &str = "concat(event_id, toString(record))";

/// Records of the records of `flag`'s [`flagged_kinds`], each flagged when its number is below
/// its range row's count of the flag: a flag's count says how many, never which.
fn flagged_records(flag: SetupFlag) -> MetricSource {
    MetricSource::Sql(
        counted_records(
            flagged_kinds(flag),
            RECORD_ID_SQL,
            &format!(
                "record < flagged_count_by_flag['{}'] AS is_flagged",
                flag.as_str()
            ),
        )
        .into(),
    )
}

/// An optional metadata dimension.
fn dimension(name: &str, description: &str) -> Dimension {
    Dimension {
        name: name.parse().expect("a plain identifier"),
        description: description.into(),
        class: DataClass::Meta,
        is_required: false,
    }
}

/// The harness that sent a record, from its stream's owner.
fn harness_dimension() -> Dimension {
    dimension(
        "harness",
        "The harness that sent the records, from their stream's owner, such as `claude-code`.",
    )
}

/// A record's harness version, as its records state it.
fn harness_version_dimension() -> Dimension {
    dimension(
        "harness_version",
        "The harness version the records state, such as `2.1.318`; null where they state none.",
    )
}

/// What the normalize loop did with one record: each counted record has exactly one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome {
    /// It wrote a row no earlier pass had stored.
    Mapped,
    /// Every row it wrote was stored already: an agent re-send, or a fact a harness repeats.
    Duplicate,
    /// A named rule citing the harness skips it.
    Skipped,
    /// It is well-formed, and no rule maps or skips it.
    Unmapped,
    /// It doesn't parse, or its kind can't be read.
    Malformed,
    /// The agent sent a placeholder for it, since it was over the size limit.
    Oversized,
}

impl Outcome {
    const ALL: [Self; 6] = [
        Self::Mapped,
        Self::Duplicate,
        Self::Skipped,
        Self::Unmapped,
        Self::Malformed,
        Self::Oversized,
    ];

    /// Its name, as the `outcome` dimension holds it.
    const fn as_str(self) -> &'static str {
        match self {
            Self::Mapped => "mapped",
            Self::Duplicate => "duplicate",
            Self::Skipped => "skipped",
            Self::Unmapped => "unmapped",
            Self::Malformed => "malformed",
            Self::Oversized => "oversized",
        }
    }

    /// Its count's `core_pipeline_range` column; `None` for skipped, counted per rule.
    const fn count_column(self) -> Option<&'static str> {
        match self {
            Self::Mapped => Some("mapped_count"),
            Self::Duplicate => Some("duplicate_count"),
            Self::Skipped => None,
            Self::Unmapped => Some("unmapped_count"),
            Self::Malformed => Some("malformed_count"),
            Self::Oversized => Some("oversized_count"),
        }
    }
}

/// Records of the counted records in range by outcome: one per range row, outcome and skip rule
/// with a count above 0, its count as `records`, of the outcomes `outcomes` keeps.
///
/// The sample is that (range row, outcome, rule), so a metric's samples count them, not records.
fn outcome_records(outcomes: &[Outcome]) -> MetricSource {
    let counted = Outcome::ALL
        .iter()
        .filter_map(|outcome| {
            let column = outcome.count_column()?;
            Some(format!("('{}', '', {column})", outcome.as_str()))
        })
        .collect::<Vec<_>>()
        .join(", ");
    let kept = outcomes
        .iter()
        .map(|outcome| format!("'{}'", outcome.as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    // The inner read renames the columns a dimension takes the name of: an alias shadows its
    // column for every expression of its scope, and the harness reads `stream`.
    MetricSource::Sql(
        format!(
            "SELECT tenant_id, ts, concat(event_id, counted.1, counted.2) AS sample, harness, \
                nullIf(stream_name, '') AS stream, nullIf(version_name, '') AS harness_version, \
                nullIf(kind_name, '') AS record_kind, toNullable(counted.1) AS outcome, \
                nullIf(counted.2, '') AS skip_rule, counted.3 AS records \
             FROM (SELECT tenant_id, ts, event_id, nullIf({HARNESS_SQL}, '') AS harness, \
                    CAST(stream, 'String') AS stream_name, \
                    CAST(harness_version, 'String') AS version_name, \
                    CAST(record_kind, 'String') AS kind_name, counted \
                FROM core_pipeline_range \
                ARRAY JOIN arrayConcat([{counted}], \
                    arrayMap((rule, records) -> ('{skipped}', toString(rule), records), \
                        mapKeys(skipped_count_by_rule), mapValues(skipped_count_by_rule))) \
                    AS counted \
                WHERE {tenant_and_range} AND counted.3 > 0 AND counted.1 IN ({kept}))",
            skipped = Outcome::Skipped.as_str(),
            tenant_and_range = tenant_and_range_sql(),
        )
        .into(),
    )
}

/// The dimensions of a count of records by outcome, but the outcome and skip rule.
fn record_dimensions() -> [Dimension; 4] {
    [
        harness_dimension(),
        dimension(
            "stream",
            "The stream the records came on, such as `claude-code.transcript`.",
        ),
        harness_version_dimension(),
        dimension(
            "record_kind",
            "The records' kind in their stream's inventory, such as `assistant`; null where it \
             couldn't be read, as for an oversized placeholder.",
        ),
    ]
}

/// A count of the records' counts.
fn record_count_value(description: &str) -> MetricValue {
    MetricValue {
        name: "records".parse().expect("a plain identifier"),
        description: description.into(),
        unit: MetricUnit::Count,
        sql: "toFloat64(sum(records))".into(),
        is_additive: true,
        empty_bucket: EmptyBucket::Zero,
    }
}

/// `pipeline.record_outcomes`: every record the normalize loop or a replay counted, by outcome.
/// Counts start at the earliest record counted, which `GET /api/v0/pipeline/lag`'s
/// `counting_start` names.
fn record_outcomes() -> MetricDef {
    let [harness, stream, harness_version, record_kind] = record_dimensions();
    MetricDef {
        id: "pipeline.record_outcomes"
            .parse()
            .expect("a valid metric id"),
        description: "Every record scry received, once each, by what normalizing did with it: \
                      mapped, duplicate (every row it wrote was stored already), skipped by a \
                      named rule, unmapped (well-formed, and no rule covers it), malformed, or \
                      oversized, by its own time, to the hour. Its samples are counted rows, \
                      each one kind's records of one session, or of one raw block when they \
                      name none, in one hour, per outcome, not records."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([
            harness,
            stream,
            harness_version,
            record_kind,
            dimension(
                "outcome",
                "What normalizing did with the records: `mapped`, `duplicate`, `skipped`, \
                 `unmapped`, `malformed` or `oversized`.",
            ),
            dimension(
                "skip_rule",
                "The rule that skipped the records, such as `fork_copy`; null for any other \
                 outcome.",
            ),
        ]),
        source: outcome_records(&Outcome::ALL),
        values: Box::new([record_count_value("The count of records.")]),
    }
}

/// `pipeline.unmapped`: the well-formed records no rule maps or skips, which a seeded monitor
/// reads.
fn unmapped() -> MetricDef {
    outcome_metric(
        Outcome::Unmapped,
        "Well-formed records no normalizer maps and no rule skips, by their own time, to the hour: \
         raw keeps them, and the fields their kind's columns don't read are kept as extra fields.",
    )
}

/// `pipeline.malformed`: the records that don't parse, which a seeded monitor reads.
fn malformed() -> MetricDef {
    outcome_metric(
        Outcome::Malformed,
        "Records that don't parse, or whose kind can't be read, by their own time, to the hour: \
         raw keeps them, and no page shows them.",
    )
}

/// `pipeline.<outcome>`: the records of `outcome` alone, described by `description`.
fn outcome_metric(outcome: Outcome, description: &str) -> MetricDef {
    MetricDef {
        id: format!("pipeline.{}", outcome.as_str())
            .parse()
            .expect("a valid metric id"),
        description: description.into(),
        class: DataClass::Meta,
        dimensions: Box::new(record_dimensions()),
        source: outcome_records(&[outcome]),
        values: Box::new([record_count_value(&format!(
            "The count of {} records.",
            outcome.as_str()
        ))]),
    }
}

/// `pipeline.orphan_forks`: Claude Code forked sessions whose original scry never captured. A
/// fork's copied lines write only its session row, and the original's lines write the rest, so such
/// a fork is a known gap, not an error.
fn orphan_forks() -> MetricDef {
    let tenant_and_range = tenant_and_range_sql();
    MetricDef {
        id: "pipeline.orphan_forks".parse().expect("a valid metric id"),
        description: "Forked sessions whose original session scry never captured, by when the \
                      fork started: a known gap, since a fork's copied lines stand in for the \
                      original's and are kept only as the fork's session, not an error."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([harness_dimension()]),
        // A parent can start any time before its fork, so it is looked up by key, not by the
        // range; a join rather than `NOT IN`, so the plan shows that read.
        source: MetricSource::Sql(
            format!(
                "SELECT fork.tenant_id AS tenant_id, fork.ts AS ts, fork.event_id AS sample, \
                    nullIf({HARNESS_SQL}, '') AS harness \
                 FROM core_session AS fork \
                 LEFT ANTI JOIN (SELECT event_id FROM core_session \
                        WHERE {TENANT_SQL} AND event_id IN (\
                            SELECT parent_session_id FROM core_session \
                            WHERE {tenant_and_range} AND relation = 'fork')) AS original \
                    ON original.event_id = fork.parent_session_id \
                 WHERE {tenant_and_range} AND relation = 'fork' \
                 AND parent_session_id IS NOT NULL"
            )
            .into(),
        ),
        values: Box::new([MetricValue {
            name: "sessions".parse().expect("a plain identifier"),
            description: "The count of forked sessions with no original.".into(),
            unit: MetricUnit::Count,
            sql: "toFloat64(count())".into(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

/// `pipeline.calls_without_otel_facet`: model calls a transcript or rollout recorded that no
/// OTel record reached, so their OTel facts (duration, cost the harness reported, account) are
/// missing, such as for calls made before the harness's telemetry was on or while the agent was
/// down. Codex is counted per session and model, so a partial loss inside a session goes
/// uncounted.
fn calls_without_otel_facet() -> MetricDef {
    MetricDef {
        id: "pipeline.calls_without_otel_facet"
            .parse()
            .expect("a valid metric id"),
        description: "Model calls a harness's transcript or rollout recorded that none of its \
                      OTel records reached, by when the call started, so they lack their \
                      duration, reported cost and account: the harness's telemetry was off, or \
                      its records were lost on the way, such as while scry's agent was down. A \
                      Codex call counts only when its session has no Codex OTel record of its \
                      model, since no OTel record names its call: a partial loss inside a \
                      session that still has records of that model isn't counted."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([harness_dimension(), harness_version_dimension()]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, nullIf({HARNESS_SQL}, '') AS harness, \
                    nullIf(CAST(harness_version, 'String'), '') AS harness_version \
                 FROM {}",
                calls_without_otel_facet_sql()
            )
            .into(),
        ),
        values: Box::new([MetricValue {
            name: "calls".parse().expect("a plain identifier"),
            description: "The count of calls with no OTel facet.".into(),
            unit: MetricUnit::Count,
            sql: "toFloat64(count())".into(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

/// `pipeline.unlinked_rows`: rows that should be the child of an edge and have no current link of
/// its kind, such as a failed Claude Code attempt no `attempt_of` link reached. Some have no parent
/// to link to, such as an abandoned request's attempt or a flagged Codex span.
fn unlinked_rows() -> MetricDef {
    MetricDef {
        id: "pipeline.unlinked_rows".parse().expect("a valid metric id"),
        description: "Rows that should be the child of a link to a parent row and have no \
                      current link of that kind, by link kind and by when the row happened: a \
                      failed Claude Code attempt no call names, a Codex span or tier facet, a \
                      Codex inner command or wait with no tool call, a wait's end with no wait, a \
                      compaction's summary call, or a session with no root. Some have no parent to \
                      link to, such as an abandoned request's attempt or a flagged Codex span, and \
                      rows still waiting for their unit to settle count until the linker links \
                      them."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([dimension(
            "kind",
            "The link kind the row lacks, such as `attempt_of`.",
        )]),
        source: MetricSource::Sql(unlinked_rows_sql().into()),
        values: Box::new([MetricValue {
            name: "rows".parse().expect("a plain identifier"),
            description: "The count of rows with no current link.".into(),
            unit: MetricUnit::Count,
            sql: "toFloat64(count())".into(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

/// `pipeline.unresolved_tail_hashes`: the messages of Claude Code's request records that no stored
/// row resolves to a blob or a run of transcript lines, so the request inspector can't show them.
/// A change to how Claude Code hashes messages shows here as a count that stays above zero.
fn unresolved_tail_hashes() -> MetricDef {
    MetricDef {
        id: "pipeline.unresolved_tail_hashes"
            .parse()
            .expect("a valid metric id"),
        description: "The messages Claude Code's request records name by hash (`tail`) that no \
                      stored blob or run of transcript lines resolves, by reason and by when the \
                      request happened: `pending` while a turn of the session before the request \
                      waits for its run hashes, `over_bound` when a line before it passed the run \
                      hashes' read bound, and `not_found` otherwise, which a change to Claude \
                      Code's hash makes nonzero."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([dimension(
            "reason",
            "Why no stored row resolves the message: `pending`, `over_bound` or `not_found`.",
        )]),
        source: MetricSource::Sql(unresolved_tail_hashes_sql().into()),
        values: Box::new([MetricValue {
            name: "hashes".parse().expect("a plain identifier"),
            description: "The count of tail hashes no stored row resolves.".into(),
            unit: MetricUnit::Count,
            sql: "toFloat64(count())".into(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

/// `pipeline.unrecorded_requests`: the model calls of Claude Code's transcripts, where request
/// records attach, whose request Claude Code didn't record, by why. `no_record` is the request
/// read's (`GET …/calls/{call_id}/request`'s `not_recorded`): the call names no request record.
/// `fork` and `unexplained` split the read's `not_written`, a record the call names that its
/// session doesn't hold: `fork` in a forked session, `unexplained` in any other.
fn unrecorded_requests() -> MetricDef {
    let tenant_and_range = tenant_and_range_sql();
    MetricDef {
        id: "pipeline.unrecorded_requests"
            .parse()
            .expect("a valid metric id"),
        description: "Model calls of Claude Code's transcripts whose request Claude Code didn't \
                      record, by reason and by when the call started: `no_record` when the call \
                      names no request record, as from versions before Claude Code wrote them; \
                      `fork` when its session doesn't hold the record it names and is a fork, \
                      which Claude Code refuses to write; and `unexplained` when any other session \
                      doesn't, which no known cause explains. `fork` and `unexplained` split the \
                      request read's `not_written`."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([
            dimension(
                "reason",
                "Why Claude Code didn't record the request: `no_record`, `fork` or `unexplained`.",
            ),
            harness_version_dimension(),
        ]),
        // The records and forks are read by the calls' sessions, since either can lie outside
        // the range, and a record counts only in its own session, as the request read finds it;
        // a join rather than `NOT IN`, so the plan shows the records' read, and a call that names
        // no record matches none. A compaction's call, from the OTel stream, names none.
        source: MetricSource::Sql(
            format!(
                "WITH calls AS (SELECT tenant_id, event_id, ts, session_id, harness_version, \
                    claude_code_api_request_id FROM core_llm_call \
                    WHERE {tenant_and_range} AND stream = 'claude-code.transcript') \
                 SELECT call.tenant_id AS tenant_id, call.ts AS ts, call.event_id AS sample, \
                    toNullable(multiIf(call.claude_code_api_request_id IS NULL, 'no_record', \
                        call.session_id IN (SELECT event_id FROM core_session \
                            WHERE {TENANT_SQL} AND relation = 'fork' \
                            AND event_id IN (SELECT session_id FROM calls)), 'fork', \
                        'unexplained')) AS reason, \
                    nullIf(CAST(call.harness_version, 'String'), '') AS harness_version \
                 FROM calls AS call \
                 LEFT ANTI JOIN (SELECT session_id, event_id FROM core_claude_code_api_request \
                        WHERE {TENANT_SQL} AND session_id IN (SELECT session_id FROM calls)) \
                    AS recorded ON recorded.session_id = call.session_id \
                        AND recorded.event_id = call.claude_code_api_request_id"
            )
            .into(),
        ),
        values: Box::new([MetricValue {
            name: "calls".parse().expect("a plain identifier"),
            description: "The count of calls whose request Claude Code didn't record.".into(),
            unit: MetricUnit::Count,
            sql: "toFloat64(count())".into(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

/// `pipeline.raw_line_read_fallbacks`: each session of a turn whose raw lines the link loop read
/// again without their read-time window, because the lines the window read didn't stand for their
/// range. A clock set back on a capturing host shows here as `not_contiguous`.
fn raw_line_read_fallbacks() -> MetricDef {
    MetricDef {
        id: "pipeline.raw_line_read_fallbacks"
            .parse()
            .expect("a valid metric id"),
        description: "The sessions of turns whose transcript lines the link loop read again by \
                      their blocks alone, after the lines their read-time window returned \
                      didn't hold every line of their range, by reason and by when the turn's \
                      first line was written: `not_contiguous` when a byte of the file was \
                      missing, as a clock set back mid-file leaves, or a message's own record \
                      wasn't kept and the lines failed the byte check too, `length_unknown` when \
                      a line's record didn't tell its length (an oversized line, or one that \
                      isn't UTF-8), and `record_mismatch` when the record kept at a message's \
                      offset wasn't its own, as another host's line at the same path leaves. Each \
                      costs a read, never a line."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([dimension(
            "reason",
            "Why the window's lines didn't stand: `not_contiguous`, `length_unknown` or \
             `record_mismatch`.",
        )]),
        source: MetricSource::Sql(raw_line_read_fallbacks_sql().into()),
        values: Box::new([MetricValue {
            name: "reads".parse().expect("a plain identifier"),
            description: "The count of reads taken again without the window.".into(),
            unit: MetricUnit::Count,
            sql: "toFloat64(count())".into(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

/// `pipeline.compactions_without_otel_call`: Claude Code compactions whose summary call OTel
/// never recorded. A compaction's call writes nothing to the transcript, so OTel's `api_request`
/// of `query_source` `compact` is its only record; with OTel off or lost, the compaction's tokens
/// and cost are missing.
fn compactions_without_otel_call() -> MetricDef {
    // A transcript `compact_boundary` counts when its session has no OTel call after the session's
    // previous boundary and at or before this one. Only compaction calls write a Claude Code call
    // from OTel (the Claude Code OTel normalizer's `COMPACT` rule), and the session's earlier
    // boundaries and its calls are read by the session, since either can fall before the range.
    const BOUNDARIES: &str = "stream = 'claude-code.transcript'";
    let tenant_and_range = tenant_and_range_sql();
    let sessions = format!(
        "(SELECT session_id FROM core_compaction WHERE {tenant_and_range} AND {BOUNDARIES})"
    );
    MetricDef {
        id: "pipeline.compactions_without_otel_call"
            .parse()
            .expect("a valid metric id"),
        description: "Claude Code compactions with no OTel record of their summary call since the \
                      session's previous compaction, by when the compaction ended: OTel was off \
                      or its records were lost, so the calls' tokens and cost are missing. A \
                      lower bound, since one compaction can make several calls, and a compaction \
                      counts until its call's OTel record lands."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([harness_dimension(), harness_version_dimension()]),
        source: MetricSource::Sql(
            format!(
                "SELECT compaction.tenant_id AS tenant_id, compaction.ts AS ts, \
                    compaction.event_id AS sample, toNullable('claude-code') AS harness, \
                    nullIf(CAST(compaction.harness_version, 'String'), '') AS harness_version \
                 FROM (SELECT *, lagInFrame(ts, 1, toDateTime64(0, 9, 'UTC')) OVER (\
                        PARTITION BY session_id ORDER BY ts \
                        ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS previous_ts \
                    FROM (SELECT tenant_id, event_id, ts, session_id, harness_version \
                        FROM core_compaction WHERE {TENANT_SQL} AND {BOUNDARIES} \
                        AND session_id IN {sessions} AND ts < {RANGE_END_SQL})) AS compaction \
                 LEFT JOIN (SELECT session_id, groupArray(ts) AS call_times FROM core_llm_call \
                        WHERE {TENANT_SQL} AND stream = '{CLAUDE_CODE_OTEL}' \
                        AND session_id IN {sessions} GROUP BY session_id) AS calls \
                    ON calls.session_id = compaction.session_id \
                 WHERE compaction.ts >= {RANGE_START_SQL} AND NOT arrayExists(\
                    time -> time > compaction.previous_ts AND time <= compaction.ts, \
                    calls.call_times)"
            )
            .into(),
        ),
        values: Box::new([MetricValue {
            name: "compactions".parse().expect("a plain identifier"),
            description: "The count of compactions with no OTel call.".into(),
            unit: MetricUnit::Count,
            sql: "toFloat64(count())".into(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

/// A count of the flagged records, whose samples are every record of the kinds.
fn flagged_count_values(description: &str) -> Box<[MetricValue]> {
    Box::new([MetricValue {
        name: "records".parse().expect("a plain identifier"),
        description: description.into(),
        unit: MetricUnit::Count,
        sql: "toFloat64(countIf(is_flagged))".into(),
        is_additive: true,
        empty_bucket: EmptyBucket::Zero,
    }])
}

/// `pipeline.redacted_tool_details`: Claude Code `tool_result` records sent without
/// `tool_input`, which every result carries when `OTEL_LOG_TOOL_DETAILS` is on. Codex has no
/// such setting, so it has no series.
fn redacted_tool_details() -> MetricDef {
    MetricDef {
        id: "pipeline.redacted_tool_details"
            .parse()
            .expect("a valid metric id"),
        description: "Tool results a harness sent without the tool's details, because its \
                      setting for them is off (Claude Code's `OTEL_LOG_TOOL_DETAILS`), out of \
                      every tool result it sent, by their own time, to the hour."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([harness_dimension()]),
        source: flagged_records(SetupFlag::RedactedToolDetails),
        values: flagged_count_values("The count of tool results without the tool's details."),
    }
}

/// `pipeline.redacted_prompts`: prompt records whose text the harness redacted. Claude Code's
/// `user_prompt` with `prompt` `<REDACTED>` and a length other than 0 (`OTEL_LOG_USER_PROMPTS`
/// off; a dropped prompt is `<REDACTED>` with length 0 even with it on), and Codex's
/// `codex.user_prompt` with `prompt` `[REDACTED]` (`log_user_prompt` off, its default).
fn redacted_prompts() -> MetricDef {
    MetricDef {
        id: "pipeline.redacted_prompts"
            .parse()
            .expect("a valid metric id"),
        description: "Prompts a harness sent with their text redacted, because its setting for \
                      prompts is off (Claude Code's `OTEL_LOG_USER_PROMPTS`, Codex's \
                      `log_user_prompt`), out of every prompt it sent, by their own time, to the \
                      hour."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([harness_dimension()]),
        source: flagged_records(SetupFlag::RedactedPrompts),
        values: flagged_count_values("The count of prompts with their text redacted."),
    }
}

/// `pipeline.missing_request_bodies`: Claude Code's `api_request` records less its
/// `api_request_body` records, floored at 0. Each kind has its own batch time, so even a
/// session logging every body can show a deficit. Only requests count as samples.
fn missing_request_bodies() -> MetricDef {
    MetricDef {
        id: "pipeline.missing_request_bodies"
            .parse()
            .expect("a valid metric id"),
        description: "Claude Code requests less bodies, at least 0. Body starts and request \
                      completions can fall in different batches or time buckets even when \
                      every body was logged."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([harness_dimension()]),
        source: MetricSource::Sql(
            counted_records(
                &[
                    (CLAUDE_CODE_OTEL, "api_request"),
                    (CLAUDE_CODE_OTEL, "api_request_body"),
                ],
                &format!("if(record_kind = 'api_request', {RECORD_ID_SQL}, NULL)"),
                "record_kind = 'api_request_body' AS is_body",
            )
            .into(),
        ),
        values: Box::new([MetricValue {
            name: "missing".parse().expect("a plain identifier"),
            description: "The count of requests less the count of bodies, at least 0.".into(),
            unit: MetricUnit::Count,
            sql: "greatest(toFloat64(countIf(NOT is_body)) - countIf(is_body), 0)".into(),
            // Floored per bucket, so two buckets' values can exceed their union's.
            is_additive: false,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

/// Requests in sessions with no evidence of body logging.
fn requests_without_body_logging() -> MetricDef {
    // A body can precede the range even when its request ends inside it. Cover the hour
    // before the session's newest request, without extending a sustained outage by an hour.
    // A body batch can also straddle the cutoff. Without its first time, only multiple bodies in
    // the cutoff hour leave that uncertain. A missing session shares the empty key, distinct from
    // every 16-byte id.
    let sessions_with_bodies = format!(
        "SELECT ifNull(hex(session_id), '') FROM core_pipeline_range \
         WHERE {TENANT_SQL} AND ts >= {RANGE_START_SQL} - INTERVAL 1 HOUR \
           AND ts < {RANGE_END_SQL} + INTERVAL 1 HOUR \
           AND stream = '{CLAUDE_CODE_OTEL}' AND record_kind IN ('api_request', 'api_request_body') \
           AND (ts < {RANGE_END_SQL} OR (record_kind = 'api_request_body' \
                AND ifNull(first_ts < {RANGE_END_SQL}, \
                           toStartOfHour(ts) < {RANGE_END_SQL} AND {KIND_COUNT_SQL} > 1))) \
         GROUP BY session_id \
         HAVING maxIf(toNullable(ts), record_kind = 'api_request_body') \
             >= least({RANGE_START_SQL}, maxIf(ts, record_kind = 'api_request') - INTERVAL 1 HOUR)"
    );
    // A later completion can move the session's lookback past an earlier start.
    // Check starts before the range even for short calls. Allow a second of skew between the body
    // timestamp and the start inferred from OTel. An out-of-range duration must not wrap the lower
    // bound past another request's body.
    let tenant_and_range = tenant_and_range_sql();
    let earlier_bodies = format!(
        "WITH toInt128(1000000000) AS skew_ns, crossing_requests AS (\
             SELECT session_id, toUnixTimestamp64Nano(ts) - toInt128(duration_ms) * 1000000 AS start_ns \
             FROM core_llm_call_otel WHERE {tenant_and_range} AND stream = '{CLAUDE_CODE_OTEL}' \
               AND start_ns - skew_ns < toUnixTimestamp64Nano({RANGE_START_SQL})) \
         SELECT request.session_id FROM crossing_requests AS request \
         INNER JOIN (\
             SELECT session_id, ts, \
                    ifNull(first_ts, if({KIND_COUNT_SQL} > 1, toStartOfHour(ts), ts)) AS first_body \
             FROM core_pipeline_range WHERE {TENANT_SQL} AND ts < {RANGE_START_SQL} \
               AND ts >= (SELECT ifNull(fromUnixTimestamp64Nano(minOrNull(\
                   accurateCastOrNull(start_ns - skew_ns, 'Int64')), 'UTC'), \
                   {RANGE_START_SQL}) FROM crossing_requests) \
               AND stream = '{CLAUDE_CODE_OTEL}' AND record_kind = 'api_request_body' \
               AND session_id IN (SELECT session_id FROM crossing_requests)\
         ) AS body ON body.session_id = request.session_id \
         WHERE request.start_ns BETWEEN toUnixTimestamp64Nano(body.first_body) - skew_ns \
                                    AND toUnixTimestamp64Nano(body.ts) + skew_ns"
    );
    MetricDef {
        id: "pipeline.requests_without_body_logging"
            .parse()
            .expect("a valid metric id"),
        description: "Claude Code requests from sessions with no body records in the query \
                      range, the hour before the session's latest request or near a request \
                      start inferred from its reported duration. An older batch \
                      that could span the cutoff prevents a warning. Counts without a session \
                      share one group."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([harness_dimension()]),
        source: MetricSource::Sql(
            counted_records(
                &[(CLAUDE_CODE_OTEL, "api_request")],
                RECORD_ID_SQL,
                &format!(
                    "ifNull(hex(session_id), '') IN ({sessions_with_bodies}) \
                     OR ifNull(session_id IN ({earlier_bodies}), false) AS has_body"
                ),
            )
            .into(),
        ),
        values: Box::new([MetricValue {
            name: "requests".parse().expect("a plain identifier"),
            description: "Requests in sessions with no body logging observed.".into(),
            unit: MetricUnit::Count,
            sql: "toFloat64(countIf(NOT has_body))".into(),
            is_additive: false,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

/// The host that reported a point of scry's own metrics.
fn host_dimension() -> Dimension {
    dimension(
        "host",
        "The scry host whose agent, collector or server reported the point; null where none was \
         named.",
    )
}

/// The columns of a point of one of scry's own metrics that [`points`] outputs, in its order.
const POINT_COLUMNS: &str = "tenant_id, ts, event_id, host, metric_attributes, series_start, value";

/// The metrics a read of scry's own points takes them from.
#[derive(Clone, Copy)]
enum PointMetrics<'a> {
    /// One metric, so a point needn't name it.
    One(&'a str),
    /// Any of these, so each point names its `metric`.
    AnyOf(&'a [&'a str]),
}

/// The tenant's points of `metrics` in `core_scry_metric` that `condition` keeps, as
/// [`POINT_COLUMNS`], with `metric` after `host` for [`PointMetrics::AnyOf`].
fn points(metrics: PointMetrics<'_>, condition: &str) -> String {
    let (metric_column, metric_filter) = match metrics {
        PointMetrics::One(metric) => (String::new(), format!("metric = '{metric}'")),
        PointMetrics::AnyOf(metrics) => {
            let quoted: Vec<String> = metrics.iter().map(|metric| format!("'{metric}'")).collect();
            (
                "metric, ".to_owned(),
                format!("metric IN ({})", quoted.join(", ")),
            )
        }
    };
    format!(
        "SELECT tenant_id, ts, event_id, nullIf(CAST(host, 'String'), '') AS host, {metric_column}\
            metric_attributes, series_start, value \
         FROM core_scry_metric WHERE {TENANT_SQL} AND {metric_filter} AND {condition}"
    )
}

/// The points of `metrics` over the range, as [`points`] reads them.
fn points_in_range(metrics: PointMetrics<'_>) -> String {
    points(metrics, &ts_in_range_sql())
}

/// Which of a gauge's readings is its worst.
#[derive(Clone, Copy)]
enum WorstReading {
    /// The least, as of free space.
    Least,
    /// The most, as of a queue's size.
    Most,
}

impl WorstReading {
    /// The SQL aggregate that picks it out of a bucket's points.
    const fn aggregate_sql(self) -> &'static str {
        match self {
            Self::Least => "min",
            Self::Most => "max",
        }
    }
}

/// Which of a bucket's points a reading value reads.
#[derive(Clone, Copy)]
enum ReadPoints<'a> {
    /// Every point.
    All,
    /// The points the SQL condition keeps; the value is null where it keeps none.
    Matching(&'a str),
}

/// A gauge's `worst` reading of the bucket's `read` points, a reading that never adds across
/// hosts or buckets.
fn reading_value(
    name: &str,
    description: &str,
    unit: MetricUnit,
    worst: WorstReading,
    read: ReadPoints<'_>,
) -> MetricValue {
    let aggregate = worst.aggregate_sql();
    let sql = match read {
        ReadPoints::All => format!("toNullable({aggregate}(value))"),
        ReadPoints::Matching(condition) => format!("{aggregate}IfOrNull(value, {condition})"),
    };
    MetricValue {
        name: name.parse().expect("a plain identifier"),
        description: description.into(),
        unit,
        sql: sql.into(),
        is_additive: false,
        empty_bucket: EmptyBucket::Gap,
    }
}

/// A metric of the free space an agent reads on one of its disks every 30 s while that disk's
/// guard is on, reported as the gauge `gauge`.
fn disk_free_bytes(id: &str, gauge: &str, description: &str) -> MetricDef {
    MetricDef {
        id: id.parse().expect("a valid metric id"),
        description: description.into(),
        class: DataClass::Meta,
        dimensions: Box::new([host_dimension()]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, value FROM ({})",
                points_in_range(PointMetrics::One(gauge))
            )
            .into(),
        ),
        values: Box::new([reading_value(
            "free_bytes",
            "The least free space read.",
            MetricUnit::Bytes,
            WorstReading::Least,
            ReadPoints::All,
        )]),
    }
}

/// `pipeline.agent_state_disk_free_bytes`: the free space on the disk of each agent's state
/// folder and spool. Below 1 GiB the agent spools no telemetry request, and below 64 MiB no hook
/// record; one it can't spool is lost.
fn agent_state_disk_free_bytes() -> MetricDef {
    disk_free_bytes(
        "pipeline.agent_state_disk_free_bytes",
        scry_pipeline::envelope::AGENT_STATE_DISK_FREE_BYTES,
        "The bytes free on the disk of an agent's state folder and spool, the least its agent \
         read in the bucket. Below 1 GiB the agent spools no telemetry request, and below 64 MiB \
         no hook record; one it can't spool is lost.",
    )
}

/// `pipeline.data_disk_free_bytes`: the free space on the data disk, which holds the collector's
/// queue and ClickHouse's data. Below 1 GiB the agent stops forwarding and refuses passthrough
/// records; its own report still arrives.
fn data_disk_free_bytes() -> MetricDef {
    disk_free_bytes(
        "pipeline.data_disk_free_bytes",
        scry_pipeline::envelope::AGENT_DATA_DISK_FREE_BYTES,
        "The bytes free on the data disk, which holds the collector's queue and ClickHouse's \
         data, the least an agent read in the bucket. Below 1 GiB the agent stops forwarding \
         records and refuses the ones harnesses send it.",
    )
}

/// The points of the cumulative sum `metric` in range, and each series' last point before it,
/// as [`POINT_COLUMNS`] with `records`, a point's count less its series' previous point's, and
/// `is_in_range`, false on the earlier points, which the caller filters out. A series is one run
/// of the emitter and one value of its attribute `attribute`, if the sum has one: a restart
/// starts a new series at 0, so it never reads as a count.
fn count_deltas(metric: &str, attribute: Option<&str>) -> String {
    let series = attribute.map_or_else(
        || "host, series_start".to_owned(),
        |attribute| format!("host, metric_attributes['{attribute}'], series_start"),
    );
    // The first point of a series in range takes its previous point from before the range, which
    // can be any time since the series started, so only each series' last point there is kept.
    let before_range = points(
        PointMetrics::One(metric),
        &format!(
            "ts < {RANGE_START_SQL} AND ts >= (SELECT min(series_start) FROM core_scry_metric \
                WHERE {} AND metric = '{metric}')",
            tenant_and_range_sql()
        ),
    );
    let earlier = format!(
        "SELECT tenant_id, last.1 AS ts, last.2 AS event_id, host, last.3 AS metric_attributes, \
            series_start, last.4 AS value \
         FROM (SELECT tenant_id, host, series_start, \
                argMax((ts, event_id, metric_attributes, value), ts) AS last \
            FROM ({before_range}) GROUP BY tenant_id, {series})"
    );
    format!(
        "SELECT *, value - lagInFrame(value, 1, 0) OVER (\
                PARTITION BY {series} \
                ORDER BY ts ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS records \
            FROM (SELECT {POINT_COLUMNS}, true AS is_in_range FROM ({in_range}) \
                UNION ALL \
                SELECT {POINT_COLUMNS}, false AS is_in_range FROM ({earlier}))",
        in_range = points_in_range(PointMetrics::One(metric)),
    )
}

/// A count's value: the records its points added.
fn records_value(description: &str) -> MetricValue {
    MetricValue {
        name: "records".parse().expect("a plain identifier"),
        description: description.into(),
        unit: MetricUnit::Count,
        sql: "toFloat64(sum(records))".into(),
        is_additive: true,
        empty_bucket: EmptyBucket::Zero,
    }
}

/// `pipeline.agent_dropped_records`: the records an agent or `scry hook` dropped before they
/// reached the collector, by reason, from the agent's cumulative count since it started.
fn agent_dropped_records() -> MetricDef {
    use scry_pipeline::envelope::{AGENT_DROP_REASON, AGENT_DROPPED_RECORDS};
    MetricDef {
        id: "pipeline.agent_dropped_records"
            .parse()
            .expect("a valid metric id"),
        description: "Records an agent or `scry hook` dropped before they reached the collector, \
                      so they are lost, by when the agent reported them: its state disk was full \
                      (`state_disk_full`), a spool write failed (`spool_write_failed`), a spool \
                      file didn't parse (`spool_unreadable`), a hook came for a harness with no \
                      hook stream (`no_hook_stream`), or a hook payload was over 16 MiB \
                      (`too_large`)."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([
            dimension(
                "reason",
                "Why the records were dropped, such as `state_disk_full`.",
            ),
            host_dimension(),
        ]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    nullIf(metric_attributes['{AGENT_DROP_REASON}'], '') AS reason, records \
                 FROM ({}) WHERE is_in_range",
                count_deltas(AGENT_DROPPED_RECORDS, Some(AGENT_DROP_REASON))
            )
            .into(),
        ),
        values: Box::new([records_value("The count of records dropped.")]),
    }
}

/// `pipeline.agent_held_records`: the captured records the collector refused for good, which an
/// agent holds until it restarts, from the agent's cumulative count since it started.
fn agent_held_records() -> MetricDef {
    use scry_pipeline::envelope::AGENT_HELD_RECORDS;
    MetricDef {
        id: "pipeline.agent_held_records"
            .parse()
            .expect("a valid metric id"),
        description: "Captured records the collector refused for good, by when the agent \
                      reported them. The agent holds each where it keeps it, a hook or live \
                      record in its spool file and a database record behind its stream's \
                      cursor, and sends it again when it restarts, so a record refused on every \
                      start counts once per start."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([host_dimension()]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, records \
                 FROM ({}) WHERE is_in_range",
                count_deltas(AGENT_HELD_RECORDS, None)
            )
            .into(),
        ),
        values: Box::new([records_value("The count of records held.")]),
    }
}

/// The sanitizer rule a secret value counts under.
fn rule_dimension() -> Dimension {
    dimension(
        "rule",
        "The sanitizer rule that matched, such as `generic-api-key`.",
    )
}

/// A count of secret values: the values its points added.
fn values_value(description: &str) -> MetricValue {
    MetricValue {
        name: "values".parse().expect("a plain identifier"),
        ..records_value(description)
    }
}

/// A count of the secret values an agent counted in the cumulative sum `metric`, by rule.
fn agent_values(id: &str, metric: &str, description: &str, value_description: &str) -> MetricDef {
    use scry_pipeline::envelope::AGENT_RULE;
    MetricDef {
        id: id.parse().expect("a valid metric id"),
        description: description.into(),
        class: DataClass::Meta,
        dimensions: Box::new([rule_dimension(), host_dimension()]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    nullIf(metric_attributes['{AGENT_RULE}'], '') AS rule, records \
                 FROM ({}) WHERE is_in_range",
                count_deltas(metric, Some(AGENT_RULE))
            )
            .into(),
        ),
        values: Box::new([values_value(value_description)]),
    }
}

/// `pipeline.agent_tagged_values`: the secret values an agent tagged, by rule, from its
/// cumulative count since it started.
fn agent_tagged_values() -> MetricDef {
    agent_values(
        "pipeline.agent_tagged_values",
        scry_pipeline::envelope::AGENT_TAGGED_VALUES,
        "Secret values an agent tagged, one per match, by the rule that matched and by when the \
         agent reported them. A rule with far more tags than distinct values \
         (`pipeline.agent_distinct_tagged_values`) tags one value again and again. One that isn't \
         secret can go in `agent.ignored_secrets`. A secret in a process's resource, such as its \
         command line or `OTEL_RESOURCE_ATTRIBUTES`, counts on every export: remove it there, \
         don't ignore it.",
        "The count of values tagged.",
    )
}

/// `pipeline.agent_distinct_tagged_values`: the distinct secret values an agent tagged since it
/// started, by rule, told apart by secret fingerprint.
fn agent_distinct_tagged_values() -> MetricDef {
    use scry_pipeline::envelope::{AGENT_DISTINCT_TAGGED_VALUES, AGENT_RULE};
    MetricDef {
        id: "pipeline.agent_distinct_tagged_values"
            .parse()
            .expect("a valid metric id"),
        description: "Distinct secret values an agent tagged since it started, by the rule that \
                      matched, the most it had reached in the bucket. An agent counts afresh \
                      when it restarts, and two hosts' counts can hold the same value, so the \
                      counts don't add up."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([rule_dimension(), host_dimension()]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    nullIf(metric_attributes['{AGENT_RULE}'], '') AS rule, value FROM ({})",
                points_in_range(PointMetrics::One(AGENT_DISTINCT_TAGGED_VALUES))
            )
            .into(),
        ),
        values: Box::new([reading_value(
            "values",
            "The most distinct values counted.",
            MetricUnit::Count,
            WorstReading::Most,
            ReadPoints::All,
        )]),
    }
}

/// `pipeline.agent_suppressed_values`: the matches an agent didn't tag because config ignores
/// their value, by rule, from its cumulative count since it started.
fn agent_suppressed_values() -> MetricDef {
    agent_values(
        "pipeline.agent_suppressed_values",
        scry_pipeline::envelope::AGENT_SUPPRESSED_VALUES,
        "Matches an agent didn't tag because `agent.ignored_secrets` names their value as not \
         secret, by the rule that matched and by when the agent reported them.",
        "The count of values suppressed.",
    )
}

/// `pipeline.agent_refusals`: the passthrough records an agent refused while the data disk was
/// low, by signal, from the agent's cumulative count since it started.
fn agent_refusals() -> MetricDef {
    use scry_pipeline::envelope::{AGENT_REFUSED_RECORDS, AGENT_SIGNAL};
    MetricDef {
        id: "pipeline.agent_refusals"
            .parse()
            .expect("a valid metric id"),
        description: "Records an agent refused because the data disk had under 1 GiB free, by \
                      when the agent reported them. The harness's exporter was told to retry, \
                      so it may send them again, and a record refused twice counts twice; one it \
                      gave up on is lost."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([
            dimension(
                "signal",
                "The records' OTLP signal: `logs`, `traces` or `metrics`.",
            ),
            host_dimension(),
        ]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    nullIf(metric_attributes['{AGENT_SIGNAL}'], '') AS signal, records \
                 FROM ({}) WHERE is_in_range",
                count_deltas(AGENT_REFUSED_RECORDS, Some(AGENT_SIGNAL))
            )
            .into(),
        ),
        values: Box::new([records_value("The count of records refused.")]),
    }
}

/// `pipeline.collector_queue_size`: the batches waiting in the collector's export queues, one per
/// signal, each holding at most 1,000. A full queue blocks the collector, which then refuses
/// records.
fn collector_queue_size() -> MetricDef {
    use scry_pipeline::envelope::{COLLECTOR_DATA_TYPE, COLLECTOR_QUEUE_SIZE};
    MetricDef {
        id: "pipeline.collector_queue_size"
            .parse()
            .expect("a valid metric id"),
        description: "The batches waiting in the collector's export queue to ClickHouse, the most \
                      it reported in the bucket. Each signal's queue holds 1,000; a full one \
                      blocks the collector, which then refuses records."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([
            dimension(
                "data_type",
                "The signal whose queue it is: `logs`, `traces` or `metrics`.",
            ),
            host_dimension(),
        ]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    nullIf(metric_attributes['{COLLECTOR_DATA_TYPE}'], '') AS data_type, value \
                 FROM ({})",
                points_in_range(PointMetrics::One(COLLECTOR_QUEUE_SIZE))
            )
            .into(),
        ),
        values: Box::new([reading_value(
            "batches",
            "The most batches waiting.",
            MetricUnit::Count,
            WorstReading::Most,
            ReadPoints::All,
        )]),
    }
}

/// `pipeline.loop_failures`: each pipeline loop's passes that failed in a row, from the
/// server's report every 30 s of the loops that fail; no row while none does.
fn loop_failures() -> MetricDef {
    use scry_pipeline::envelope::{SERVER_LOOP, SERVER_LOOP_FAILED_PASSES};
    MetricDef {
        id: "pipeline.loop_failures".parse().expect("a valid metric id"),
        description: "The passes of a scan's or link cursor's loop, a linker's settle loop \
                      or the replay runner that failed in a row, the most the server reported \
                      in the bucket. The server reports only the loops whose latest pass \
                      failed. A failing loop's work waits."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([
            dimension(
                "loop",
                "The loop: a cursor's consumer, version, table and pass, such as \
                 `claude-code.otel v3 raw_otel_logs live` (a harness's scan has no version, \
                 as `claude-code/scan raw_otel_logs live`), a linker's settle loop, such as \
                 `codex.tier v1 settle`, or `replay`.",
            ),
            host_dimension(),
        ]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    nullIf(metric_attributes['{SERVER_LOOP}'], '') AS loop, value \
                 FROM ({})",
                points_in_range(PointMetrics::One(SERVER_LOOP_FAILED_PASSES))
            )
            .into(),
        ),
        values: Box::new([reading_value(
            "passes",
            "The most failed passes in a row.",
            MetricUnit::Count,
            WorstReading::Most,
            ReadPoints::All,
        )]),
    }
}

/// Records of each report of the server's that read both the gauge `used` and its cap, the gauge
/// `limit`, with the share of the cap used as each one's value.
fn cap_shares(used: &str, limit: &str) -> MetricSource {
    // One report's two points share their host and time.
    let reports = format!(
        "SELECT tenant_id, ts, any(event_id) AS event_id, host, \
            maxIf(value, metric = '{used}') / maxIf(value, metric = '{limit}') AS value \
         FROM (SELECT tenant_id, ts, event_id, nullIf(CAST(host, 'String'), '') AS host, metric, \
                value \
            FROM core_scry_metric \
            WHERE {TENANT_SQL} AND metric IN ('{used}', '{limit}') AND {in_range}) \
         GROUP BY tenant_id, host, ts HAVING countIf(metric = '{limit}') > 0",
        in_range = ts_in_range_sql(),
    );
    MetricSource::Sql(
        format!("SELECT tenant_id, ts, event_id AS sample, host, value FROM ({reports})").into(),
    )
}

/// `pipeline.clickhouse_memory_share`: the share of its memory cap ClickHouse used, from the
/// server's report every 30 s of the bytes in use and the cap; none while ClickHouse sets no cap.
fn clickhouse_memory_share() -> MetricDef {
    use scry_pipeline::envelope::{
        SERVER_CLICKHOUSE_MEMORY_BYTES as USED, SERVER_CLICKHOUSE_MEMORY_LIMIT_BYTES as LIMIT,
    };
    MetricDef {
        id: "pipeline.clickhouse_memory_share"
            .parse()
            .expect("a valid metric id"),
        description: "The share of its memory cap ClickHouse used, the most the server read in \
                      the bucket: the larger of the memory it tracks and its resident memory, \
                      over `max_server_memory_usage`. Near 1, ClickHouse refuses inserts and \
                      queries."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([host_dimension()]),
        source: cap_shares(USED, LIMIT),
        values: Box::new([reading_value(
            "share",
            "The largest share of the cap used.",
            MetricUnit::Ratio,
            WorstReading::Most,
            ReadPoints::All,
        )]),
    }
}

/// `pipeline.clickhouse_patch_share`: the most of its patch-part cap that any one table used, from
/// the server's report every 30 s of that table's patch bytes and the cap; none while ClickHouse
/// sets no cap.
fn clickhouse_patch_share() -> MetricDef {
    use scry_pipeline::envelope::{
        SERVER_CLICKHOUSE_PATCH_BYTES_MAX as USED, SERVER_CLICKHOUSE_PATCH_LIMIT_BYTES as LIMIT,
    };
    MetricDef {
        id: "pipeline.clickhouse_patch_share"
            .parse()
            .expect("a valid metric id"),
        description: "The most of its patch-part cap that any one table of scry's database used, \
                      the most the server read in the bucket: the table's patch parts' \
                      uncompressed bytes over `max_uncompressed_bytes_in_patches`. At 1, \
                      ClickHouse refuses the lightweight deletes that store each session's \
                      steps and call lines anew."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([host_dimension()]),
        source: cap_shares(USED, LIMIT),
        values: Box::new([reading_value(
            "share",
            "The largest share of the cap used.",
            MetricUnit::Ratio,
            WorstReading::Most,
            ReadPoints::All,
        )]),
    }
}

/// The part of scry a point of the server's report is of.
fn part_dimension() -> Dimension {
    dimension(
        "part",
        "The part of scry: `scry` (the agent and the server, one process), `collector`, \
         `clickhouse` or `postgres`.",
    )
}

/// `pipeline.part_cpu`: the CPU each part of scry used, from the server's report every 30 s of
/// the cores each used since the report before.
fn part_cpu() -> MetricDef {
    use scry_pipeline::envelope::{SERVER_PART, SERVER_PART_CPU_CORES};
    MetricDef {
        id: "pipeline.part_cpu".parse().expect("a valid metric id"),
        description: "The CPU a part of scry used, in cores, the mean of the server's readings in \
                      the bucket: each is the cores the part used over the 30 s since the reading \
                      before, so 0.25 is a quarter of one core."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([part_dimension(), host_dimension()]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    nullIf(metric_attributes['{SERVER_PART}'], '') AS part, value \
                 FROM ({})",
                points_in_range(PointMetrics::One(SERVER_PART_CPU_CORES))
            )
            .into(),
        ),
        values: Box::new([MetricValue {
            name: "cores".parse().expect("a plain identifier"),
            description: "The mean cores used; 1 is one core.".into(),
            unit: MetricUnit::Ratio,
            sql: "toNullable(avg(value))".into(),
            is_additive: false,
            empty_bucket: EmptyBucket::Gap,
        }]),
    }
}

/// `pipeline.part_memory`: the memory each part of scry used and its limit, from the server's
/// report every 30 s.
fn part_memory() -> MetricDef {
    use scry_pipeline::envelope::{
        SERVER_PART, SERVER_PART_MEMORY_BYTES as USED, SERVER_PART_MEMORY_LIMIT_BYTES as LIMIT,
    };
    MetricDef {
        id: "pipeline.part_memory".parse().expect("a valid metric id"),
        description: "The memory a part of scry used, the most the server read in the bucket, and \
                      its container's limit: scry's resident set, or a container's memory less \
                      its inactive file cache, as `docker stats` counts it."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([part_dimension(), host_dimension()]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    nullIf(metric_attributes['{SERVER_PART}'], '') AS part, \
                    metric = '{LIMIT}' AS is_limit, value \
                 FROM ({})",
                points_in_range(PointMetrics::AnyOf(&[USED, LIMIT]))
            )
            .into(),
        ),
        values: Box::new([
            reading_value(
                "bytes",
                "The most memory used.",
                MetricUnit::Bytes,
                WorstReading::Most,
                ReadPoints::Matching("NOT is_limit"),
            ),
            reading_value(
                "limit_bytes",
                "The most memory limit read; null for scry, or for a container without a limit.",
                MetricUnit::Bytes,
                WorstReading::Most,
                ReadPoints::Matching("is_limit"),
            ),
        ]),
    }
}

/// `pipeline.part_unread`: the server's reports that couldn't read a part of scry, by why.
fn part_unread() -> MetricDef {
    use scry_pipeline::envelope::{SERVER_PART, SERVER_PART_UNREAD, SERVER_UNREAD_REASON};
    MetricDef {
        id: "pipeline.part_unread".parse().expect("a valid metric id"),
        description: "The server's reports, one every 30 s, that couldn't read a part of scry's \
                      CPU and memory, by why: its container has no cgroup v2 folder (`no_cgroup`), \
                      one of its files failed to read or parse (`unreadable`), or `scry up` found \
                      no container of it (`not_running`)."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([
            part_dimension(),
            dimension("reason", "Why the part went unread, such as `no_cgroup`."),
            host_dimension(),
        ]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    nullIf(metric_attributes['{SERVER_PART}'], '') AS part, \
                    nullIf(metric_attributes['{SERVER_UNREAD_REASON}'], '') AS reason \
                 FROM ({})",
                points_in_range(PointMetrics::One(SERVER_PART_UNREAD))
            )
            .into(),
        ),
        values: Box::new([MetricValue {
            name: "reports".parse().expect("a plain identifier"),
            description: "The count of reports that couldn't read the part.".into(),
            unit: MetricUnit::Count,
            sql: "toFloat64(count())".into(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        }]),
    }
}

/// `pipeline.store_disk`: the bytes each store takes on disk, ClickHouse's by layer, from the
/// server's report every 30 s.
fn store_disk() -> MetricDef {
    use scry_pipeline::envelope::{
        SERVER_CLICKHOUSE_DISK_BYTES as CLICKHOUSE, SERVER_LAYER, SERVER_POSTGRES_BYTES as POSTGRES,
    };
    MetricDef {
        id: "pipeline.store_disk".parse().expect("a valid metric id"),
        description: "The bytes a store of scry's takes on disk, the most the server read in the \
                      bucket: ClickHouse's active data parts in scry's database by layer, and \
                      Postgres's database."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([
            dimension("store", "The store: `clickhouse` or `postgres`."),
            dimension(
                "layer",
                "ClickHouse's layer: `raw` (`raw_*` tables), `core` (`core_*` but content), \
                 `content` (`core_content_*`) or `other`; null for Postgres.",
            ),
            host_dimension(),
        ]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    CAST(if(metric = '{POSTGRES}', 'postgres', 'clickhouse') AS Nullable(String)) \
                        AS store, \
                    nullIf(metric_attributes['{SERVER_LAYER}'], '') AS layer, value \
                 FROM ({})",
                points_in_range(PointMetrics::AnyOf(&[CLICKHOUSE, POSTGRES]))
            )
            .into(),
        ),
        values: Box::new([reading_value(
            "bytes",
            "The most bytes on disk.",
            MetricUnit::Bytes,
            WorstReading::Most,
            ReadPoints::All,
        )]),
    }
}

/// `pipeline.clickhouse_parts`: ClickHouse's active data parts and running merges in scry's
/// database, from the server's report every 30 s.
fn clickhouse_parts() -> MetricDef {
    use scry_pipeline::envelope::{
        SERVER_CLICKHOUSE_MERGES as MERGES, SERVER_CLICKHOUSE_PARTS as PARTS,
    };
    MetricDef {
        id: "pipeline.clickhouse_parts"
            .parse()
            .expect("a valid metric id"),
        description: "ClickHouse's active data parts in scry's database and the merges running \
                      there, the most the server read in the bucket. Data parts that pile up \
                      faster than merges join them slow reads, and ClickHouse refuses inserts \
                      past its limit."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([host_dimension()]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, metric = '{MERGES}' AS is_merges, \
                    value \
                 FROM ({})",
                points_in_range(PointMetrics::AnyOf(&[PARTS, MERGES]))
            )
            .into(),
        ),
        values: Box::new([
            reading_value(
                "parts",
                "The most active data parts.",
                MetricUnit::Count,
                WorstReading::Most,
                ReadPoints::Matching("NOT is_merges"),
            ),
            reading_value(
                "merges",
                "The most merges running.",
                MetricUnit::Count,
                WorstReading::Most,
                ReadPoints::Matching("is_merges"),
            ),
        ]),
    }
}

/// `pipeline.postgres_pool`: the server's Postgres pool's open connections against its maximum,
/// from its report every 30 s.
fn postgres_pool() -> MetricDef {
    use scry_pipeline::envelope::{
        SERVER_POSTGRES_POOL_CONNECTIONS as CONNECTIONS, SERVER_POSTGRES_POOL_MAX as MAX,
    };
    MetricDef {
        id: "pipeline.postgres_pool".parse().expect("a valid metric id"),
        description: "The connections the server's Postgres pool held open and the most it opens, \
                      the most the server read in the bucket. A pool at its maximum makes a loop \
                      wait for another's connection."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([host_dimension()]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, metric = '{MAX}' AS is_max, value \
                 FROM ({})",
                points_in_range(PointMetrics::AnyOf(&[CONNECTIONS, MAX]))
            )
            .into(),
        ),
        values: Box::new([
            reading_value(
                "connections",
                "The most connections open.",
                MetricUnit::Count,
                WorstReading::Most,
                ReadPoints::Matching("NOT is_max"),
            ),
            reading_value(
                "max",
                "The pool's most connections.",
                MetricUnit::Count,
                WorstReading::Most,
                ReadPoints::Matching("is_max"),
            ),
        ]),
    }
}

/// `pipeline.collector_export_failures`: the records the collector failed to export to ClickHouse,
/// by signal, from its cumulative counts of each signal's failures since it started.
fn collector_export_failures() -> MetricDef {
    use scry_pipeline::envelope::{
        COLLECTOR_EXPORTER, COLLECTOR_SEND_FAILED_LOG_RECORDS, COLLECTOR_SEND_FAILED_METRIC_POINTS,
        COLLECTOR_SEND_FAILED_SPANS,
    };
    // The collector counts each signal's failures in a sum of its own.
    let records = [
        ("logs", COLLECTOR_SEND_FAILED_LOG_RECORDS),
        ("metrics", COLLECTOR_SEND_FAILED_METRIC_POINTS),
        ("spans", COLLECTOR_SEND_FAILED_SPANS),
    ]
    .map(|(signal, sum)| {
        format!(
            "SELECT tenant_id, ts, event_id AS sample, host, \
                CAST('{signal}' AS Nullable(String)) AS signal, records \
             FROM ({}) WHERE is_in_range",
            count_deltas(sum, Some(COLLECTOR_EXPORTER))
        )
    })
    .join(" UNION ALL ");
    MetricDef {
        id: "pipeline.collector_export_failures"
            .parse()
            .expect("a valid metric id"),
        description: "Records the collector's exporters failed to send to ClickHouse, by signal, \
                      by when the collector reported them."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([
            dimension(
                "signal",
                "The records' signal: `logs`, `metrics` or `spans`.",
            ),
            host_dimension(),
        ]),
        source: MetricSource::Sql(records.into()),
        values: Box::new([records_value("The count of records that failed to export.")]),
    }
}

/// `pipeline.ingest_lag`: how long records took from their own time to a raw table, by stream
/// and table, from the server's report every 30 s of the rows inserted since its report before.
fn ingest_lag() -> MetricDef {
    use scry_pipeline::envelope::{
        SERVER_INGEST_LAG_P50_MS as P50, SERVER_INGEST_LAG_P95_MS as P95,
        SERVER_INGEST_RECORDS as RECORDS, SERVER_INGEST_STREAM, SERVER_INGEST_TABLE,
    };
    MetricDef {
        id: "pipeline.ingest_lag".parse().expect("a valid metric id"),
        description: "How long records took to reach raw: each row's insert time less its \
                      record's time, a span's end or any other record's own time. A record an \
                      agent reads from a file, hook or database has the time it was read; an OTLP \
                      record has the harness's. The server reads the rows inserted every 30 s and \
                      reports their median and 95th percentile; a bucket holds the most of any \
                      report, and the records behind them."
            .into(),
        class: DataClass::Meta,
        dimensions: Box::new([
            dimension("stream", "The stream the records came on."),
            dimension(
                "table",
                "The raw table the records went to, such as `raw_otel_logs`.",
            ),
            host_dimension(),
        ]),
        source: MetricSource::Sql(
            format!(
                "SELECT tenant_id, ts, event_id AS sample, host, \
                    nullIf(metric_attributes['{SERVER_INGEST_STREAM}'], '') AS stream, \
                    nullIf(metric_attributes['{SERVER_INGEST_TABLE}'], '') AS table, metric, \
                    value, if(metric = '{RECORDS}', value, 0) AS records \
                 FROM ({})",
                points_in_range(PointMetrics::AnyOf(&[P50, P95, RECORDS]))
            )
            .into(),
        ),
        values: Box::new([
            reading_value(
                "p50_ms",
                "The most median lag of a report.",
                MetricUnit::Milliseconds,
                WorstReading::Most,
                ReadPoints::Matching(&format!("metric = '{P50}'")),
            ),
            reading_value(
                "p95_ms",
                "The most 95th percentile lag of a report.",
                MetricUnit::Milliseconds,
                WorstReading::Most,
                ReadPoints::Matching(&format!("metric = '{P95}'")),
            ),
            records_value("The count of records the reports read."),
        ]),
    }
}

#[cfg(test)]
mod tests {
    use scry_query::test_util::snapshot_queries;

    use super::*;

    #[test]
    fn every_metric_keeps_the_rules_of_a_definition() {
        for def in metrics() {
            assert_eq!(def.check(), Ok(()), "{}", def.id);
        }
    }

    #[test]
    fn every_metric_compiles_to_parameterized_sql() {
        for def in metrics() {
            for (name, query) in snapshot_queries(&def) {
                let snapshot = format!("{}_{name}", def.id);
                insta::assert_debug_snapshot!(snapshot, def.compile(&query));
            }
        }
    }
}
