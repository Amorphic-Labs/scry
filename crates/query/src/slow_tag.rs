//! The slow tag: a model or tool call is slow when its duration passes the p95 of its model's, or
//! its harness and tool's, calls over the 7 UTC days before its own day, as core's threshold views
//! hold it, and the rule that stores those thresholds.

use scry_schema::{SESSION_STEP_TABLE, SLOW_THRESHOLD_COLUMNS, SLOW_THRESHOLD_TABLE};

use crate::metric::{RANGE_END_SQL, RANGE_START_SQL, TENANT_PARAM_SQL, TenantCondition};
use crate::{HARNESS_SQL, stored_call_lines_without_person_sql, stored_session_steps_sql};

/// The link queue's consumer that stores each UTC day's slow thresholds.
///
/// With [`SLOW_THRESHOLDS_VERSION`], it keys the consumer's batches in `core_link` and
/// [`SLOW_THRESHOLD_TABLE`]. Its queue units are days, not sessions.
pub const SLOW_THRESHOLDS_CONSUMER: &str = "core.slow_thresholds";

/// The version of [`slow_thresholds_insert_sql`]'s rule. A change to the rule, or to anything it
/// reads, bumps it; the consumer's first pass after a start stores every day again.
pub const SLOW_THRESHOLDS_VERSION: u32 = 4;

/// How many UTC days after its own a timed call counts toward: a call on day D counts toward the
/// thresholds of D+1 through D+7.
pub const SLOW_THRESHOLD_WINDOW_DAYS: usize = 7;

/// The fewest timed calls a stored threshold stands on; a window with fewer stores none.
pub const SLOW_THRESHOLD_SAMPLES_MIN: u64 = 20;

/// The days the `days` parameter binds, as an `Array(Date)`: the days one statement of
/// [`slow_thresholds_insert_sql`] stores.
pub const DAYS_PARAM_SQL: &str = "{days:Array(Date)}";

/// The slow thresholds consumer's `INSERT … SELECT` of the days [`DAYS_PARAM_SQL`] binds.
///
/// For each day it stores the p95 of each model's timed calls, from the stored call lines' newest
/// batches, and of each harness and tool's timed calls, from the stored steps' newest batches,
/// over the 7 UTC days before the day, with at least [`SLOW_THRESHOLD_SAMPLES_MIN`] calls. It
/// binds the `tenant_id`, `linker_version` and `generation` parameters. A day with too few calls
/// stores no row, which its header still makes its newest.
pub fn slow_thresholds_insert_sql() -> String {
    // The days read the calls from the midnight a window before the first day to the last day's
    // midnight.
    let window = format!(
        "ts >= toDateTime64(arrayMin({DAYS_PARAM_SQL}), 9, 'UTC') \
            - INTERVAL {SLOW_THRESHOLD_WINDOW_DAYS} DAY \
         AND ts < toDateTime64(arrayMax({DAYS_PARAM_SQL}), 9, 'UTC')"
    );
    let models = stored_call_lines_without_person_sql(
        TenantCondition::Bound,
        &format!("{window} AND line = 1 AND duration_ms IS NOT NULL"),
    );
    let steps = stored_session_steps_sql(
        TenantCondition::Bound,
        &format!(
            "(SELECT session_id FROM {SESSION_STEP_TABLE} WHERE {TENANT_PARAM_SQL} AND {window})"
        ),
    );
    let columns = SLOW_THRESHOLD_COLUMNS
        .iter()
        .map(|column| column.name)
        .collect::<Vec<_>>()
        .join(", ");
    // The aliases differ from every column read, since an alias shadows its column in `WHERE`.
    // A tool call's duration is `tools.calls`' rule over the stored step.
    format!(
        "INSERT INTO {SLOW_THRESHOLD_TABLE} ({columns}) \
         SELECT {{tenant_id:UUID}}, threshold_day, {{linker_version:UInt32}}, {{generation:UInt64}}, \
            threshold_kind, threshold_harness, threshold_name, \
            quantileExactInclusive(0.95)(sample_ms) AS p95_ms, count() AS samples \
         FROM ( \
            SELECT 'model' AS threshold_kind, '' AS threshold_harness, \
                toString(call_model) AS threshold_name, \
                toFloat64(assumeNotNull(duration_ms)) AS sample_ms, ts AS sample_ts \
            FROM {models} \
            UNION ALL \
            SELECT 'tool', toString({HARNESS_SQL}), toString(ifNull(name, '')), \
                toFloat64(dateDiff('millisecond', start, assumeNotNull(end))), ts \
            FROM {steps} \
            WHERE kind = 'tool_call' AND end IS NOT NULL AND end >= start AND {window}) \
         ARRAY JOIN arrayMap(n -> toDate(sample_ts, 'UTC') + n, \
            range(1, {SLOW_THRESHOLD_WINDOW_DAYS} + 1)) AS threshold_day \
         WHERE has({DAYS_PARAM_SQL}, threshold_day) \
         GROUP BY threshold_day, threshold_kind, threshold_harness, threshold_name \
         HAVING samples >= {SLOW_THRESHOLD_SAMPLES_MIN}"
    )
}

/// The bound tenant's model and tool thresholds for the UTC days the query's range touches.
///
/// Both populations share a daily batch. Its newest header wins even when the batch is empty
/// and older thresholds still await deletion.
pub fn stored_slow_thresholds_sql() -> String {
    let days = format!(
        "{TENANT_PARAM_SQL} AND day >= toDate({RANGE_START_SQL}, 'UTC') \
         AND toDateTime(day, 'UTC') < {RANGE_END_SQL}"
    );
    // Reading just the days again keeps the header scan to days with stored thresholds.
    // Every batch on those days still competes, including one that stored no rows.
    format!(
        "(SELECT day, kind, harness, name, p95_ms, samples \
          FROM {SLOW_THRESHOLD_TABLE} WHERE {days} AND samples > 0 \
          AND (toFixedString(toString(day), 16), linker_version, generation) IN ( \
              SELECT unit, newest.1, newest.2 FROM ( \
                  SELECT unit, max((linker_version, generation)) AS newest FROM core_link \
                  WHERE {TENANT_PARAM_SQL} AND linker = '{SLOW_THRESHOLDS_CONSUMER}' \
                  AND kind = 'batch' AND unit IN ( \
                      SELECT toFixedString(toString(day), 16) FROM {SLOW_THRESHOLD_TABLE} \
                      WHERE {days}) GROUP BY unit)))"
    )
}

/// The slow tag of one kind of step, by the threshold view it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlowTag {
    /// A model call's, against `model_slow_thresholds` by its `model`.
    Model,
    /// A tool call's, against `tool_slow_thresholds` by its `harness` and `tool`.
    Tool,
}

/// The SQL for a call's classification and baseline metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlowTagSql {
    /// A `LEFT JOIN` of the threshold of the step's UTC day.
    pub join: String,
    /// Whether the step is slow, a 0-or-1 `UInt8`: 0 for a step with no threshold or no duration.
    pub is_slow: String,
    /// SQL for the p95 duration in milliseconds; meaningful only with nonzero [`Self::samples`].
    pub threshold_ms: Box<str>,
    /// SQL for the threshold's timed call count; zero when no qualifying baseline joined.
    pub samples: Box<str>,
}

impl SlowTag {
    /// The tag of the step aliased `step`, which must carry:
    /// - `ts`, inside the query's range: the view covers only the days the range touches, so a
    ///   reader of a step outside it sends a range that holds it;
    /// - for [`Self::Model`], `model` as `llm_calls` names it, the served model, else the
    ///   requested, `''` when unknown, never null;
    /// - for [`Self::Tool`], `harness` as its stream's owner (`claude-code`) and `tool` as
    ///   `toString(name)`;
    /// - `duration_ms`, as `llm_calls` offers it for a model call or `tools.calls` reads it for a
    ///   tool call, null when unknown.
    pub fn sql(self, step: &str) -> SlowTagSql {
        let (view, threshold, on) = match self {
            Self::Model => (
                "model_slow_thresholds",
                "model_threshold",
                format!("model_threshold.model = {step}.model"),
            ),
            Self::Tool => (
                "tool_slow_thresholds",
                "tool_threshold",
                format!(
                    "tool_threshold.harness = {step}.harness AND tool_threshold.tool = {step}.tool"
                ),
            ),
        };
        SlowTagSql {
            join: format!(
                "LEFT JOIN {view} AS {threshold} ON {on} \
                 AND {threshold}.day = toDate({step}.ts, 'UTC')"
            ),
            // A step with no threshold row joins its p95 as 0, so the samples tell it, and a null
            // duration compares as null, so it reads as false.
            is_slow: format!(
                "({threshold}.samples > 0 AND ifNull({step}.duration_ms > {threshold}.p95_ms, false))"
            ),
            threshold_ms: format!("{threshold}.p95_ms").into_boxed_str(),
            samples: format!("{threshold}.samples").into_boxed_str(),
        }
    }
}
