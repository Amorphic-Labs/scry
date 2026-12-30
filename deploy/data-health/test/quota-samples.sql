-- Reuse the published synthetic reset batch for these calls at 06:10.
INSERT INTO core_llm_call_line (session_id, llm_call_id, line, ts, linker_version, generation,
    harness, speed, account_kind, account, billing_kind)
    SELECT toFixedString(if(login = 'week-limit', 'week', 'reset'), 16), unhex(left(repeat(id, 32), 32)), 1, '2026-11-07 06:10:00', 1, 1,
        'claude-code', multiIf(login = 'fast', 'fast', login = 'blank', '', 'standard'), 'login', login, 'unknown'
    FROM values('id String, login String',
        ('3', 'exhausted'), ('4', 'idle'), ('5', 'flat'), ('6', 'below'), ('7', 'already-full'),
        ('8', 'incomplete'), ('9', 'fast'), ('a', 'blank'), ('b', 'weekly-reset'), ('c', 'other-tenant'),
        ('d', 'no-confirmation'), ('e', 'not-zero'), ('f', 'early-drop'), ('0', 'missing-counter'),
        ('ab', 'wrong-period'), ('cd', 'partial-next'), ('ef', 'weekly-drift'), ('de', 'weekly-expired'),
        ('31', 'over-limit'), ('32', 'rounded-zero'), ('35', 'full-confirmation'), ('34', 'missing-usage'),
        ('36', 'late-start'), ('37', 'future-start'), ('38', 'overlap'), ('39', 'skipped-period'),
        ('40', 'future-week'), ('41', 'opus-limit'), ('42', 'opus-reset'), ('43', 'opus-full'), ('45', 'opus-expired'),
        ('46', 'opus-missing'), ('47', 'opus-fell'), ('48', 'opus-duplicate'), ('49', 'opus-shift'),
        ('50', 'opus-future-week'), ('54', 'week-limit'), ('55', 'week-flat'), ('56', 'week-full'), ('57', 'full-week-confirmation'));
INSERT INTO core_link (linker, linker_version, unit, generation, kind) VALUES
    ('core.call_lines', 1, toFixedString('week', 16), 1, 'batch');

-- The idle login reports zero at 06:15 after the 06:11 reset. Its next fetch at
-- 06:25 confirms the new period. Only partial-next has a 06:20 reading.
-- The early drop precedes its reset at 06:16 by one minute.
INSERT INTO core_quota_sample (tenant_id, ts, fetched_at, harness, account, window, resets_at, used_basis_points,
    claude_code_extra_usage_is_enabled, claude_code_extra_usage_used_cents)
    WITH login IN ('idle', 'no-confirmation', 'not-zero', 'early-drop', 'other-tenant',
            'wrong-period', 'partial-next', 'weekly-drift', 'weekly-expired',
            'rounded-zero', 'full-confirmation', 'full-week-confirmation', 'missing-usage', 'late-start', 'future-start', 'overlap',
            'skipped-period', 'opus-reset', 'opus-shift') AS is_idle_case,
        toDateTime('2026-11-07 06:05:00') + toIntervalMinute(minutes)
            + toIntervalHour(if(login = 'skipped-period' AND minutes = 20, 5, 0)) AS fetched,
        toDateTime('2026-11-07 06:11:00') + toIntervalMinute(if(login = 'early-drop', 5, 0)) AS reset,
        minutes > 0 AS is_later
    SELECT if(login = 'other-tenant' AND minutes = 20,
            toUUID('00000000-0000-0000-0000-000000000001'), toUUID('00000000-0000-0000-0000-000000000000')),
        fetched, fetched, 'claude-code', login, period,
        multiIf(period = 'extra_usage', NULL,
            -- Isolate cumulative drift from a reset that expires before confirmation.
            period = 'seven_day' AND login = 'weekly-drift',
                toDateTime('2026-11-07 06:26:00') + toIntervalSecond(intDiv(minutes, 10) * 45),
            period = 'seven_day' AND login = 'weekly-expired',
                toDateTime('2026-11-07 06:24:30') + toIntervalSecond(if(is_later, 45, 0)),
            period = 'seven_day' AND login = 'future-week', toDateTime('2026-11-14 06:10:00'),
            period = 'seven_day', toDateTime('2026-11-10 00:00:00') + toIntervalDay(login = 'weekly-reset' AND is_later),
            NOT is_idle_case, toDateTime('2026-11-07 11:00:00'),
            minutes = 10, NULL, NOT is_later, reset,
            -- Only 06:20 falls between the old reset and the confirming fetch.
            login = 'late-start', toDateTime('2026-11-07 11:20:00'),
            login = 'future-start', toDateTime('2026-11-07 11:25:01'),
            login = 'overlap', toDateTime('2026-11-07 11:09:59'),
            reset + toIntervalHour(if(login IN ('wrong-period', 'skipped-period'), 10, 5))),
        multiIf(period = 'extra_usage', NULL,
            period = 'seven_day' AND (login = 'week-full' OR (login = 'full-week-confirmation' AND minutes = 20)), 10000,
            startsWith(login, 'week-'), if(period = 'seven_day', 9900 + 100 * is_later, 2600 + 700 * is_later),
            period = 'seven_day', 5000,
            login = 'over-limit' AND is_later, 10001,
            login = 'rounded-zero' AND NOT is_later, 0,
            login = 'full-confirmation' AND minutes = 20, 10000,
            login = 'missing-usage' AND minutes = 20, NULL,
            is_idle_case AND is_later, if(login = 'not-zero', 100, 0),
            login = 'already-full' OR (is_later AND login != 'below'), 10000, 9000),
        period = 'extra_usage',
        if(period != 'extra_usage' OR (login = 'missing-counter' AND is_later), NULL,
            100 + (is_later AND NOT is_idle_case AND login NOT IN ('flat', 'week-flat')))
    FROM (SELECT account AS login, arrayJoin([0, 7, 10, 15, 20]) AS minutes,
        arrayJoin(['five_hour', 'seven_day', 'extra_usage']) AS period
        FROM core_llm_call_line WHERE session_id IN (toFixedString('reset', 16), toFixedString('week', 16)) AND account NOT IN ('1', '2'))
    WHERE (minutes != 7 OR (login = 'incomplete' AND period = 'seven_day'))
        AND (minutes != 15 OR (login = 'partial-next' AND period = 'seven_day'))
        AND (minutes != 20 OR (is_idle_case AND login != 'no-confirmation'));

-- An extra model limit must stay below its cap in one period across every
-- reading, including the one that confirms a missing reset time.
INSERT INTO core_quota_sample (ts, fetched_at, harness, account, window, resets_at, used_basis_points)
    SELECT ts, fetched_at, harness, account, 'seven_day_opus',
        multiIf(account = 'opus-expired', toDateTime('2026-11-07 06:12:00'),
            account = 'opus-future-week', toDateTime('2026-11-14 06:10:00'),
            account = 'opus-shift' AND toMinute(fetched_at) = 25, resets_at + INTERVAL 1 DAY, resets_at),
        multiIf(account = 'opus-full', 10000, account = 'opus-fell' AND toMinute(fetched_at) = 15, 100, 200)
    FROM core_quota_sample
    ARRAY JOIN range(if(account = 'opus-duplicate', 2, 1)) AS copy
    WHERE startsWith(account, 'opus-') AND window = 'seven_day'
        AND NOT (account = 'opus-missing' AND toMinute(fetched_at) = 15);

-- Call 51 completes at the cutoff and 52 just before it. Call 53 also
-- completes at the cutoff, but its reading predates its five-hour period.
INSERT INTO core_llm_call_line (session_id, llm_call_id, line, ts, linker_version, generation,
    harness, speed, account_kind, account, billing_kind)
    SELECT toFixedString('reset', 16), unhex(repeat(id, 16)), 1, '2026-10-31 22:59:58', 1, 1,
        'claude-code', 'standard', 'login', if(id = '53', 'future-period', 'edge'), 'unknown'
    FROM (SELECT arrayJoin(['51', '52', '53']) AS id);
INSERT INTO core_llm_call_otel (event_id, session_id, ts, duration_ms, stream)
    SELECT unhex(repeat(id, 16)), toFixedString('reset', 16),
        toDateTime('2026-10-31 23:00:00') - toIntervalSecond(id = '52'), 2000, 'claude-code.otel'
    FROM (SELECT arrayJoin(['51', '52', '53']) AS id);
INSERT INTO core_quota_sample (ts, fetched_at, harness, account, window, resets_at, used_basis_points,
    claude_code_extra_usage_is_enabled, claude_code_extra_usage_used_cents)
    WITH multiIf(is_later, toDateTime('2026-10-31 23:01:00'),
            login = 'future-period', toDateTime('2026-10-30 22:59:58'),
            toDateTime('2026-10-31 22:55:00')) AS fetched
    SELECT fetched, fetched, 'claude-code', login, period,
        multiIf(period = 'five_hour', toDateTime('2026-10-31 23:00:00') + toIntervalHour(5 * is_later),
            period = 'seven_day', toDateTime('2026-11-02 00:00:00'), NULL),
        if(period = 'extra_usage', NULL, 5000), period = 'extra_usage', if(period = 'extra_usage', 100, NULL)
    FROM (SELECT arrayJoin(['edge', 'future-period']) AS login, arrayJoin([0, 1]) AS is_later,
        arrayJoin(['five_hour', 'seven_day', 'extra_usage']) AS period);
