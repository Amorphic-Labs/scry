//! The latency feature: model-call duration, time to first token, throughput, attempts, coverage,
//! slow calls, errors, and turn duration. Its metric definitions live here; the server's
//! `features.rs` collects them.
//!
//! Every metric reads a records view: core's `llm_calls`, which offers each call's stored latency
//! facts, the feature's `turn_latencies` (`migrations/20261228105810_records_views.sql`), or core's
//! `errors`. A percentile is computed over its group's own records, never from other groups'
//! percentiles, so a narrower view asks with `group_by`.

use scry_query::{
    AccountKind, Aggregate, Dimension, MetricDef, MetricUnit, MetricValue, Percentile, SlowTag,
    SlowTagSql, dimension_column_sql,
};
use scry_schema::{DataClass, Migration, MigrationSet};

/// The feature's ClickHouse migrations: its records views, which read core's tables, so the set
/// applies after core's.
pub fn migrations() -> MigrationSet {
    const MIGRATIONS: &[Migration] = include!(concat!(env!("OUT_DIR"), "/migrations.rs"));
    MigrationSet::new("latency".parse().expect("a valid id"), MIGRATIONS)
}

/// The feature's metric definitions.
pub fn metrics() -> impl Iterator<Item = MetricDef> {
    [
        request_ms(),
        ttft_ms(),
        output_tokens_per_s(),
        attempts_per_call(),
        coverage(),
        slow_calls(),
        errors(),
        turn_ms(),
        turn_ttft_ms(),
    ]
    .into_iter()
}

/// The dimensions of a model call, as `llm_calls` attributes it.
fn call_dimensions() -> Vec<Dimension> {
    let [model, account, account_kind, started_by, person_id] = call_attribution();
    vec![
        model,
        Dimension::optional(
            "harness",
            "The harness that wrote the call, from its stream's owner, such as `claude-code`.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "speed",
            "The call's speed, such as `fast`; null when unknown.",
            DataClass::Meta,
        ),
        account,
        account_kind,
        started_by,
        person_id,
    ]
}

/// The dimensions that say whose a model call is and what served it, which a failed request
/// takes from its call.
fn call_attribution() -> [Dimension; 5] {
    [
        Dimension::optional(
            "model",
            "The call's served model, else its requested; null when none is known.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "account",
            "The account the call ran on, from its OTel record; for a call on no login, its \
             harness install's id; null when unknown.",
            DataClass::Identity,
        ),
        Dimension::optional(
            "account_kind",
            AccountKind::DIMENSION_DESCRIPTION,
            DataClass::Meta,
        ),
        Dimension::optional(
            "started_by",
            "Who started the call's turn, `person` or `harness`; null when the harness doesn't \
             record it.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "person_id",
            "Whose call it is, as the person's id, which `GET /api/v0/people` names: the person \
             of the `scry.person` its OTel record's sender named, else, unless its account is \
             shared, its account's person, else its email's, else its host's; null when no \
             identity names one.",
            DataClass::Meta,
        ),
    ]
}

/// The dimensions of a turn.
fn turn_dimensions() -> Vec<Dimension> {
    vec![
        Dimension::optional(
            "harness",
            "The harness that wrote the turn, from its stream's owner, such as `codex`.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "started_by",
            "Who started the turn, `person` or `harness`; null when the harness doesn't record \
             it.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "person_id",
            "Whose turn it is, as the person's id, which `GET /api/v0/people` names: the person \
             its host maps to; null when no mapping names one.",
            DataClass::Meta,
        ),
    ]
}

/// The dimensions of a failed request itself.
fn error_dimensions() -> Vec<Dimension> {
    vec![
        Dimension::optional(
            "harness",
            "The harness that wrote the error, from its stream's owner, such as `codex`.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "class",
            "The error's class as the harness or provider names it, such as `rate_limit`; null \
             when unknown.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "http_status",
            "The HTTP status of the failed response, such as `429`; null when none.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "provider",
            "The model provider that refused the request; null when unknown.",
            DataClass::Meta,
        ),
        Dimension::optional(
            "is_retryable",
            "`true` when the harness retries the request, `false` when it doesn't; null when \
             unknown.",
            DataClass::Meta,
        ),
    ]
}

/// `dimensions` as columns of the row aliased `alias`, each read from its column of its name.
fn dimension_columns(alias: &str, dimensions: &[Dimension]) -> Vec<String> {
    dimensions
        .iter()
        .map(|d| dimension_column_sql(&format!("{alias}.{}", d.name), d.name.as_str()))
        .collect()
}

/// A records view a metric reads, by the alias its records give it and its sample's column.
struct RecordsView {
    name: &'static str,
    alias: &'static str,
    sample: &'static str,
}

const CALLS: RecordsView = RecordsView {
    name: "llm_calls",
    alias: "call",
    sample: "llm_call_id",
};

const TURNS: RecordsView = RecordsView {
    name: "turn_latencies",
    alias: "turn",
    sample: "turn_id",
};

impl RecordsView {
    /// A `SELECT` of each row's `sample`, each of `dimensions`, then `measures`, from the view,
    /// before any join or `WHERE`.
    fn select(&self, dimensions: &[Dimension], measures: &str) -> String {
        let Self {
            name,
            alias,
            sample,
        } = self;
        format!(
            "SELECT {alias}.tenant_id AS tenant_id, {alias}.ts AS ts, {alias}.{sample} AS sample, \
             {}, {measures} FROM {name} AS {alias}",
            dimension_columns(alias, dimensions).join(", ")
        )
    }

    /// Records of the view, one per row that `condition` keeps, as [`Self::select`] reads them.
    fn records(&self, dimensions: &[Dimension], condition: &str, measures: &str) -> String {
        format!("{} WHERE {condition}", self.select(dimensions, measures))
    }
}

/// The p50, p95 and p99 of the records' `column`, in milliseconds.
fn percentiles(column: &str, what: &str) -> Vec<MetricValue> {
    [Percentile::P50, Percentile::P95, Percentile::P99]
        .map(|percentile| {
            MetricValue::percentile_ms(
                &percentile.to_string(),
                &format!("{percentile} of {what}, interpolated between the nearest records."),
                column,
                percentile,
            )
        })
        .into()
}

/// `latency.request_ms`: model-call duration, over the calls whose duration is known.
fn request_ms() -> MetricDef {
    let dimensions = call_dimensions();
    let records = CALLS.records(
        &dimensions,
        "call.duration_ms IS NOT NULL",
        "call.duration_ms AS duration_ms",
    );
    MetricDef::new_meta(
        "latency.request_ms",
        "Model request duration from Claude Code's OTel `api_request`, Codex's `codex.sampling` \
         span (including HTTP retries and streaming), or Antigravity's planner creation and \
         generation finish. `latency.coverage` counts calls without a duration.",
        dimensions,
        records,
        percentiles("duration_ms", "request duration over calls"),
    )
}

/// `latency.ttft_ms`: time to a model call's first token.
fn ttft_ms() -> MetricDef {
    let dimensions = call_dimensions();
    let records = CALLS.records(
        &dimensions,
        "call.ttft_ms IS NOT NULL",
        "call.ttft_ms AS ttft_ms",
    );
    MetricDef::new_meta(
        "latency.ttft_ms",
        "Time to a model call's first token from Claude Code's OTel `api_request`, Codex's \
         `response.completed` facet or Antigravity's generator metadata, over calls that report it.",
        dimensions,
        records,
        percentiles("ttft_ms", "time to first token over calls"),
    )
}

/// `latency.output_tokens_per_s`: output over the time spent streaming it, so a slow first
/// token doesn't read as slow generation.
fn output_tokens_per_s() -> MetricDef {
    let dimensions = call_dimensions();
    let records = CALLS.records(
        &dimensions,
        "call.output IS NOT NULL AND call.ttft_ms IS NOT NULL AND call.duration_ms > call.ttft_ms",
        "assumeNotNull(call.output) AS output, \
         assumeNotNull(call.duration_ms) - assumeNotNull(call.ttft_ms) AS streaming_ms",
    );
    MetricDef::new_meta(
        "latency.output_tokens_per_s",
        "Output tokens per second of streaming, from a call's first token to its end, over the \
         calls that report their output, duration and time to first token.",
        dimensions,
        records,
        vec![MetricValue::new(
            "tokens_per_s",
            "The sum of output tokens over the sum of streaming seconds.",
            MetricUnit::TokensPerSecond,
            "sum(output) * 1000 / nullIf(toFloat64(sum(streaming_ms)), 0)",
            Aggregate::Statistic,
        )],
    )
}

/// `latency.attempts_per_call`: HTTP attempts over model calls, a ratio of sums, over the calls
/// whose attempts are recorded.
fn attempts_per_call() -> MetricDef {
    let dimensions = call_dimensions();
    let records = CALLS.records(
        &dimensions,
        "call.attempts IS NOT NULL",
        "assumeNotNull(call.attempts) AS attempts",
    );
    MetricDef::new_meta(
        "latency.attempts_per_call",
        "HTTP attempts per model call: a call's own attempt plus the failed ones retried before \
         it, over the calls whose harness records attempts (Claude Code; Codex retries inside \
         its sampling span and records none).",
        dimensions,
        records,
        vec![
            MetricValue::new(
                "attempts_per_call",
                "The sum of attempts over the count of calls, as a multiple (1.08).",
                MetricUnit::Multiple,
                "sum(attempts) / nullIf(toFloat64(count()), 0)",
                Aggregate::Statistic,
            ),
            MetricValue::new(
                "failed_attempt_count",
                "The count of failed attempts retried before a call.",
                MetricUnit::Count,
                "toFloat64(sum(attempts - 1))",
                Aggregate::Sum,
            ),
        ],
    )
}

/// `latency.coverage`: the calls the percentiles leave out, so a chart names its gaps (OTel off,
/// an unlinked Codex span).
fn coverage() -> MetricDef {
    let dimensions = call_dimensions();
    let records = CALLS.records(
        &dimensions,
        "1",
        "call.duration_ms IS NOT NULL AS is_timed, call.ttft_ms IS NOT NULL AS has_ttft",
    );
    MetricDef::new_meta(
        "latency.coverage",
        "Model calls, and how many of them report a duration and a time to first token.",
        dimensions,
        records,
        vec![
            MetricValue::new(
                "call_count",
                "The count of calls.",
                MetricUnit::Count,
                "toFloat64(count())",
                Aggregate::Sum,
            ),
            MetricValue::new(
                "timed_count",
                "The count of calls with a duration.",
                MetricUnit::Count,
                "toFloat64(countIf(is_timed))",
                Aggregate::Sum,
            ),
            MetricValue::new(
                "ttft_count",
                "The count of calls with a time to first token.",
                MetricUnit::Count,
                "toFloat64(countIf(has_ttft))",
                Aggregate::Sum,
            ),
            MetricValue::new(
                "untimed_share",
                "The calls without a duration, as a share of the calls, 0 to 1.",
                MetricUnit::Ratio,
                "countIf(NOT is_timed) / nullIf(toFloat64(count()), 0)",
                Aggregate::Statistic,
            ),
        ],
    )
}

/// `latency.slow_calls`: timed calls above their model's threshold for their own UTC day
/// ([`SlowTag::Model`]), so a call's tag never depends on the query's range.
fn slow_calls() -> MetricDef {
    let dimensions = call_dimensions();
    let SlowTagSql {
        join,
        is_slow,
        threshold_ms: _,
        samples: _,
    } = SlowTag::Model.sql("call");
    let records = format!(
        "{} {join} WHERE call.duration_ms IS NOT NULL",
        CALLS.select(&dimensions, &format!("{is_slow} AS is_slow"))
    );
    MetricDef::new_meta(
        "latency.slow_calls",
        "Timed model calls slower than the p95 of their model's timed calls over the 7 UTC days \
         before their own, where those days hold at least 20; a call of a model with fewer is \
         never slow.",
        dimensions,
        records,
        vec![
            MetricValue::new(
                "slow_count",
                "The count of slow calls.",
                MetricUnit::Count,
                "toFloat64(countIf(is_slow))",
                Aggregate::Sum,
            ),
            MetricValue::new(
                "slow_share",
                "The slow calls, as a share of the timed calls, 0 to 1.",
                MetricUnit::Ratio,
                "countIf(is_slow) / nullIf(toFloat64(count()), 0)",
                Aggregate::Statistic,
            ),
        ],
    )
}

/// `latency.errors`: failed model requests, with their call's attribution where they name one.
fn errors() -> MetricDef {
    let own = error_dimensions();
    let attribution = call_attribution().map(
        |Dimension {
             name,
             description,
             class,
             is_required,
         }| Dimension {
            name,
            description: format!(
                "{description} Null too when the request names no call in the range, as Codex's \
                 turn-level failures don't."
            )
            .into(),
            class,
            is_required,
        },
    );
    let columns = [
        dimension_columns("error", &own),
        dimension_columns("call", &attribution),
    ]
    .concat();
    // A call's attribution reads llm_calls, so a request whose call ran before the range has
    // none, as one that names no call.
    let records = format!(
        "SELECT error.tenant_id AS tenant_id, error.ts AS ts, error.error_id AS sample, {} \
         FROM errors AS error LEFT JOIN llm_calls AS call ON call.llm_call_id = error.llm_call_id",
        columns.join(", ")
    );
    MetricDef::new_meta(
        "latency.errors",
        "Failed model requests, by error class and HTTP status, with their call's attribution.",
        own.into_iter().chain(attribution).collect(),
        records,
        vec![MetricValue::new(
            "error_count",
            "The count of failed requests.",
            MetricUnit::Count,
            "toFloat64(count())",
            Aggregate::Sum,
        )],
    )
}

/// `latency.turn_ms`: turn duration, from a turn's start to its latest end.
fn turn_ms() -> MetricDef {
    let dimensions = turn_dimensions();
    let records = TURNS.records(
        &dimensions,
        "turn.duration_ms IS NOT NULL",
        "turn.duration_ms AS duration_ms",
    );
    MetricDef::new_meta(
        "latency.turn_ms",
        "Turn duration, from a turn's start to its latest end report, over the turns that \
         started in the range and have ended.",
        dimensions,
        records,
        percentiles("duration_ms", "turn duration over turns"),
    )
}

/// `latency.turn_ttft_ms`: Codex's time from a turn's start to its first token, at turn grain,
/// since a percentile over turns and one over calls don't mix.
fn turn_ttft_ms() -> MetricDef {
    let dimensions = turn_dimensions();
    let records = TURNS.records(
        &dimensions,
        "turn.ttft_ms IS NOT NULL",
        "turn.ttft_ms AS ttft_ms",
    );
    MetricDef::new_meta(
        "latency.turn_ttft_ms",
        "Time from a turn's start to the model's first token, as Codex reports it at the turn's \
         end, over the turns that report it; Claude Code reports none per turn, and \
         `latency.ttft_ms` is per call.",
        dimensions,
        records,
        percentiles("ttft_ms", "time to first token over turns"),
    )
}

#[cfg(test)]
mod tests {
    use scry_query::test_util::snapshot_queries;

    use super::*;

    // `MigrationSet::new` panics on a misnamed or misordered file.
    #[test]
    fn the_migration_files_are_named_and_ordered_by_time() {
        migrations();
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

    // Records select from records views, which bound each read themselves, never from a table.
    #[test]
    fn every_metric_reads_only_records_views() {
        for def in metrics() {
            for layer in ["core_", "feat_", "raw_"] {
                assert!(
                    !def.source.sql().expect("SQL metric").contains(layer),
                    "{} reads a {layer} table",
                    def.id
                );
            }
        }
    }

    #[test]
    fn every_metric_keeps_the_rules_of_a_definition() {
        for def in metrics() {
            assert_eq!(def.check(), Ok(()), "{}", def.id);
        }
    }
}
