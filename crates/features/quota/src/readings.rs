//! A login's quota readings: each window's samples deduplicated by fetch time, with the account a
//! Codex rollout sample doesn't name, the window's period and its runway at the current rate.

use scry_query::{
    PersonColumns, RANGE_END_SQL, RANGE_START_SQL, TENANT_SQL, TenantCondition,
    dimension_column_sql, person_sql,
};

/// How far before a reading the samples that set its burn rate reach: a 5-hour window's whole
/// period, and a longer window's recent pace.
pub(crate) const RATE_LOOKBACK_HOURS: i64 = 5;

/// How far a window's `resets_at` may move between two readings of one period: the measured
/// jitter is under 1 s for Claude Code and 5 s for Codex.
const RESET_JITTER_MS: i64 = 60_000;

/// Concurrent Codex sessions can report a one-point dip less than 15 seconds apart.
const CODEX_JITTER_MS: i64 = 15_000;

/// How far beyond the samples a Codex rollout sample's session's OTel facets are read: a
/// rollout's snapshot follows the call it was read with by seconds.
pub(crate) const FACET_MARGIN_HOURS: i64 = 1;

/// The window that holds Claude Code's extra-usage counter rather than a used share.
pub(crate) const EXTRA_USAGE_WINDOW: &str = "extra_usage";

/// Every quota reading of the tenant whose fetch time lies in the query range or the
/// [`RATE_LOOKBACK_HOURS`] before it, as a subquery: one row per (harness, account, window,
/// fetch time), never per poll.
///
/// Columns: `tenant_id`, `ts` (the fetch time), `sample` (the reading's id), `harness`,
/// `account` and `email` (`Nullable(String)`, null when unknown), `window`, `person_id` (whose
/// quota it is: unless its account is shared, its account's person, else its email's, else its
/// host's; null when none), `used_percent`, `resets_at` and `resets_at_seconds` (nullable), `runway_hours`
/// (0 at 100%, null when the rate over the period's last [`RATE_LOOKBACK_HOURS`] isn't positive),
/// `runway_margin_seconds` (runway less the time to the reset; null without either), and
/// `extra_usage_cents` (Claude Code's counter, on [`EXTRA_USAGE_WINDOW`] only).
pub(crate) fn readings_sql() -> String {
    let samples_start = format!("{RANGE_START_SQL} - INTERVAL {RATE_LOOKBACK_HOURS} HOUR");
    let facets = format!(
        "SELECT session_id AS facet_session_id, ts AS facet_ts, \
            assumeNotNull(account) AS facet_account, user_email AS facet_email \
         FROM core_llm_call_otel WHERE {TENANT_SQL} AND account IS NOT NULL \
         AND ts >= {samples_start} - INTERVAL {FACET_MARGIN_HOURS} HOUR \
         AND ts < {RANGE_END_SQL} + INTERVAL {FACET_MARGIN_HOURS} HOUR"
    );
    let samples = format!(
        "SELECT tenant_id, harness, session_id, account, window, fetched_at, host, \
            used_basis_points, resets_at, claude_code_extra_usage_used_cents \
         FROM core_quota_sample WHERE {TENANT_SQL} \
         AND ts >= {samples_start} AND ts < {RANGE_END_SQL}"
    );

    // A sample that names no account, or an empty one, takes its session's latest OTel facet at
    // or before its fetch, else the first after. An unmatched ASOF row keeps its columns' defaults,
    // `''` here.
    let resolved = "SELECT quota.*, coalesce(nullIf(quota.account, ''), \
            nullIf(before.facet_account, ''), \
            nullIf(after.facet_account, '')) AS resolved_account \
         FROM samples AS quota \
         ASOF LEFT JOIN facets AS before ON before.facet_session_id = \
            assumeNotNull(quota.session_id) AND quota.fetched_at >= before.facet_ts \
         ASOF LEFT JOIN facets AS after ON after.facet_session_id = \
            assumeNotNull(quota.session_id) AND quota.fetched_at <= after.facet_ts";

    // Polls that read one snapshot, and the snapshot two sessions' rollouts both carry, are one
    // reading. Attribute it to one session only if every copy agrees.
    let deduped = "SELECT tenant_id, harness, resolved_account AS account, window, fetched_at, \
            max(used_basis_points) AS used, max(resets_at) AS resets_at, \
            if(count(session_id) = count() AND min(session_id) = max(session_id), \
                min(session_id), NULL) AS reporting_session, \
            max(claude_code_extra_usage_used_cents) AS extra_usage_cents, any(host) AS host \
         FROM resolved GROUP BY tenant_id, harness, account, window, fetched_at";

    let window_partition = "PARTITION BY tenant_id, harness, account, window";
    let reading_order = format!("{window_partition} ORDER BY fetched_at");
    let marked = marked_readings(window_partition, &reading_order);
    let periods = format!(
        "SELECT *, sum(is_new_period) OVER ({reading_order} ROWS UNBOUNDED PRECEDING) AS period \
         FROM marked"
    );

    // first_value skips nulls. Skip the same rows for the share and its fetch time.
    let lookback_ms = RATE_LOOKBACK_HOURS * 3_600_000;
    let rated = format!(
        "SELECT *, \
            first_value(used) OVER rate_frame AS first_used, \
            first_value(if(isNull(used), NULL, fetched_ms)) OVER rate_frame AS first_ms \
         FROM periods \
         WINDOW rate_frame AS ({window_partition}, period \
            ORDER BY fetched_ms RANGE BETWEEN {lookback_ms} PRECEDING AND CURRENT ROW)"
    );
    let runway_hours = "multiIf(used >= 10000, 0, \
            used > first_used AND fetched_ms > first_ms, \
            (10000 - used) * (fetched_ms - first_ms) / (used - first_used) / 3600000, NULL)";

    let person = person_sql(
        TenantCondition::Setting,
        PersonColumns {
            scry_person: None,
            account: "reading.account",
            email: "emails.email",
            host_row: "reading",
        },
    );
    format!(
        "(WITH facets AS ({facets}), samples AS ({samples}), resolved AS ({resolved}), \
            deduped AS ({deduped}), marked AS ({marked}), periods AS ({periods}), \
            rated AS ({rated}) \
         SELECT reading.tenant_id AS tenant_id, reading.fetched_at AS ts, \
            cityHash64(reading.harness, ifNull(reading.account, ''), reading.window, reading.fetched_at) \
                AS sample, \
            {harness}, {account}, {email}, {window}, {person_id}, \
            reading.used / 100 AS used_percent, \
            reading.resets_at AS resets_at, \
            toUnixTimestamp64Milli(reading.resets_at) / 1000 AS resets_at_seconds, \
            {runway_hours} AS runway_hours, \
            runway_hours * 3600 - (toUnixTimestamp64Milli(reading.resets_at) - reading.fetched_ms) \
                / 1000 AS runway_margin_seconds, \
            reading.extra_usage_cents AS extra_usage_cents \
         FROM rated AS reading \
         LEFT JOIN (SELECT facet_account, argMax(facet_email, facet_ts) AS email FROM facets \
            GROUP BY facet_account) AS emails ON emails.facet_account = reading.account \
         {joins})",
        harness = dimension_column_sql("reading.harness", "harness"),
        account = dimension_column_sql("reading.account", "account"),
        email = dimension_column_sql("emails.email", "email"),
        window = dimension_column_sql("reading.window", "window"),
        person_id = dimension_column_sql(&person.person_id, "person_id"),
        joins = person.joins,
    )
}

/// A one-point dip from the recent peak can be rounding within one account or session.
/// Only distinct sessions on a known account can also disagree on the reset.
fn marked_readings(window_partition: &str, reading_order: &str) -> String {
    // ClickHouse RANGE offsets are 32-bit. Select the short interval by millisecond,
    // then exclude both boundaries at the readings' full precision.
    let codex_jitter = format!(
        "harness = 'codex' AND previous_resets_at > fetched_at \
        AND ((resets_at = previous_resets_at AND (account IS NOT NULL OR reporting_session = previous_session)) \
            OR (account IS NOT NULL AND reporting_session != previous_session)) \
        AND resets_at > fetched_at AND previous_row_used = used + 100 \
        AND fetched_at < previous_row_time + INTERVAL {CODEX_JITTER_MS} MILLISECOND \
        AND NOT arrayExists(r -> r.1 < fetched_at \
            AND r.1 + INTERVAL {CODEX_JITTER_MS} MILLISECOND > fetched_at \
            AND r.2 > previous_known_used, recent)"
    );
    format!(
        "SELECT *, toUnixTimestamp64Milli(fetched_at) AS fetched_ms, \
            row_number() OVER ({reading_order}) = 1 \
            OR (ifNull(used < previous_known_used, 0) AND NOT ifNull({codex_jitter}, 0)) \
            OR isNull(resets_at) != isNull(previous_resets_at) \
            OR ifNull(abs(toUnixTimestamp64Milli(resets_at) \
                - toUnixTimestamp64Milli(previous_resets_at)) > {RESET_JITTER_MS}, 0) AS is_new_period \
         FROM (SELECT *, \
            groupArray((fetched_at, used)) OVER ({window_partition} ORDER BY toUnixTimestamp64Milli(fetched_at) \
                RANGE BETWEEN {CODEX_JITTER_MS} PRECEDING AND CURRENT ROW) AS recent, \
            lagInFrame(used) OVER ({reading_order} ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS previous_row_used, \
            lagInFrame(fetched_at) OVER ({reading_order} ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) AS previous_row_time, \
            lagInFrame(reporting_session) OVER ({reading_order} ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) \
                AS previous_session, \
            last_value(used) OVER ({reading_order} ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING) \
                AS previous_known_used, \
            lagInFrame(resets_at) OVER ({reading_order} ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) \
                AS previous_resets_at \
            FROM deduped)"
    )
}
