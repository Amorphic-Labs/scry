-- Timeline step ids and the quota boundary that leaves each call's billing unknown, with the call's
-- session and how many of that session's calls have unknown billing. Keep the nearest sample on
-- each side even if incomplete, as billing_kind_sql does.
WITH
-- A timed Claude completion can be in the sampled week even if its transcript
-- entry is outside it. The timeline selects the ids. Billing uses the entry time.
calls AS (
    SELECT tenant_id, session_id, llm_call_id, ts, account FROM core_llm_call_line
    WHERE {current_call_line} AND harness = 'claude-code' AND billing_kind = 'unknown' AND line = 1
        AND speed = 'standard' AND account_kind = 'login' AND account != ''
        AND NOT match(requested_model, '(^|\\.)anthropic\\.|@')
        AND ((ts >= {week_start} AND ts < {end})
            OR (tenant_id, llm_call_id) IN (
                SELECT tenant_id, event_id FROM core_llm_call_otel
                WHERE stream = 'claude-code.otel' AND duration_ms IS NOT NULL
                    AND ts >= {week_start} AND ts < {end}))
        -- The local API omits tenant ids. Never exempt a step on a multi-tenant store.
        AND (SELECT uniqExact(tenant_id) FROM core_llm_call_line) = 1
),
(SELECT (min(ts), max(ts)) FROM calls) AS call_bounds,
unknown AS (
    SELECT tenant_id, session_id, uniqExact(llm_call_id) AS call_count FROM core_llm_call_line
    WHERE {current_call_line} AND billing_kind = 'unknown' AND (tenant_id, session_id) IN (SELECT tenant_id, session_id FROM calls)
    GROUP BY tenant_id, session_id
),
-- The weekly limit and any model-specific limits must stay open and agree
-- by name, even when the provider returns the windows in a different order.
(before, after, fetched) -> length(before) = length(after) AND arrayAll(
    a -> a.2 > fetched AND arrayExists(b -> a.1 = b.1 AND a.3 <= b.3
        AND abs(toUnixTimestamp64Milli(a.2) - toUnixTimestamp64Milli(b.2)) <= 60000, after), before
) AS has_consistent_limits,
samples AS (
    SELECT tenant_id, assumeNotNull(account) AS login, fetched_at,
        maxIf(resets_at, window = 'five_hour') AS five_hour,
        maxIf(used_basis_points, window = 'five_hour') AS five_hour_basis_points,
        maxIf(used_basis_points, window = 'seven_day') >= 10000 AS is_week_exhausted,
        five_hour_basis_points >= 10000 OR is_week_exhausted AS is_exhausted,
        groupArrayIf((toString(window), resets_at, used_basis_points),
            window NOT IN ('five_hour', 'extra_usage')) AS other_limits,
        maxIf(claude_code_extra_usage_used_cents, window = 'extra_usage') AS cents,
        count() = uniqExact(window)
            AND countIf(window = 'five_hour' AND used_basis_points IS NOT NULL
                AND (resets_at IS NULL OR resets_at <= fetched_at + INTERVAL 5 HOUR)) = 1
            AND countIf(window = 'seven_day') = 1
            AND countIf((window = 'seven_day' OR startsWith(window, 'seven_day_'))
                AND resets_at > fetched_at + INTERVAL 7 DAY) = 0
            AND arrayAll(w -> ifNull((w.3 < 10000 OR w.1 = 'seven_day') AND w.3 IS NOT NULL AND w.2 > fetched_at, 0), other_limits)
            AND countIf(window = 'extra_usage' AND claude_code_extra_usage_is_enabled
                AND claude_code_extra_usage_used_cents IS NOT NULL) = 1 AS has_required_fields
    FROM core_quota_sample
    WHERE harness = 'claude-code' AND account IS NOT NULL
        AND ts >= call_bounds.1 - INTERVAL 1 DAY AND ts < call_bounds.2 + INTERVAL 1 DAY
    GROUP BY tenant_id, login, fetched_at
), following AS (
    -- At zero usage the provider can omit the new reset. Only the very next
    -- fetch for this login can confirm the new period. Its reset time is
    -- evidence even if the login has already exhausted that period.
    SELECT *,
        leadInFrame(fetched_at) OVER next AS next_fetched_at,
        leadInFrame(if(has_required_fields AND NOT is_week_exhausted AND five_hour > fetched_at,
            five_hour - INTERVAL 5 HOUR, NULL)) OVER next AS next_period_start,
        leadInFrame(other_limits) OVER next AS next_other_limits,
        leadInFrame(cents) OVER next AS next_cents
    FROM samples
    WINDOW next AS (PARTITION BY tenant_id, login ORDER BY fetched_at ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING)
)
SELECT lower(hex(c.llm_call_id)), if(later.is_exhausted, 'limit', 'reset'), lower(hex(c.session_id)), unknown.call_count
FROM calls AS c
INNER JOIN unknown ON unknown.tenant_id = c.tenant_id AND unknown.session_id = c.session_id
ASOF INNER JOIN samples AS earlier ON c.tenant_id = earlier.tenant_id AND c.account = earlier.login
    AND c.ts >= earlier.fetched_at
ASOF INNER JOIN following AS later ON c.tenant_id = later.tenant_id AND c.account = later.login
    AND c.ts <= later.fetched_at
WHERE earlier.has_required_fields AND later.has_required_fields AND NOT earlier.is_exhausted
    AND earlier.fetched_at >= c.ts - INTERVAL 1 DAY AND later.fetched_at < c.ts + INTERVAL 1 DAY
    AND has_consistent_limits(earlier.other_limits, later.other_limits, later.fetched_at)
    AND (
        -- Extra spending rose, but the readings cannot place the call on either side of the
        -- five-hour or weekly limit.
        (later.is_exhausted AND later.cents > earlier.cents
            AND least(earlier.five_hour, later.five_hour) > later.fetched_at
            AND abs(toUnixTimestamp64Milli(earlier.five_hour) - toUnixTimestamp64Milli(later.five_hour)) <= 60000)
        OR
        -- The new period cannot show how much of the old one the login used.
        (NOT later.is_exhausted AND earlier.cents = later.cents
            AND c.ts <= earlier.five_hour AND earlier.five_hour <= later.fetched_at
            AND ((later.five_hour > later.fetched_at AND later.five_hour > earlier.five_hour + INTERVAL 60 SECOND)
                OR (later.five_hour IS NULL AND later.five_hour_basis_points = 0
                    AND later.next_fetched_at < c.ts + INTERVAL 1 DAY
                    -- Allow reset jitter and an idle gap, but a full five-hour
                    -- gap could hide an intervening period.
                    AND later.next_period_start BETWEEN earlier.five_hour - INTERVAL 60 SECOND AND later.next_fetched_at
                    AND later.next_period_start < earlier.five_hour + INTERVAL 5 HOUR
                    AND later.next_cents = later.cents
                    -- Adjacent shifts can add up to more than a minute across all three readings.
                    AND has_consistent_limits(earlier.other_limits, later.next_other_limits, later.next_fetched_at)
                    AND has_consistent_limits(later.other_limits, later.next_other_limits, later.next_fetched_at))))
    )
