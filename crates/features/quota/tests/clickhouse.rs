//! Tests of the quota metrics and readings against ClickHouse (`just test-int scry-feature-quota`).
//! Each test makes random tenants.

use chrono::{DateTime, TimeDelta, Utc};
use scry_feature_quota::{ExtraUsageState, LatestReading, extra_usage_states, latest_readings};
use scry_query::test_util::{column, metric_query};
use scry_query::{MetricDef, MetricQuery, MetricRow, Param, ParamValue, Statement, TimeRange};
use scry_schema::{MigrationSet, TenantId};
use scry_store::core_migrations;
use scry_store::test_util::{
    Bound, HttpClickHouse as ClickHouse, MetricFixture, MetricPushdown, Pushdown, ReadCount,
    TestStores, assert_column_types, assert_filters_reach_the_reads,
    assert_metrics_read_only_their_tenant, id_literal_for,
};

/// The ClickHouse migration sets the feature's tests apply: core's.
fn sets() -> [MigrationSet; 1] {
    [core_migrations()]
}

/// This worktree's test database of [`sets`], as the test user.
fn connect() -> ClickHouse {
    ClickHouse::migrated_for(&sets())
}

/// Names `person_id` the person of `tenant`'s account `account`, in the people tables
/// ClickHouse's `core_people` reads at each query.
fn add_account_person(tenant: TenantId, account: &str, person_id: &str) {
    let statement = Statement::new(
        "WITH added AS (INSERT INTO people (tenant_id, person_id, name) \
             VALUES (current_setting('scry.tenant')::uuid, $1::uuid, 'Ada') \
             RETURNING tenant_id, person_id) \
         INSERT INTO person_identities (tenant_id, identity_kind, identity, person_id) \
         SELECT tenant_id, 'account', $2, person_id FROM added",
        vec![
            Param::new("person_id", ParamValue::Text(person_id.to_owned())),
            Param::new("account", ParamValue::Text(account.to_owned())),
        ],
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(async {
            let stores = TestStores::migrated_for(&sets()).await;
            stores
                .postgres
                .execute(tenant, &statement)
                .await
                .expect("writes the person");
        });
}

/// `text`, an RFC 3339 time.
fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("an RFC 3339 time")
}

/// The day [`write_quota`]'s readings fall in, the one the pushdown checks plan over.
fn range() -> TimeRange {
    TimeRange::new(at("2026-01-01T00:00:00Z"), at("2026-01-02T00:00:00Z")).expect("a valid range")
}

/// The quota metric `id`, as the registry holds it.
fn metric_def(id: &str) -> MetricDef {
    let id = id.parse().expect("a valid metric id");
    scry_feature_quota::metrics()
        .find(|def| def.id == id)
        .expect("quota defines it")
}

/// One `core_quota_sample` row as SQL values: (event, harness, session, account, window, used
/// basis points, resets at, fetched at, source, extra-usage cents), each already a SQL literal
/// but the times and names.
struct Sample<'a> {
    event: u32,
    harness: &'a str,
    session: &'a str,
    account: &'a str,
    window: &'a str,
    used: &'a str,
    resets_at: &'a str,
    fetched_at: &'a str,
    source: &'a str,
    extra_cents: &'a str,
}

impl Sample<'_> {
    fn values(&self, tenant: TenantId) -> String {
        let Sample {
            event,
            harness,
            session,
            account,
            window,
            used,
            resets_at,
            fetched_at,
            source,
            extra_cents,
        } = self;
        format!(
            "('{tenant}', {}, '{fetched_at}', '{harness}.quota', '{harness}', {session}, \
              {account}, '{window}', {used}, {resets_at}, '{fetched_at}', '{source}', \
              {extra_cents})",
            id_literal_for(tenant, *event)
        )
    }
}

/// A Claude Code reading of account `account`'s window, read from its usage cache.
fn claude(
    event: u32,
    account: &'static str,
    window: &'static str,
    used: &'static str,
    resets_at: &'static str,
    fetched_at: &'static str,
) -> Sample<'static> {
    Sample {
        event,
        harness: "claude-code",
        session: "NULL",
        account,
        window,
        used,
        resets_at,
        fetched_at,
        source: "cached_usage",
        extra_cents: "NULL",
    }
}

/// Writes `samples`, each a row of [`Sample::values`].
fn write_samples(ch: &ClickHouse, samples: &[String]) {
    ch.run(
        &format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, used_basis_points, resets_at, fetched_at, source, \
             claude_code_extra_usage_used_cents) VALUES {}",
            samples.join(", ")
        ),
        &[],
    );
}

/// Writes `tenant`'s quota samples on 2026-01-01 and the OTel facets that name their accounts.
///
/// - Account a's five-hour window: 10% at 01:00, 30% at 02:00 (read twice, by the cache and by a
///   usage request that holds no share or reset, which is one reading), 50% at 03:00, all
///   resetting at 05:00; then after its reset 5% at 06:00 and 25% at 07:00, resetting at 11:00.
///   Its extra-usage counter reads 1,200 cents at 07:00. Its email is on a Claude Code facet.
/// - Account b's five-hour window: 40% at 06:00 and 60% at 07:00, resetting at 09:00.
/// - Codex session 7's rollout snapshots of its seven-day window: 10% at 06:00 and 11% at 07:00,
///   resetting on 2026-01-05; the session's OTel call at 06:30 names account c. Session 8's one
///   snapshot, 20% at 07:00, has no facet, so its account is unknown.
#[expect(
    clippy::too_many_lines,
    reason = "one row per reading the tests name, in the order they're described"
)]
fn write_quota(ch: &ClickHouse, tenant: TenantId) {
    let (codex_session, lone_session) = (id_literal_for(tenant, 7), id_literal_for(tenant, 8));
    let codex = |event, session: &str, used, fetched_at| {
        Sample {
            event,
            harness: "codex",
            session,
            account: "NULL",
            window: "seven_day",
            used,
            resets_at: "'2026-01-05 00:00:00'",
            fetched_at,
            source: "rollout",
            extra_cents: "NULL",
        }
        .values(tenant)
    };
    let five = "'2026-01-01 05:00:00'";
    let eleven = "'2026-01-01 11:00:00'";
    let samples = [
        claude(
            1,
            "'acct-a'",
            "five_hour",
            "1000",
            five,
            "2026-01-01 01:00:00",
        )
        .values(tenant),
        claude(
            2,
            "'acct-a'",
            "five_hour",
            "3000",
            five,
            "2026-01-01 02:00:00",
        )
        .values(tenant),
        Sample {
            source: "usage_request",
            ..claude(
                3,
                "'acct-a'",
                "five_hour",
                "NULL",
                "NULL",
                "2026-01-01 02:00:00",
            )
        }
        .values(tenant),
        claude(
            4,
            "'acct-a'",
            "five_hour",
            "5000",
            five,
            "2026-01-01 03:00:00",
        )
        .values(tenant),
        claude(
            5,
            "'acct-a'",
            "five_hour",
            "500",
            eleven,
            "2026-01-01 06:00:00",
        )
        .values(tenant),
        claude(
            6,
            "'acct-a'",
            "five_hour",
            "2500",
            eleven,
            "2026-01-01 07:00:00",
        )
        .values(tenant),
        Sample {
            extra_cents: "1200",
            ..claude(
                9,
                "'acct-a'",
                "extra_usage",
                "NULL",
                "NULL",
                "2026-01-01 07:00:00",
            )
        }
        .values(tenant),
        claude(
            10,
            "'acct-b'",
            "five_hour",
            "4000",
            "'2026-01-01 09:00:00'",
            "2026-01-01 06:00:00",
        )
        .values(tenant),
        claude(
            11,
            "'acct-b'",
            "five_hour",
            "6000",
            "'2026-01-01 09:00:00'",
            "2026-01-01 07:00:00",
        )
        .values(tenant),
        codex(12, &codex_session, "1000", "2026-01-01 06:00:00"),
        codex(13, &codex_session, "1100", "2026-01-01 07:00:00"),
        codex(14, &lone_session, "2000", "2026-01-01 07:00:00"),
    ];
    write_samples(ch, &samples);
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, account, \
             user_email) VALUES \
             ('{tenant}', {}, '2026-01-01 06:30:00', 'codex.otel', {codex_session}, 'acct-c', NULL), \
             ('{tenant}', {}, '2026-01-01 06:45:00', 'claude-code.otel', {}, 'acct-a', \
              'a@example.com')",
            id_literal_for(tenant, 20),
            id_literal_for(tenant, 21),
            id_literal_for(tenant, 22),
        ),
        &[],
    );
}

/// Every value of `id` over [`range`] as read by `reader`, keeping `group_by`, as totals, or per
/// hour when `bucket` names one.
fn rows(reader: &ClickHouse, id: &str, group_by: &[&str], bucket: Option<&str>) -> Vec<MetricRow> {
    let query = MetricQuery {
        group_by: Some(group_by.iter().map(|name| column(name)).collect()),
        ..metric_query(range(), bucket, &[])
    };
    reader.fetch_rows(&metric_def(id).compile(&query).expect("compiles").query)
}

/// Each row's dimensions and first value, rounded to two places.
fn values(rows: &[MetricRow]) -> Vec<(Vec<Option<String>>, Option<f64>)> {
    rows.iter()
        .map(|row| {
            let value = row.values.first().copied().flatten();
            (
                row.dimensions.to_vec(),
                value.map(|v| (v * 100.0).round() / 100.0),
            )
        })
        .collect()
}

/// A login's dimensions as a total keeping harness, account and window names them.
fn login(harness: &str, account: Option<&str>, window: &str) -> Vec<Option<String>> {
    vec![
        Some(harness.to_owned()),
        account.map(str::to_owned),
        Some(window.to_owned()),
    ]
}

const LOGIN: [&str; 3] = ["harness", "account", "window"];

#[test]
#[ignore = "needs the services"]
fn every_metric_outputs_the_types_its_definition_declares() {
    let ch = connect();
    for def in scry_feature_quota::metrics() {
        assert_column_types(&ch, &def);
    }
}

#[test]
#[ignore = "needs the services"]
fn every_metric_reads_only_its_tenant() {
    let defs: Vec<_> = scry_feature_quota::metrics().collect();
    let metrics: Vec<_> = defs
        .iter()
        .map(|def| MetricFixture {
            def,
            write: write_quota,
        })
        .collect();
    assert_metrics_read_only_their_tenant(&sets(), range(), &metrics);
}

// The samples are read from the rate's lookback before the range, and the facets that name a
// rollout sample's account from an hour before that to an hour past the range. A dimension is
// computed after the window functions that rate each reading, so no filter reaches a read.
#[test]
#[ignore = "needs the services"]
fn every_metric_limits_each_read_and_filters_its_samples_read() {
    const READS: &[(&str, Bound)] = &[
        (
            "core_quota_sample",
            Bound::Within {
                before: TimeDelta::hours(5),
                after: TimeDelta::zero(),
            },
        ),
        (
            "core_llm_call_otel",
            Bound::Within {
                before: TimeDelta::hours(6),
                after: TimeDelta::hours(1),
            },
        ),
    ];
    let pushdown = Pushdown {
        reads: READS,
        tenant_only: &[],
        filter: None,
    };
    let defs: Vec<_> = scry_feature_quota::metrics().collect();
    let metrics: Vec<_> = defs
        .iter()
        .map(|def| MetricPushdown {
            def,
            write: write_quota,
            pushdown: &pushdown,
            read_count: ReadCount::Any,
        })
        .collect();
    assert_filters_reach_the_reads(&sets(), &metrics);
}

// Each login is a series of its own, never pooled; a reading polled twice is one sample; runway
// runs from the period's readings since the reset; a rollout sample takes its session's account.
#[test]
#[ignore = "needs the services"]
fn each_login_has_its_own_latest_reading_and_runway() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_quota(&ch, tenant);
    let reader = ch.reading(tenant);

    assert_eq!(
        values(&rows(&reader, "quota.used_percent", &LOGIN, None)),
        [
            (
                login("claude-code", Some("acct-a"), "five_hour"),
                Some(25.0)
            ),
            (
                login("claude-code", Some("acct-b"), "five_hour"),
                Some(60.0)
            ),
            (login("codex", Some("acct-c"), "seven_day"), Some(11.0)),
            (login("codex", None, "seven_day"), Some(20.0)),
        ]
    );
    // Account a: 20 points an hour since its reset, 75 left; b: 20 an hour, 40 left; c: 1 an hour,
    // 89 left; the lone Codex reading has no rate.
    assert_eq!(
        values(&rows(&reader, "quota.runway_hours", &LOGIN, None)),
        [
            (
                login("claude-code", Some("acct-a"), "five_hour"),
                Some(3.75)
            ),
            (login("claude-code", Some("acct-b"), "five_hour"), Some(2.0)),
            (login("codex", Some("acct-c"), "seven_day"), Some(89.0)),
            (login("codex", None, "seven_day"), None),
        ]
    );
    // Account a runs out 15 minutes before its 11:00 reset; b exactly at its 09:00 reset.
    assert_eq!(
        values(&rows(&reader, "quota.runway_margin_seconds", &LOGIN, None))[..2],
        [
            (
                login("claude-code", Some("acct-a"), "five_hour"),
                Some(-900.0)
            ),
            (login("claude-code", Some("acct-b"), "five_hour"), Some(0.0)),
        ]
    );
    // Account a's window resets at 11:00, in Unix seconds.
    assert_eq!(
        values(&rows(&reader, "quota.resets_at", &LOGIN, None))[0],
        (
            login("claude-code", Some("acct-a"), "five_hour"),
            Some(1_767_265_200.0)
        )
    );
    // Five readings of account a's five-hour window: the 02:00 snapshot counts once.
    let samples: Vec<u64> = rows(&reader, "quota.used_percent", &LOGIN, None)
        .iter()
        .map(|row| row.samples)
        .collect();
    assert_eq!(samples, [5, 2, 2, 1]);
    // The email comes from the account's OTel call; a row keeps the definition's dimension order.
    assert_eq!(
        values(&rows(
            &reader,
            "quota.used_percent",
            &["account", "window", "email"],
            None
        ))[0]
            .0,
        [
            Some("acct-a".to_owned()),
            Some("a@example.com".to_owned()),
            Some("five_hour".to_owned())
        ]
    );
    // 1,200 cents, as nano-dollars.
    assert_eq!(
        values(&rows(
            &reader,
            "quota.extra_usage_spent",
            &["account", "billing_kind"],
            None
        )),
        [(
            vec![Some("acct-a".to_owned()), Some("overflow".to_owned())],
            Some(12_000_000_000.0)
        )]
    );
}

// A reading is its account's person's; an account no one names is no one's.
#[test]
#[ignore = "needs the services"]
fn a_reading_is_its_accounts_persons() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let person = "00000000-0000-4000-8000-0000000000aa";
    add_account_person(tenant, "acct-a", person);
    write_quota(&ch, tenant);

    assert_eq!(
        values(&rows(
            &ch.reading(tenant),
            "quota.used_percent",
            &["account", "window", "person_id"],
            None
        ))[..2],
        [
            (
                vec![
                    Some("acct-a".to_owned()),
                    Some(person.to_owned()),
                    Some("five_hour".to_owned())
                ],
                Some(25.0)
            ),
            (
                vec![
                    Some("acct-b".to_owned()),
                    None,
                    Some("five_hour".to_owned())
                ],
                Some(60.0)
            ),
        ]
    );
}

/// `tenant`'s runway at each hour of 2026-01-01, by (account, window, hour), as read by `ch`.
fn hourly_runway(ch: &ClickHouse, tenant: TenantId) -> impl Fn(&str, &str, u32) -> Option<f64> {
    let hourly = rows(
        &ch.reading(tenant),
        "quota.runway_hours",
        &["account", "window"],
        Some("1h"),
    );
    move |account, window, hour| {
        hourly
            .iter()
            .find(|row| {
                row.dimensions[0].as_deref() == Some(account)
                    && row.dimensions[1].as_deref() == Some(window)
                    && row.start == range().start() + TimeDelta::hours(hour.into())
            })
            .expect("a bucket per hour")
            .values[0]
    }
}

// The reset at 05:00 starts a new period, so the 06:00 reading has no rate across it.
#[test]
#[ignore = "needs the services"]
fn a_reset_inside_the_range_starts_the_rate_over() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_quota(&ch, tenant);
    let runway = hourly_runway(&ch, tenant);
    let at_hour = |hour| runway("acct-a", "five_hour", hour);
    // The 02:00 fetch read twice is one reading, with the cache's share and reset, so its period
    // doesn't split: at 02:00, 20 points an hour since 01:00, 70 left; at 03:00, 50 left.
    assert_eq!(at_hour(2), Some(3.5));
    assert_eq!(at_hour(3), Some(2.5));
    assert_eq!(at_hour(6), None);
    assert_eq!(at_hour(7), Some(3.75));
}

// A reset that moves by more than 60 s, or a window that opens, starts a period even while the
// share rises; a few seconds' jitter doesn't; and the rate reads only a period's last 5 hours.
#[test]
#[ignore = "needs the services"]
fn a_moved_reset_starts_a_period_and_the_rate_reads_5_hours() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let week = "'2026-01-08 00:00:00'";
    let samples = [
        // Account d's five-hour window: 10%, 20% and 30% from 01:00, its reset jittering by
        // seconds; then 40% at 06:00 and 60% at 07:00 with a reset moved to 10:00.
        claude(
            1,
            "'acct-d'",
            "five_hour",
            "1000",
            "'2026-01-01 05:00:00'",
            "2026-01-01 01:00:00",
        ),
        claude(
            2,
            "'acct-d'",
            "five_hour",
            "2000",
            "'2026-01-01 05:00:03'",
            "2026-01-01 02:00:00",
        ),
        claude(
            3,
            "'acct-d'",
            "five_hour",
            "3000",
            "'2026-01-01 05:00:01'",
            "2026-01-01 03:00:00",
        ),
        claude(
            4,
            "'acct-d'",
            "five_hour",
            "4000",
            "'2026-01-01 10:00:00'",
            "2026-01-01 06:00:00",
        ),
        claude(
            5,
            "'acct-d'",
            "five_hour",
            "6000",
            "'2026-01-01 10:00:00'",
            "2026-01-01 07:00:00",
        ),
        // Account d's seven-day window: not open at 01:00, then 10% at 02:00 and 20% at 03:00.
        claude(
            6,
            "'acct-d'",
            "seven_day",
            "0",
            "NULL",
            "2026-01-01 01:00:00",
        ),
        claude(
            7,
            "'acct-d'",
            "seven_day",
            "1000",
            week,
            "2026-01-01 02:00:00",
        ),
        claude(
            8,
            "'acct-d'",
            "seven_day",
            "2000",
            week,
            "2026-01-01 03:00:00",
        ),
        // Account f's seven-day window, one period: 0% at 01:00, 12% at 04:00, 16% at 08:00.
        claude(9, "'acct-f'", "seven_day", "0", week, "2026-01-01 01:00:00"),
        claude(
            10,
            "'acct-f'",
            "seven_day",
            "1200",
            week,
            "2026-01-01 04:00:00",
        ),
        claude(
            11,
            "'acct-f'",
            "seven_day",
            "1600",
            week,
            "2026-01-01 08:00:00",
        ),
    ];
    write_samples(&ch, &samples.map(|sample| sample.values(tenant)));
    let runway = hourly_runway(&ch, tenant);

    // The jitter keeps one period: 10 points an hour since 01:00.
    assert_eq!(runway("acct-d", "five_hour", 2), Some(8.0));
    assert_eq!(runway("acct-d", "five_hour", 3), Some(7.0));
    // The moved reset starts one: no rate at 06:00, then 20 points an hour, 40 left.
    assert_eq!(runway("acct-d", "five_hour", 6), None);
    assert_eq!(runway("acct-d", "five_hour", 7), Some(2.0));
    // The window opening starts one: no rate at 02:00, then 10 points an hour, 80 left.
    assert_eq!(runway("acct-d", "seven_day", 2), None);
    assert_eq!(runway("acct-d", "seven_day", 3), Some(8.0));
    // At 08:00 the rate runs from 04:00, 1 point an hour with 84 left, not from 01:00.
    assert_eq!(runway("acct-f", "seven_day", 8), Some(84.0));
}

#[test]
#[ignore = "needs the services"]
fn runway_uses_the_times_and_periods_of_known_shares() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let mut samples = Vec::new();
    for account in ["'acct-a'", "NULL"] {
        for (window, reset) in [
            ("five_hour", "'2026-01-01 05:00:00'"),
            ("seven_day", "NULL"),
        ] {
            for (used, fetched_at) in [
                ("NULL", "2026-01-01 01:00:00"),
                ("0", "2026-01-01 02:00:00"),
                ("2000", "2026-01-01 03:00:00"),
            ] {
                let event = u32::try_from(samples.len() + 1).expect("twelve readings");
                samples
                    .push(claude(event, account, window, used, reset, fetched_at).values(tenant));
            }
        }
    }
    write_samples(&ch, &samples);
    let readings = ch.reading(tenant).fetch_rows(&latest_readings(range()));
    assert_eq!(readings.len(), 4);
    for reading in readings {
        // The rise from zero to 20% took one hour, leaving four hours at that rate.
        assert_eq!(reading.used_percent, Some(20.0));
        assert_eq!(reading.runway_hours, Some(4.0));
    }
    // A fall from 20% to 10% starts a new period even with a missing share between them.
    let sample = |event, used, fetched_at| {
        claude(event, "'acct-a'", "seven_day", used, "NULL", fetched_at).values(tenant)
    };
    write_samples(
        &ch,
        &[
            sample(13, "NULL", "2026-01-01 04:00:00"),
            sample(14, "1000", "2026-01-01 05:00:00"),
            sample(15, "2000", "2026-01-01 06:00:00"),
        ],
    );
    let runway = hourly_runway(&ch, tenant);
    assert_eq!(runway("acct-a", "seven_day", 4), None);
    assert_eq!(runway("acct-a", "seven_day", 5), None);
    assert_eq!(runway("acct-a", "seven_day", 6), Some(8.0));
}

/// Account c has no reporting sessions. Its high at 01:00 is 15.0005 s old at the
/// dip, past the cutoff within the same millisecond. Account d has two sessions.
fn write_concurrent_readings(ch: &ClickHouse, tenant: TenantId) {
    const INSERT: &str = "INSERT INTO core_quota_sample \
        (tenant_id, event_id, ts, stream, harness, session_id, account, window, \
         used_basis_points, resets_at, fetched_at, source) \
        WITH {tenant:UUID} AS owner, toDateTime64(concat('2026-01-01 ', stamp), 9, 'UTC') AS fetched \
        SELECT owner, sipHash128(owner, ifNull(reporter, 0), stamp), fetched, 'codex.quota', 'codex', \
            if(isNull(reporter), NULL, sipHash128(owner, reporter)), \
            if(isNull(reporter), 'acct-c', 'acct-d'), 'seven_day', used, \
            toDateTime64('2026-01-05 00:00:00', 9, 'UTC') + toIntervalSecond(drift), \
            fetched, if(isNull(reporter), 'app_server', 'rollout') \
        FROM VALUES('reporter Nullable(UInt8), used Nullable(UInt16), drift UInt8, stamp String', \
            (NULL, 0, 0, '01:00:00'), \
            (NULL, 500, 0, '01:00:00.000001'), \
            (NULL, 0, 0, '01:00:00.000002'), \
            (NULL, 300, 0, '01:00:14'), \
            (NULL, 200, 0, '01:00:15.000501'), \
            (NULL, 300, 0, '01:30:00.000001'), \
            (NULL, 200, 0, '01:30:00.000002'), \
            (NULL, 300, 0, '01:59:40.000900'), \
            (NULL, 200, 0, '01:59:55'), \
            (NULL, 300, 0, '01:59:56'), \
            (NULL, 200, 0, '01:59:57'), \
            (NULL, 300, 0, '01:59:58'), \
            (NULL, 200, 0, '01:59:59'), \
            (NULL, 400, 0, '02:00:00'), \
            (NULL, 300, 0, '03:00:00'), \
            (NULL, 200, 0, '03:00:01'), \
            (NULL, 100, 0, '03:00:02'), \
            (NULL, 500, 0, '04:00:02'), \
            (NULL, 700, 0, '05:59:45'), \
            (NULL, 600, 0, '06:00:00'), \
            (NULL, 900, 0, '07:59:59'), \
            (NULL, 800, 1, '08:00:00'), \
            (NULL, 900, 0, '08:59:58'), \
            (NULL, NULL, 0, '08:59:59'), \
            (NULL, 800, 0, '09:00:00'), \
            (1, 600, 0, '01:00:00'), \
            (1, 900, 0, '01:59:59'), \
            (2, 800, 1, '02:00:00'), \
            (2, 1000, 1, '03:59:59'), \
            (2, 900, 0, '04:00:00'), \
            (2, 1200, 0, '05:59:59'), \
            (1, 1100, 61, '06:00:00'))";
    ch.run(INSERT, &[("tenant", tenant.to_string())]);
}

#[test]
#[ignore = "needs the services"]
fn codex_readings_a_point_apart_in_quick_succession_keep_the_rate() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_concurrent_readings(&ch, tenant);
    let runway = hourly_runway(&ch, tenant);
    let at_hour = |hour| runway("acct-c", "seven_day", hour);

    // Four points in one hour, then four points in one hour from the new low of 1%.
    assert_eq!(at_hour(2), Some(24.0));
    assert_eq!(at_hour(3), None);
    assert_eq!(at_hour(4), Some(23.75));
    assert_eq!(at_hour(6), None);
    assert_eq!(at_hour(8), None);
    assert_eq!(at_hour(9), None);
}

#[test]
#[ignore = "needs the services"]
fn concurrent_codex_sessions_can_disagree_on_the_share_and_reset_time() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_concurrent_readings(&ch, tenant);
    let runway = hourly_runway(&ch, tenant);
    // A one-second reset shift keeps the rate only across sessions. A 61-second shift starts over.
    assert_eq!(runway("acct-d", "seven_day", 2), Some(46.0));
    assert_eq!(runway("acct-d", "seven_day", 4), None);
    assert_eq!(runway("acct-d", "seven_day", 6), None);
}

#[test]
#[ignore = "needs the services"]
fn a_dip_without_an_account_keeps_the_rate_only_for_the_same_session() {
    const INSERT: &str = "INSERT INTO core_quota_sample \
        (tenant_id, event_id, ts, stream, harness, session_id, window, used_basis_points, \
         resets_at, fetched_at, source) \
        WITH {tenant:UUID} AS owner, toDateTime64(concat('2026-01-01 ', stamp), 9, 'UTC') AS fetched \
        SELECT owner, sipHash128(owner, reporter, stamp), fetched, 'codex.quota', 'codex', \
            sipHash128(owner, reporter), 'seven_day', used, \
            toDateTime64('2026-01-05 00:00:00', 9, 'UTC'), fetched, 'rollout' \
        FROM VALUES('reporter UInt8, used UInt16, stamp String', \
            (7, 600, '01:00:00'), (7, 900, '01:59:59'), (7, 800, '02:00:00'), \
            (7, 1000, '03:59:59'), (8, 900, '04:00:00'), \
            (8, 1200, '05:59:59'), (7, 1200, '05:59:59'), (8, 1100, '06:00:00'))";
    let ch = connect();
    let tenant = ch.new_tenant();
    ch.run(INSERT, &[("tenant", tenant.to_string())]);
    let hourly = rows(
        &ch.reading(tenant),
        "quota.runway_hours",
        &["account", "window"],
        Some("1h"),
    );
    let runway = |hour| {
        hourly
            .iter()
            .find(|row| row.start == range().start() + TimeDelta::hours(hour))
            .expect("a bucket per hour")
            .values[0]
    };
    // The first dip stays in session 7. The next changes sessions and the last
    // follows a snapshot shared by both, so neither proves a common account.
    assert_eq!(runway(2), Some(46.0));
    assert_eq!(runway(4), None);
    assert_eq!(runway(6), None);
}

// A reset moved by 59 s keeps the period, and one moved by 61 s starts one, even while the share
// rises.
#[test]
#[ignore = "needs the services"]
fn a_reset_moved_by_more_than_60_s_starts_a_period() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let samples = [
        ("1000", "'2026-01-01 05:00:00'", "2026-01-01 01:00:00"),
        ("2000", "'2026-01-01 05:00:59'", "2026-01-01 02:00:00"),
        ("3000", "'2026-01-01 05:02:00'", "2026-01-01 03:00:00"),
        ("4000", "'2026-01-01 05:02:00'", "2026-01-01 04:00:00"),
    ];
    write_samples(
        &ch,
        &samples
            .into_iter()
            .zip(1..)
            .map(|((used, resets_at, fetched_at), event)| {
                claude(event, "'acct-g'", "five_hour", used, resets_at, fetched_at).values(tenant)
            })
            .collect::<Vec<_>>(),
    );
    let runway = hourly_runway(&ch, tenant);

    // 10 points an hour since 01:00; then no rate at 03:00; then 10 points an hour, 60 left.
    assert_eq!(runway("acct-g", "five_hour", 2), Some(8.0));
    assert_eq!(runway("acct-g", "five_hour", 3), None);
    assert_eq!(runway("acct-g", "five_hour", 4), Some(6.0));
}

// A rollout sample takes its session's latest account at or before its fetch, else the first
// after, so a `/login` inside a session moves its later samples to the new account.
#[test]
#[ignore = "needs the services"]
fn a_rollout_sample_takes_its_sessions_account_at_its_fetch() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let session = id_literal_for(tenant, 30);
    let snapshot = |event, used, fetched_at| {
        Sample {
            event,
            harness: "codex",
            session: &session,
            account: "NULL",
            window: "seven_day",
            used,
            resets_at: "'2026-01-05 00:00:00'",
            fetched_at,
            source: "rollout",
            extra_cents: "NULL",
        }
        .values(tenant)
    };
    write_samples(
        &ch,
        &[
            snapshot(1, "500", "2026-01-01 06:05:00"),
            snapshot(2, "600", "2026-01-01 06:30:00"),
            snapshot(3, "700", "2026-01-01 06:55:00"),
        ],
    );
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, account) \
             VALUES ('{tenant}', {}, '2026-01-01 06:10:00', 'codex.otel', {session}, 'acct-x'), \
             ('{tenant}', {}, '2026-01-01 06:50:00', 'codex.otel', {session}, 'acct-y')",
            id_literal_for(tenant, 4),
            id_literal_for(tenant, 5),
        ),
        &[],
    );

    // 06:05 is before the first call, so account x; 06:30 is x's; 06:55 follows y's call.
    let used = rows(&ch.reading(tenant), "quota.used_percent", &LOGIN, None);
    assert_eq!(
        values(&used),
        [
            (login("codex", Some("acct-x"), "seven_day"), Some(6.0)),
            (login("codex", Some("acct-y"), "seven_day"), Some(7.0)),
        ]
    );
    assert_eq!(
        used.iter().map(|row| row.samples).collect::<Vec<_>>(),
        [2, 1]
    );
}

// The Codex poll can store an empty account, which names no account.
#[test]
#[ignore = "needs the services"]
fn an_empty_account_is_unknown_unless_its_session_names_one() {
    let ch = connect();
    let tenant = ch.new_tenant();
    // A polled sample with an empty account and no session.
    let polled = Sample {
        event: 1,
        harness: "codex",
        session: "NULL",
        account: "''",
        window: "seven_day",
        used: "1000",
        resets_at: "'2026-01-05 00:00:00'",
        fetched_at: "2026-01-01 06:00:00",
        source: "app_server",
        extra_cents: "NULL",
    };
    // A rollout sample with an empty account in a session whose OTel call names acct-z.
    let session = id_literal_for(tenant, 9);
    let rollout = Sample {
        event: 2,
        harness: "codex",
        session: &session,
        account: "''",
        window: "seven_day",
        used: "2000",
        resets_at: "'2026-01-05 00:00:00'",
        fetched_at: "2026-01-01 06:30:00",
        source: "rollout",
        extra_cents: "NULL",
    };
    write_samples(&ch, &[polled.values(tenant), rollout.values(tenant)]);
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, account) \
             VALUES ('{tenant}', {}, '2026-01-01 06:29:00', 'codex.otel', {session}, 'acct-z')",
            id_literal_for(tenant, 30)
        ),
        &[],
    );
    assert_eq!(
        values(&rows(
            &ch.reading(tenant),
            "quota.used_percent",
            &LOGIN,
            None
        )),
        [
            (login("codex", Some("acct-z"), "seven_day"), Some(20.0)),
            (login("codex", None, "seven_day"), Some(10.0)),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn the_latest_readings_name_each_windows_last_reading() {
    let ch = connect();
    let tenant = ch.new_tenant();
    write_quota(&ch, tenant);
    let readings: Vec<LatestReading> = ch.reading(tenant).fetch_rows(&latest_readings(range()));
    let a = &readings[0];
    assert_eq!(
        (a.harness.as_str(), a.account.as_deref(), a.window.as_str()),
        ("claude-code", Some("acct-a"), "five_hour")
    );
    assert_eq!(a.email.as_deref(), Some("a@example.com"));
    assert_eq!(a.used_percent, Some(25.0));
    assert_eq!(a.runway_hours, Some(3.75));
    assert_eq!(a.resets_at, Some(at("2026-01-01T11:00:00Z")));
    assert_eq!(a.fetched_at, at("2026-01-01T07:00:00Z"));
    assert_eq!(readings.len(), 4, "no reading of the extra-usage counter");
}

// Account a's extra usage was on at 01:00 and 02:00, then off from 03:00 (read twice by two polls)
// to 04:00 at its organisation's spend limit; account b's was on at both its readings, so it held
// since before the range.
#[test]
#[ignore = "needs the services"]
fn the_extra_usage_state_names_its_reason_and_since_when() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let on = "true, NULL, false, false, NULL, 'USD'";
    let off = "false, 'org_level_disabled_until', true, false, NULL, 'USD'";
    let reading = |event, account: &str, window: &str, fetched_at: &str, state: &str| {
        format!(
            "('{tenant}', {}, '{fetched_at}', 'claude-code.quota', 'claude-code', NULL, \
              '{account}', '{window}', '{fetched_at}', 'cached_usage', {state})",
            id_literal_for(tenant, event)
        )
    };
    let readings = [
        reading(1, "acct-a", "extra_usage", "2026-01-01 01:00:00", on),
        reading(2, "acct-a", "extra_usage", "2026-01-01 02:00:00", on),
        reading(3, "acct-a", "extra_usage", "2026-01-01 03:00:00", off),
        reading(4, "acct-a", "extra_usage", "2026-01-01 03:00:00", off),
        reading(5, "acct-a", "extra_usage", "2026-01-01 04:00:00", off),
        reading(6, "acct-a", "five_hour", "2026-01-01 05:00:00", on),
        reading(7, "acct-b", "extra_usage", "2026-01-01 02:00:00", on),
        reading(8, "acct-b", "extra_usage", "2026-01-01 03:00:00", on),
    ];
    ch.run(
        &format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, fetched_at, source, claude_code_extra_usage_is_enabled, \
             claude_code_extra_usage_disabled_reason, \
             claude_code_extra_usage_is_spend_limit_reached, \
             claude_code_extra_usage_is_user_disabled, \
             claude_code_extra_usage_monthly_limit_cents, claude_code_extra_usage_currency) \
             VALUES {}",
            readings.join(", ")
        ),
        &[],
    );

    let states: Vec<ExtraUsageState> = ch.reading(tenant).fetch_rows(&extra_usage_states(range()));
    let state = |account: &str, is_enabled, disabled_reason: Option<&str>, since, fetched_at| {
        ExtraUsageState {
            account: Some(account.to_owned()),
            is_enabled: Some(is_enabled),
            disabled_reason: disabled_reason.map(str::to_owned),
            is_spend_limit_reached: Some(!is_enabled),
            is_user_disabled: Some(false),
            monthly_limit_cents: None,
            currency: Some("USD".to_owned()),
            since,
            fetched_at: at(fetched_at),
        }
    };
    assert_eq!(
        states,
        [
            state(
                "acct-a",
                false,
                Some("org_level_disabled_until"),
                Some(at("2026-01-01T03:00:00Z")),
                "2026-01-01T04:00:00Z",
            ),
            state("acct-b", true, None, None, "2026-01-01T03:00:00Z"),
        ]
    );
}
