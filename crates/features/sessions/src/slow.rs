//! A session's model and tool calls against the canonical UTC-day p95 baselines.

use chrono::{DateTime, NaiveDate, TimeDelta};
use scry_query::{
    CompiledQuery, HARNESS_SQL, Param, ParamValue, TenantCondition, TimeRange,
    stored_session_call_lines_sql, stored_session_steps_sql, stored_slow_thresholds_sql,
    ts_in_range_sql,
};
use scry_schema::{EventId, SessionId, TenantId};
use serde::Deserialize;

use crate::facts::SESSION_SQL;

/// One classifiable model or tool call, against its canonical day and baseline population.
/// Missing durations or baselines produce no row, rather than a false classification.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlowTagRow {
    /// The timeline step.
    pub id: EventId,
    /// The UTC day the canonical call's record places it in.
    pub day: NaiveDate,
    /// The preceding seven UTC days' p95 duration, in milliseconds.
    pub threshold_ms: f64,
    /// The timed calls behind the threshold, at least [`scry_query::SLOW_THRESHOLD_SAMPLES_MIN`].
    pub samples: u64,
    /// One when the duration exceeds the threshold, zero otherwise.
    pub is_slow: u8,
}

/// Classifies every model and tool call of `tenant`'s `session` against its UTC day's baselines.
///
/// The tag doesn't depend on which page shows the call, so a caller reads it beside the page. A
/// call on a day the `UInt32` calendar can't hold with its 7-day lookback gets no row.
pub fn slow_tags(tenant: TenantId, session: SessionId) -> CompiledQuery<SlowTagRow> {
    // Sessions can cross midnight. Keep every day with a representable lookback.
    let start_day = (DateTime::UNIX_EPOCH + TimeDelta::days(7)).date_naive();
    let end_day = DateTime::from_timestamp(i64::from(u32::MAX), 0)
        .expect("UInt32 seconds fit chrono's calendar")
        .date_naive()
        .succ_opt()
        .expect("a UInt32 calendar day has a successor in chrono");
    let midnight = |day: NaiveDate| {
        day.and_hms_opt(0, 0, 0)
            .expect("midnight is a valid time")
            .and_utc()
    };
    let range = TimeRange::new(midnight(start_day), midnight(end_day))
        .expect("whole UTC days in the UInt32 calendar fit Int64 nanoseconds");
    let in_range = ts_in_range_sql();
    let sessions = format!("({SESSION_SQL})");
    let models = format!(
        "SELECT llm_call_id AS event_id, ts, 'model' AS population, '' AS harness, \
            call_model AS label, duration_ms FROM {lines} \
         WHERE line = 1 AND {in_range}",
        lines = stored_session_call_lines_sql(&sessions),
    );
    let tools = format!(
        "SELECT event_id, ts, 'tool' AS population, toString({HARNESS_SQL}) AS harness, \
            toString(name) AS label, \
            if(end IS NULL OR end < start, NULL, \
                toUInt64(dateDiff('millisecond', start, end))) AS duration_ms \
         FROM {steps} WHERE kind = 'tool_call' AND {in_range}",
        steps = stored_session_steps_sql(TenantCondition::Bound, &sessions),
    );
    let sql = format!(
        "SELECT lower(hex(step.event_id)) AS id, baseline.day AS day, \
            baseline.p95_ms AS threshold_ms, baseline.samples AS samples, \
            toUInt8(assumeNotNull(step.duration_ms) > baseline.p95_ms) AS is_slow \
         FROM ({models} UNION ALL {tools}) AS step \
         INNER JOIN {thresholds} AS baseline \
         ON baseline.day = toDate(step.ts, 'UTC') AND baseline.kind = step.population \
            AND baseline.harness = step.harness AND baseline.name = step.label \
         WHERE step.duration_ms IS NOT NULL ORDER BY id",
        thresholds = stored_slow_thresholds_sql(),
    );
    CompiledQuery::over(
        range,
        sql,
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
        ],
    )
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use scry_store::test_util::site_tenant;

    use super::*;

    #[test]
    fn the_range_holds_every_day_with_a_whole_lookback_in_the_uint32_calendar() {
        let session = format!("{:032x}", 10).parse().expect("32 hex digits");
        let query = slow_tags(site_tenant(), session);
        let range = query.range().expect("a baseline read has a range");
        let at = |text: &str| text.parse::<DateTime<Utc>>().expect("a timestamp");
        assert_eq!(
            (range.start(), range.end()),
            (at("1970-01-08T00:00:00Z"), at("2106-02-08T00:00:00Z"))
        );
    }
}
