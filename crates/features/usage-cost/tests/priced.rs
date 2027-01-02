//! The priced call lines and the metrics over them against the migrated stores
//! (`just test-int scry-feature-usage-cost`): estimated cost, prices by day, prompt size, speed,
//! tier and region, iterations, billing kinds, people, seeding, and each metric's values. Each
//! test makes random tenants and model ids, so tests share the worktree's test database.

use scry_count::{PriceCatalog, PriceSpeed, PromptTier, TokenBucket, price_catalog};
use scry_feature_usage_cost::{Identity, WorkGrouping, model_rule_statement, seed_statements};
use scry_query::test_util::metric_query;
use scry_query::{
    CompiledQuery, Param, ParamValue, SpendBasis, TenantCondition, TimeRange, host_person_join_sql,
};
use scry_schema::{HostId, Person, PersonId, TenantId};
use scry_store::test_util::{
    DedicatedDatabase, HttpClickHouse as ClickHouse, TestStores, assert_reads_are_keyed,
    id_literal as id, key_conditions, random, site_tenant,
};

#[path = "support/metric_defs.rs"]
mod metric_defs;

use metric_defs::{at, connect, lines, lines_query, metric_def, reload_prices, seed_prices, sets};

/// Runs `f` on a runtime, for the Postgres writes a test makes.
fn block_on<T>(f: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(f)
}

/// A model id no other test prices.
fn model(name: &str) -> String {
    format!("{name}-{:x}", random())
}

/// A supplement of one model `id`, matched by its id alone, with `fields` (TOML lines) and one
/// standard base price row of `prices` (TOML lines).
fn supplement(id: &str, fields: &str, prices: &str) -> PriceCatalog {
    PriceCatalog::parse(
        &format!(
            r#"[[model]]
id = "{id}"
equals = ["{id}"]
source = "https://example.com"
read_on = "2026-11-04"
{fields}
[[model.price]]
speed = "standard"
prompt_tier = "base"
{prices}
"#
        ),
        "[]",
    )
    .expect("parses")
}

/// The rows of the metric `id` for `tenant` over `start`..`end`, by `bucket` (`None` for
/// totals), as the registry compiles it: start, dimensions (`""` for unknown), then value. A
/// bucket with no samples, which the series fills, and a value of nothing (a ratio over no
/// tokens) are left out: scry-query's tests cover both. An empty dimension panics, so records
/// that write `''` in place of null fail.
fn metric(
    ch: &ClickHouse,
    tenant: TenantId,
    id: &str,
    (start, end): (&str, &str),
    bucket: Option<&str>,
) -> Vec<String> {
    let def = metric_def(id);
    let range = TimeRange::new(at(start), at(end)).expect("a valid range");
    metric_defs::store_checked(ch, tenant);
    ch.reading(tenant)
        .fetch_rows(
            &def.compile(&metric_query(range, bucket, &[]))
                .expect("compiles")
                .query,
        )
        .into_iter()
        .filter(|row| row.samples > 0)
        .filter_map(|row| {
            let [value] = *row.values else {
                panic!("{id} has one value");
            };
            let dimensions: Vec<&str> = row
                .dimensions
                .iter()
                .map(|dimension| match dimension.as_deref() {
                    Some("") => panic!("{id} spells an unknown dimension as '' rather than null"),
                    dimension => dimension.unwrap_or_default(),
                })
                .collect();
            value.map(|value| {
                format!(
                    "{}\t{}\t{value}",
                    row.start.format("%Y-%m-%d %H:%M:%S%.9f"),
                    dimensions.join("\t")
                )
            })
        })
        .collect()
}

/// Asserts that one of `plan`'s reads of `table` (a suffix of its qualified name) keeps to the
/// tenant and `key` in its primary-key condition.
fn assert_a_read_keeps_to(plan: &str, table: &str, key: &str) {
    let conditions: Vec<&str> = key_conditions(plan)
        .into_iter()
        .filter(|(read, _)| read.ends_with(table))
        .map(|(_, condition)| condition)
        .collect();
    assert!(
        conditions
            .iter()
            .any(|condition| condition.contains("tenant_id in") && condition.contains(key)),
        "{table}: {conditions:?}\n{plan}"
    );
}

/// Runs `statement` as `tenant`'s, in the people tables ClickHouse's `core_people` reads at each
/// query.
fn write_people(tenant: TenantId, statement: &scry_query::Statement) {
    block_on(async {
        let stores = TestStores::migrated_for(&sets()).await;
        stores
            .postgres
            .execute(tenant, statement)
            .await
            .expect("writes the people");
    });
}

/// Adds `tenant`'s person `name` with `identities`, and returns their id.
fn add_person(tenant: TenantId, name: &str, identities: &[Identity]) -> PersonId {
    let person_id = PersonId::from_uuid(uuid::Uuid::from_u128(random()));
    write_people(
        tenant,
        &scry_feature_usage_cost::add_person(
            person_id,
            &name.parse::<Person>().expect("a valid name"),
            identities,
        ),
    );
    person_id
}

/// The host whose id is `n`.
fn host_id(n: u128) -> HostId {
    HostId::from_uuid(uuid::Uuid::from_u128(n))
}

#[test]
#[ignore = "needs the services"]
fn claude_code_calls_cost_what_claude_code_reported_to_the_nano_dollar() {
    let ch = connect();
    seed_prices(&ch, price_catalog());
    let tenant = ch.new_tenant();
    // Ten Haiku 5.5 requests Claude Code 2.1.312 made: uncached input, cache read, 5-minute write,
    // 1-hour write, output, and OTel's `cost_usd` in n$.
    let vectors: [(u64, u64, u64, u64, u64, u64); 10] = [
        (2, 13_414, 0, 6_416, 183, 1_509_040),
        (2, 19_830, 4_530, 0, 245, 887_250),
        (2, 24_360, 348, 0, 58, 316_300),
        (2, 13_414, 0, 8_621, 195, 1_956_040),
        (2, 22_035, 2_468, 0, 723, 890_550),
        (2, 24_503, 762, 0, 120, 400_480),
        (2, 25_265, 159, 0, 120, 332_725),
        (2, 25_424, 159, 0, 120, 334_315),
        (2, 25_583, 159, 0, 120, 335_905),
        (2, 25_742, 159, 0, 104, 329_495),
    ];
    let rows: Vec<_> = vectors
        .iter()
        .zip(1..)
        .map(|(&(input, read, w5, w1, out, _), n)| {
            format!(
                "('{tenant}', {}, '2026-10-28 12:00:{n:02}', 'claude-code.transcript', \
                 'claude-haiku-5-5', {input}, {read}, {w5}, {w1}, {out})",
                id(n)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, \
             input_uncached, cache_read, cache_write_5m, cache_write_1h, output) VALUES {}",
            rows.join(", ")
        ),
        &[],
    );

    let costs = lines(
        &ch,
        tenant,
        "ts, cost_estimated_nano_usd",
        "2026-10-28T12:00:00Z",
        "2026-10-28T12:01:00Z",
    );
    let expected: Vec<_> = vectors
        .iter()
        .zip(1..)
        .map(|(v, n)| format!("2026-10-28 12:00:{n:02}.000000000\t{}", v.5))
        .collect();
    assert_eq!(costs, expected);
}

#[test]
#[ignore = "needs the services"]
fn claude_opus_5_5_is_priced_at_its_own_rates_never_opus_5s() {
    let ch = connect();
    seed_prices(&ch, price_catalog());
    let tenant = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, \
             input_uncached, output) VALUES ('{tenant}', {}, '2026-11-01 00:00:00', \
             'claude-code.transcript', 'claude-opus-5-5', 1000000, 0)",
            id(1)
        ),
        &[],
    );
    // A million uncached input tokens: $4 at Opus 5.5's rate, never Opus 5's $5.
    assert_eq!(
        lines(
            &ch,
            tenant,
            "priced_model, cost_estimated_nano_usd",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        ["claude-opus-5-5\t4000000000"]
    );
}

#[test]
#[ignore = "needs the services"]
fn gemini_helium_prices_only_the_documented_antigravity_names_from_launch() {
    let ch = connect();
    seed_prices(&ch, price_catalog());
    let tenant = ch.new_tenant();
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse placeholder, not a format argument"
    )]
    ch.run(
        "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, requested_model, \
             input_uncached, cache_read, output) \
         SELECT {tenant_id:UUID}, toFixedString(toString(n), 16), \
             toDateTime('2026-12-17 23:59:59', 'UTC') + n, 'antigravity.transcript', \
             requested, uncached, cached, generated \
         FROM values('n UInt8, requested String, uncached UInt64, cached UInt64, generated UInt64', \
             (0, 'gemini-helium-high', 100, 2000, 30), \
             (1, 'gemini-helium', 100, 0, 0), \
             (2, 'gemini-helium-low', 0, 1000, 0), \
             (3, 'gemini-helium-medium', 0, 0, 30), \
             (4, 'gemini-helium-high', 100, 2000, 30), \
             (5, 'gemini-helium-xhigh', 1, 1, 1), \
             (6, 'gemini-helium-minimal', 100, 2000, 30), \
             (7, 'gemini-helium-high-preview', 100, 2000, 30))",
        &[("tenant_id", tenant.to_string())],
    );

    // High costs 100 × 1,500 uncached + 2,000 × 75 cached + 30 × 7,500 output in nano-dollars.
    assert_eq!(
        lines(
            &ch,
            tenant,
            "toDate(ts), requested_model, input_uncached, cache_read, output, billing_kind, \
             cost_estimated_nano_usd",
            "2026-12-17T23:59:59Z",
            "2026-12-19T00:00:00Z",
        ),
        [
            "2026-12-17\tgemini-helium-high\t100\t2000\t30\tunknown\t\\N",
            "2026-12-18\tgemini-helium\t100\t0\t0\tunknown\t150000",
            "2026-12-18\tgemini-helium-high\t100\t2000\t30\tunknown\t525000",
            "2026-12-18\tgemini-helium-high-preview\t100\t2000\t30\tunknown\t\\N",
            "2026-12-18\tgemini-helium-low\t0\t1000\t0\tunknown\t75000",
            "2026-12-18\tgemini-helium-medium\t0\t0\t30\tunknown\t225000",
            "2026-12-18\tgemini-helium-minimal\t100\t2000\t30\tunknown\t\\N",
            "2026-12-18\tgemini-helium-xhigh\t1\t1\t1\tunknown\t9075",
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_price_from_a_day_reprices_only_calls_on_or_after_it() {
    let ch = connect();
    let m = model("m-dated");
    let catalog = PriceCatalog::parse(
        &format!(
            r#"[[model]]
id = "{m}"
equals = ["{m}"]
source = "https://example.com"
read_on = "2026-11-04"
[[model.price]]
speed = "standard"
prompt_tier = "base"
output = "1"
"#
        ),
        "[]",
    )
    .expect("parses");
    seed_prices(&ch, &catalog);
    block_on(async {
        let stores = TestStores::migrated_for(&sets()).await;
        let price = scry_feature_usage_cost::add_price(scry_feature_usage_cost::NewPrice {
            model: m.parse().expect("a model id"),
            bucket: TokenBucket::Output,
            service_tier: String::new(),
            speed: PriceSpeed::Standard,
            region: String::new(),
            prompt_tier: PromptTier::Base,
            effective_from: "2026-06-01".parse().expect("a day"),
            nano_usd_per_mtok: 3_000_000_000,
        });
        stores
            .postgres
            .fetch(site_tenant(), &price)
            .await
            .expect("adds a price");
    });
    reload_prices(&ch);
    let tenant = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, output) \
             VALUES ('{tenant}', {}, '2026-05-31 23:59:59', 'codex.rollout', '{m}', 1000000), \
                    ('{tenant}', {}, '2026-06-01 00:00:00', 'codex.rollout', '{m}', 1000000)",
            id(1),
            id(2)
        ),
        &[],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "ts, cost_estimated_nano_usd",
            "2026-05-01T00:00:00Z",
            "2026-07-01T00:00:00Z"
        ),
        [
            "2026-05-31 23:59:59.000000000\t1000000000",
            "2026-06-01 00:00:00.000000000\t3000000000",
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_long_prompt_takes_the_long_rate_and_an_unpriced_bucket_leaves_the_cost_unknown() {
    let ch = connect();
    let m = model("m-tiered");
    let catalog = PriceCatalog::parse(
        &format!(
            r#"[[model]]
id = "{m}"
equals = ["{m}"]
long_prompt_above_tokens = 100
context_window_tokens = 1000
source = "https://example.com"
read_on = "2026-11-04"
[[model.price]]
speed = "standard"
prompt_tier = "base"
input_uncached = "1"
cache_read = "0.1"
[[model.price]]
speed = "standard"
prompt_tier = "long"
input_uncached = "2"
cache_read = "0.2"
"#
        ),
        "[]",
    )
    .expect("parses");
    seed_prices(&ch, &catalog);
    let tenant = ch.new_tenant();
    // 100 prompt tokens stay base, at $1 and $0.10 per million; 101 counting the cache read go
    // long, at $2 and $0.20; output has no price.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, \
             input_uncached, cache_read, output) VALUES \
             ('{tenant}', {}, '2026-11-01 00:00:01', 'codex.rollout', '{m}', 50, 50, 0), \
             ('{tenant}', {}, '2026-11-01 00:00:02', 'codex.rollout', '{m}', 50, 51, 0), \
             ('{tenant}', {}, '2026-11-01 00:00:03', 'codex.rollout', '{m}', 50, 0, 7)",
            id(1),
            id(2),
            id(3)
        ),
        &[],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "ts, prompt_tier, cost_estimated_nano_usd, context_window_tokens",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [
            "2026-11-01 00:00:01.000000000\tbase\t55000\t1000",
            "2026-11-01 00:00:02.000000000\tlong\t110200\t1000",
            "2026-11-01 00:00:03.000000000\tbase\t\\N\t1000",
        ]
    );
}

// A line carries its priced model's price in force for every bucket, whichever buckets it used,
// and nulls when no price is in force.
#[test]
#[ignore = "needs the services"]
fn a_line_carries_every_buckets_price_in_force_or_none() {
    let ch = connect();
    let (priced, unpriced) = (model("m-rates"), model("m-unpriced"));
    seed_prices(
        &ch,
        &supplement(
            &priced,
            "",
            "input_uncached = \"3\"\ncache_read = \"0.3\"\ncache_write_5m = \"3.75\"\n\
             cache_write_1h = \"6\"\noutput = \"15\"",
        ),
    );
    let tenant = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, \
             input_uncached, output) VALUES \
             ('{tenant}', {}, '2026-11-01 00:00:01', 'codex.rollout', '{priced}', 10, 20), \
             ('{tenant}', {}, '2026-11-01 00:00:02', 'codex.rollout', '{unpriced}', 10, 20)",
            id(1),
            id(2)
        ),
        &[],
    );
    metric_defs::store_checked(&ch, tenant);
    // The view alone carries the prices: the shared priced lines drop them once they are summed.
    let prices = lines_query(
        "ts, price_input_uncached_nano_usd_per_mtok, price_cache_read_nano_usd_per_mtok, \
         price_cache_write_5m_nano_usd_per_mtok, price_cache_write_1h_nano_usd_per_mtok, \
         price_output_nano_usd_per_mtok",
        "2026-11-01T00:00:00Z",
        "2026-11-02T00:00:00Z",
    );
    assert_eq!(
        ch.reading(tenant).fetch(&prices),
        [
            "2026-11-01 00:00:01.000000000\t3000000000\t300000000\t3750000000\t6000000000\t\
             15000000000",
            "2026-11-01 00:00:02.000000000\t\\N\t\\N\t\\N\t\\N\t\\N",
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn iterations_replace_the_calls_usage_each_at_its_own_model() {
    let ch = connect();
    seed_prices(&ch, price_catalog());
    let tenant = ch.new_tenant();
    // The call's top-level usage would price at Opus 5.5; its two iterations are what count.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model, \
             input_uncached, output) VALUES ('{tenant}', {}, '2026-11-01 00:00:00', \
             'claude-code.transcript', {}, 'claude-opus-5-5', 999, 999)",
            id(1),
            id(9)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, \
             session_id, parent_event_id, iteration, model, input_uncached, output) VALUES \
             ('{tenant}', {}, '2026-11-01 00:00:00', 'claude-code.transcript', {}, {}, 0, \
              'claude-haiku-5-5', 50000, 0), \
             ('{tenant}', {}, '2026-11-01 00:00:00', 'claude-code.transcript', {}, {}, 1, \
              NULL, 0, 1000000)",
            id(2),
            id(9),
            id(1),
            id(3),
            id(9),
            id(1)
        ),
        &[],
    );
    // 50,000 Haiku 5.5 input tokens at $0.10 per million, under its 100,000-token long-prompt
    // size; then an iteration with no model takes the call's: Opus 5.5 output at $20.
    assert_eq!(
        lines(
            &ch,
            tenant,
            "iteration, line_model, line_count, input_uncached, output, cost_estimated_nano_usd",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [
            "0\tclaude-haiku-5-5\t2\t50000\t0\t5000000",
            "1\tclaude-opus-5-5\t2\t0\t1000000\t20000000000",
        ]
    );
}

/// Writes `tenant`'s Claude Code sessions with a running total: 1, whose subagent is 2 and whose
/// total is ahead of the calls the two list, 3, whose total is behind its call, 4, a fork that counts
/// on from its parent's total, and 5, a fork that counts from zero, as its copied reply is older than
/// its count.
fn write_running_totals(ch: &ClickHouse, tenant: TenantId, m: &str) {
    let [root, child, behind, fork, own_fork] = [1, 2, 3, 4, 5].map(id);
    // The root's call, its subagent's, whose usage its iteration replaces, and a call of each other
    // session.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
                root_session_id, source_offset, served_model, input_uncached, cache_write_1h, output) VALUES \
             ('{tenant}', {}, '2026-11-01 09:00:00', 'claude-code.transcript', {root}, NULL, 100, '{m}', 10, 5, 5), \
             ('{tenant}', {}, '2026-11-01 09:05:00', 'claude-code.transcript', {child}, {root}, 900, '{m}', 1, 0, NULL), \
             ('{tenant}', {}, '2026-11-01 09:00:00', 'claude-code.transcript', {behind}, NULL, 100, '{m}', 50, 0, 5), \
             ('{tenant}', {}, '2026-11-01 09:00:00', 'claude-code.transcript', {fork}, NULL, 100, '{m}', 50, 0, 5), \
             ('{tenant}', {}, '2026-11-01 09:00:00', 'claude-code.transcript', {own_fork}, NULL, 100, '{m}', 50, 0, 5)",
            id(11),
            id(12),
            id(13),
            id(14),
            id(15),
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, \
                session_id, parent_event_id, iteration, model, input_uncached, output) VALUES \
             ('{tenant}', {}, '2026-11-01 09:05:00', 'claude-code.transcript', {child}, {}, 0, '{m}', 20, 2)",
            id(21),
            id(12),
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, native_id, harness, \
                root_session_id, relation) VALUES \
             ('{tenant}', {child}, '2026-11-01 09:05:00', 'claude-code.transcript', 'a', 'claude-code', {root}, 'subagent'), \
             ('{tenant}', {fork}, '2026-11-01 08:30:00', 'claude-code.transcript', 'f', 'claude-code', NULL, 'fork'), \
             ('{tenant}', {own_fork}, '2026-11-01 08:30:00', 'claude-code.transcript', 'o', 'claude-code', NULL, 'fork')"
        ),
        &[],
    );
    // The root's total by model and type, which grows from 09:00 and starts again at 10:00. The
    // model is named as a session of its 1M context names it.
    let totals: Vec<String> = (31..)
        .zip([
            (&root, 200, "09:00", "[1m]", "input", 40),
            (&root, 300, "09:00", "[1m]", "input", 200),
            (&root, 300, "09:00", "[1m]", "cache_write", 55),
            (&root, 300, "09:00", "[1m]", "cache_write_1h", 25),
            (&root, 300, "09:00", "[1m]", "output", 47),
            (&root, 400, "10:00", "[1m]", "input", 30),
            (&root, 400, "10:00", "-other", "output", 7),
            (&behind, 200, "09:00", "", "input", 30),
            (&behind, 200, "09:00", "", "output", 9),
            (&fork, 200, "08:00", "", "input", 900),
            (&own_fork, 200, "08:45", "", "input", 51),
            (&own_fork, 200, "08:45", "", "output", 5),
        ])
        .map(|(n, (session, offset, start, suffix, kind, value))| {
            format!(
                "('{tenant}', {}, '2027-01-01 00:00:00', 'claude-code.transcript', {session}, \
                 'cost-state.modelUsage', 'cumulative', true, '2026-11-01 {start}:00', {value}, \
                 map('model', '{m}{suffix}', 'type', '{kind}'), \
                 map('claude-code.source_offset', '{offset}'))",
                id(n)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_session_metric (tenant_id, event_id, ts, stream, session_id, metric, \
                temporality, is_monotonic, series_start, value, metric_attributes, attributes) \
             VALUES {}",
            totals.join(", ")
        ),
        &[],
    );
}

// Claude Code's running total of a session counts calls its transcripts don't list, so what it
// holds past the listed calls, its subagents' too, is a line of its own.
#[test]
#[ignore = "needs the services"]
fn a_running_totals_rest_is_a_line_of_its_own_that_no_count_of_calls_holds() {
    let ch = connect();
    let m = model("claude-m");
    seed_prices(
        &ch,
        &supplement(
            &m,
            "long_prompt_above_tokens = 100",
            r#"input_uncached = "1"
cache_write_5m = "2"
cache_write_1h = "4"
output = "10"
"#,
        ),
    );
    let tenant = ch.new_tenant();
    write_running_totals(&ch, tenant, &m);
    let unlisted = lines(
        &ch,
        tenant,
        "source, lower(hex(session_id)), ts, line_model, input_uncached, cache_read, \
         cache_write_5m, cache_write_1h, output, call_prompt_tokens, prompt_tier, \
         cost_estimated_nano_usd",
        DAY.0,
        DAY.1,
    );
    // 230 input tokens less the 30 listed, 50 writes of which 20 for an hour, and 40 output, over two
    // readings. None of them is one prompt, so the base prices apply.
    let at_last_call = |n: u32| format!("unlisted\t{}\t2026-11-01 09:00:00.000000000", session(n));
    assert_eq!(
        unlisted
            .iter()
            .filter(|line| line.starts_with("unlisted"))
            .collect::<Vec<_>>(),
        [
            &format!(
                "{}\t{m}-other\t0\t0\t0\t0\t7\t0\tbase\t\\N",
                at_last_call(1)
            ),
            &format!(
                "{}\t{m}[1m]\t30\t0\t0\t0\t0\t0\tbase\t30000",
                at_last_call(1)
            ),
            &format!(
                "{}\t{m}[1m]\t170\t0\t30\t20\t40\t0\tbase\t710000",
                at_last_call(1)
            ),
            &format!("{}\t{m}\t1\t0\t0\t0\t0\t0\tbase\t1000", at_last_call(5)),
        ]
    );
    let calls = metric(&ch, tenant, "usage.calls", DAY, None);
    assert_eq!(
        calls,
        [format!(
            "{TOTAL}\t{m}\tclaude-code\t\tunknown\t\t\t\t\trecorded\t5"
        )]
    );
    // A remainder without a price is no call without one, and its tokens are named.
    assert_eq!(
        metric(&ch, tenant, "usage.coverage", DAY, None),
        [format!("{TOTAL}\tpriced\t{m}\tclaude-code\t5")]
    );
    assert_eq!(
        metric(&ch, tenant, "usage.unpriced_tokens", DAY, None),
        [format!("{TOTAL}\t{m}-other\tclaude-code\t7")]
    );
}

/// A line of a Claude Code session's file that its running total is compared by.
enum TranscriptLine<'a> {
    /// A call: its time, its model, its input tokens and its output.
    Call(&'a str, &'a str, u64, u64),
    /// A reading of the total: when its count started, and each model's tokens of a type.
    Total(&'a str, &'a [(&'a str, &'a str, u64)]),
    /// A reply at a time, left out for a count its model can't have.
    Refused(&'a str),
}

/// Writes `lines` to the file of `tenant`'s session `session`, the first at the offset `first`.
fn write_transcript(
    ch: &ClickHouse,
    tenant: TenantId,
    session: u32,
    first: u32,
    lines: &[TranscriptLine<'_>],
) {
    for (line, offset) in lines.iter().zip((first..).step_by(100)) {
        let row = |n: u32| id(session * 100_000 + offset + n);
        let values = |columns: &str| format!("({columns}) VALUES ('{tenant}', {}", row(0));
        let of_session = format!("'claude-code.transcript', {}", id(session));
        let statement = match line {
            TranscriptLine::Call(at, model, input, output) => format!(
                "INSERT INTO core_llm_call {}, '{at}', {of_session}, {offset}, '{model}', {input}, {output})",
                values(
                    "tenant_id, event_id, ts, stream, session_id, source_offset, served_model, \
                     input_uncached, output"
                )
            ),
            TranscriptLine::Refused(at) => format!(
                "INSERT INTO core_uncounted_record {}, '{at}', {of_session}, {offset}, 'assistant', \
                 'implausible_tokens')",
                values(
                    "tenant_id, event_id, ts, stream, session_id, source_offset, record_kind, reason"
                )
            ),
            TranscriptLine::Total(start, counts) => {
                let points: Vec<String> = counts
                    .iter()
                    .zip(0..)
                    .map(|((model, kind, count), n)| {
                        format!(
                            "('{tenant}', {}, '2027-01-01 00:00:00', {of_session}, \
                             'cost-state.modelUsage', 'cumulative', true, '{start}', {count}, \
                             map('model', '{model}', 'type', '{kind}'), \
                             map('claude-code.source_offset', '{offset}'))",
                            row(n)
                        )
                    })
                    .collect();
                format!(
                    "INSERT INTO core_session_metric (tenant_id, event_id, ts, stream, session_id, \
                        metric, temporality, is_monotonic, series_start, value, metric_attributes, \
                        attributes) VALUES {}",
                    points.join(", ")
                )
            }
        };
        ch.run(&statement, &[]);
    }
}

/// `tenant`'s lines of what Claude Code's running totals hold past the listed calls: each one's
/// session, time, model, input tokens and output.
fn unlisted(ch: &ClickHouse, tenant: TenantId) -> Vec<String> {
    lines(
        ch,
        tenant,
        "source, lower(hex(session_id)), ts, line_model, input_uncached, output",
        DAY.0,
        "2026-11-03T00:00:00Z",
    )
    .iter()
    .filter_map(|line| line.strip_prefix("unlisted\t").map(str::to_owned))
    .collect()
}

// A session's later calls and readings say nothing of its past days, whose costs stay.
#[test]
#[ignore = "needs the services"]
fn a_session_that_goes_on_leaves_what_a_past_day_didnt_list_on_that_day() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let (m, start) = (&model("claude-m"), "2026-11-01 08:00:00");
    write_transcript(
        &ch,
        tenant,
        1,
        100,
        &[
            TranscriptLine::Call("2026-11-01 09:00:00", m, 10, 5),
            TranscriptLine::Total(start, &[(m, "input", 1_010), (m, "output", 5)]),
        ],
    );
    let past = format!(
        "{}\t2026-11-01 09:00:00.000000000\t{m}\t1000\t0",
        session(1)
    );
    assert_eq!(unlisted(&ch, tenant), [past.as_str()]);

    write_transcript(
        &ch,
        tenant,
        1,
        300,
        &[TranscriptLine::Call("2026-11-02 09:00:00", m, 20, 5)],
    );
    assert_eq!(
        unlisted(&ch, tenant),
        [past.as_str()],
        "behind the new call"
    );

    let counts = [(m.as_str(), "input", 1_040), (m, "output", 10)];
    write_transcript(
        &ch,
        tenant,
        1,
        400,
        &[TranscriptLine::Total(start, &counts)],
    );
    let present = format!("{}\t2026-11-02 09:00:00.000000000\t{m}\t10\t0", session(1));
    assert_eq!(unlisted(&ch, tenant), [past, present]);
}

#[test]
#[ignore = "needs the services"]
fn a_call_on_a_new_day_does_not_spend_a_previous_days_remainder() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = &model("claude-m");
    // The previous day's remainder alone could cover both buckets of the next call.
    write_transcript(
        &ch,
        tenant,
        1,
        100,
        &[
            TranscriptLine::Call("2026-11-01 09:00:00", m, 10, 5),
            TranscriptLine::Total(
                "2026-11-01 08:00:00",
                &[(m, "input", 1_010), (m, "output", 105)],
            ),
            TranscriptLine::Call("2026-11-02 09:00:00", m, 20, 5),
        ],
    );
    assert_eq!(
        unlisted(&ch, tenant),
        [format!(
            "{}\t2026-11-01 09:00:00.000000000\t{m}\t1000\t100",
            session(1)
        )]
    );
}

#[test]
#[ignore = "needs the services"]
fn the_last_call_before_a_reading_follows_file_order_after_a_clock_step() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = &model("claude-m");
    write_transcript(
        &ch,
        tenant,
        1,
        100,
        &[
            TranscriptLine::Call("2026-11-02 10:00:00", m, 10, 0),
            TranscriptLine::Call("2026-11-01 09:00:00", m, 20, 0),
            TranscriptLine::Total("2026-11-01 08:00:00", &[(m, "input", 40)]),
        ],
    );
    assert_eq!(
        unlisted(&ch, tenant),
        [format!(
            "{}\t2026-11-01 09:00:00.000000000\t{m}\t10\t0",
            session(1)
        )]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_running_total_counts_no_token_twice() {
    let ch = connect();
    let (m, side) = (&model("claude-m"), &model("claude-side"));
    let (start, nine, ten) = (
        "2026-11-01 08:00:00",
        "2026-11-01 09:00:00",
        "2026-11-01 10:00:00",
    );
    let arn = "arn:aws:bedrock:us-east-2:000000000000:application-inference-profile/a1b2c3";
    let case = |name, lines: &[TranscriptLine<'_>], rest: &[(&str, u64, u64)]| {
        // Each case has a tenant of its own, whose first session it is.
        let tenant = ch.new_tenant();
        write_transcript(&ch, tenant, 1, 100, lines);
        let mut rest: Vec<String> = rest
            .iter()
            .map(|(model, input, output)| {
                format!(
                    "{}\t{nine}.000000000\t{model}\t{input}\t{output}",
                    session(1)
                )
            })
            .collect();
        rest.sort();
        assert_eq!(unlisted(&ch, tenant), rest, "{name}");
    };
    let unchanged = [(m.as_str(), "input", 30)];
    let mut late = vec![
        TranscriptLine::Call(nine, m, 10, 0),
        TranscriptLine::Total(start, &unchanged),
        TranscriptLine::Call(nine, m, 20, 0),
    ];
    case("a late reply before the next reading", &late, &[]);
    late.push(TranscriptLine::Total(start, &unchanged));
    case("the next reading holds no new tokens", &late, &[]);
    case(
        "the same tokens were reported under another model that also has a call",
        &[
            TranscriptLine::Call(nine, m, 100, 0),
            TranscriptLine::Call(nine, side, 1, 0),
            TranscriptLine::Total(start, &[(m, "input", 1), (side, "input", 101)]),
        ],
        &[],
    );
    case(
        "the total holds the refused reply too",
        &[
            TranscriptLine::Call(nine, m, 10, 5),
            TranscriptLine::Total(start, &[(m, "input", 17), (m, "output", 5)]),
            TranscriptLine::Refused(ten),
            TranscriptLine::Total(start, &[(m, "input", 30), (m, "output", 90_000_000_005)]),
        ],
        &[(m, 7, 0)],
    );
    case(
        "the total names the listed call's model otherwise",
        &[
            TranscriptLine::Call(nine, m, 1_000_000, 200),
            TranscriptLine::Total(
                start,
                &[
                    (arn, "input", 1_000_000),
                    (arn, "output", 200),
                    (side, "output", 50),
                ],
            ),
        ],
        &[],
    );
    case(
        "the line of a call the total counts comes after it",
        &[
            TranscriptLine::Call(nine, m, 10, 5),
            TranscriptLine::Total(start, &[(m, "input", 30), (m, "output", 5)]),
            TranscriptLine::Call(nine, m, 20, 0),
            TranscriptLine::Total(start, &[(m, "input", 31), (m, "output", 6)]),
        ],
        &[(m, 1, 0), (m, 0, 1)],
    );
    case(
        "the total lacks an earlier call, as after a count that started again",
        &[
            TranscriptLine::Call(nine, m, 100, 0),
            TranscriptLine::Total(start, &[(m, "input", 60), (side, "input", 7)]),
        ],
        &[],
    );
    case(
        "a total behind the listed calls says nothing of an earlier one",
        &[
            TranscriptLine::Call(nine, m, 10, 0),
            TranscriptLine::Total(start, &[(m, "input", 30)]),
            TranscriptLine::Call(nine, m, 100, 0),
            TranscriptLine::Total(ten, &[(m, "input", 50)]),
        ],
        &[(m, 20, 0)],
    );
}

#[test]
#[ignore = "needs the services"]
fn a_call_with_no_output_of_its_own_takes_its_end_facts() {
    let ch = connect();
    seed_prices(&ch, price_catalog());
    let tenant = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model) \
             VALUES ('{tenant}', {}, '2026-11-01 00:00:00', 'claude-code.transcript', {}, \
             'claude-opus-5-5')",
            id(1),
            id(9)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, session_id, \
             output) VALUES ('{tenant}', {}, '2026-11-01 00:01:00', 'claude-code.transcript', {}, \
             1000000)",
            id(1),
            id(9)
        ),
        &[],
    );
    // A million Opus 5.5 output tokens at $20, on the call's own line, which is no iteration.
    assert_eq!(
        lines(
            &ch,
            tenant,
            "iteration, output, cost_estimated_nano_usd",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        ["\\N\t1000000\t20000000000"]
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
fn billing_and_estimates_keep_only_the_evidence_each_call_has() {
    let ch = connect();
    seed_prices(&ch, price_catalog());
    let tenant = ch.new_tenant();
    insert_claude_samples(
        &ch,
        &[
            claude_sample(tenant, "a", "2026-11-01 00:00:00", 5_000, 100),
            claude_sample(tenant, "a", "2026-11-01 00:10:00", 6_000, 100),
            claude_sample(tenant, "b", "2026-11-01 00:00:00", 5_000, 100),
            claude_sample(tenant, "c", "2026-11-01 00:10:00", 6_000, 100),
        ],
    );

    // Side requests survive only in OTel. The account has both quota samples, either, neither,
    // or the request names no account at all.
    let mut facets = Vec::new();
    let mut expected = Vec::new();
    for (account, billing) in [
        (Some("a"), "included"),
        (Some("b"), "unknown"),
        (Some("c"), "unknown"),
        (Some("d"), "unknown"),
        (None, "unknown"),
    ] {
        for (model, output, cost) in [
            ("claude-opus-5-5", Some(1_000_000_u64), "20000000000"),
            ("unpriced-z", Some(1_000_000), "\\N"),
            ("claude-opus-5-5", Some(0), "0"),
            ("unpriced-z", Some(0), "0"),
            ("claude-opus-5-5", None, "\\N"),
            ("unpriced-z", None, "\\N"),
        ] {
            let event = format!("{:032x}", facets.len() + 1);
            expected.push(format!(
                "{event}\t{}\t{billing}\t{cost}",
                account.unwrap_or_default()
            ));
            facets.push((event, account, model, output));
        }
    }
    let ts_ns = at("2026-11-01T00:05:00Z")
        .timestamp_nanos_opt()
        .expect("a date in 2026 fits in nanoseconds");
    ch.run(
        "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, account, \
             requested_model, check_output) \
         SELECT {tenant_id:UUID}, unhex(facet.1), fromUnixTimestamp64Nano({ts_ns:Int64}, 'UTC'), \
             'claude-code.otel', facet.2, facet.3, facet.4 \
         FROM (SELECT arrayJoin(JSONExtract({facets:String}, \
             'Array(Tuple(String, Nullable(String), String, Nullable(UInt64)))')) AS facet)",
        &[
            ("tenant_id", tenant.to_string()),
            ("ts_ns", ts_ns.to_string()),
            (
                "facets",
                serde_json::to_string(&facets).expect("serializable call facets"),
            ),
        ],
    );
    // A transcript call in the same session remains priced even without any OTel evidence.
    let transcript = format!("{:032x}", facets.len() + 1);
    expected.push(format!("{transcript}\t\tunknown\t4000000000"));
    ch.run(
        "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, requested_model, input_uncached) \
         SELECT {tenant_id:UUID}, unhex({event:String}), fromUnixTimestamp64Nano({ts_ns:Int64}, 'UTC'), \
             'claude-code.transcript', 'claude-opus-5-5', 1000000",
        &[
            ("tenant_id", tenant.to_string()),
            ("ts_ns", ts_ns.to_string()),
            ("event", transcript),
        ],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "lower(hex(llm_call_id)), account, billing_kind, cost_estimated_nano_usd",
            DAY.0,
            DAY.1,
        ),
        expected
    );
    assert_eq!(
        metric(&ch, tenant, "usage.coverage", DAY, None),
        [
            format!("{TOTAL}\tpriced\tclaude-opus-5-5\tclaude-code\t11"),
            format!("{TOTAL}\tpriced\tunpriced-z\tclaude-code\t5"),
            format!("{TOTAL}\tunpriced\tclaude-opus-5-5\tclaude-code\t5"),
            format!("{TOTAL}\tunpriced\tunpriced-z\tclaude-code\t10"),
        ]
    );
    // Only a model without a price has tokens a cost leaves out: a call of a priced model that
    // knows none of its counts has none to name.
    assert_eq!(
        metric(&ch, tenant, "usage.unpriced_tokens", DAY, None),
        [format!("{TOTAL}\tunpriced-z\tclaude-code\t5000000")]
    );
}

/// One Claude Code quota sample of `account` fetched at `fetched`, its five-hour window used
/// `used` basis points and resetting at 05:00, as its rows per window.
fn claude_sample(tenant: TenantId, account: &str, fetched: &str, used: u32, cents: u64) -> String {
    claude_sample_resetting(tenant, account, fetched, used, cents, "2026-11-01 05:00:00")
}

/// [`claude_sample`] with its five-hour window resetting at `resets_at`.
fn claude_sample_resetting(
    tenant: TenantId,
    account: &str,
    fetched: &str,
    used: u32,
    cents: u64,
    resets_at: &str,
) -> String {
    claude_sample_windows(
        tenant,
        account,
        fetched,
        &[("five_hour", Some(used), Some(resets_at))],
        ExtraUsage::On(cents),
    )
}

/// One Claude Code quota sample of `account` fetched at `fetched`, its five-hour window used
/// `used` basis points and resetting at `resets_at`, with extra usage off.
fn claude_sample_off(
    tenant: TenantId,
    account: &str,
    fetched: &str,
    used: u32,
    resets_at: &str,
) -> String {
    claude_sample_windows(
        tenant,
        account,
        fetched,
        &[("five_hour", Some(used), Some(resets_at))],
        ExtraUsage::Off(None),
    )
}

/// A Claude Code quota sample's extra-usage entry.
#[derive(Clone, Copy)]
enum ExtraUsage {
    /// On, its counter at this many cents.
    On(u64),
    /// Off, with its counter in cents when the sample holds one.
    Off(Option<u64>),
    /// No flag, its counter at this many cents, as before the quota normalizer's version 3.
    Unflagged(u64),
    /// No entry at all.
    Missing,
}

/// One Claude Code quota sample of `account` fetched at `fetched`, with each of `windows` as
/// (name, used basis points or `None` for an unknown share, reset or `None` for none) and its
/// `extra_usage` entry unless that is missing, as its rows per window.
fn claude_sample_windows(
    tenant: TenantId,
    account: &str,
    fetched: &str,
    windows: &[(&str, Option<u32>, Option<&str>)],
    extra_usage: ExtraUsage,
) -> String {
    let row = |window: &str, used: &str, resets_at: &str, extra_usage_values: &str| {
        let n = u32::try_from(random() % 1_000_000_000).expect("fits");
        format!(
            "('{tenant}', {}, '{fetched}', 'claude-code.quota', 'claude-code', '{account}', \
              '{window}', {used}, {resets_at}, '{fetched}', 'cached_usage', {extra_usage_values})",
            id(n)
        )
    };
    let extra_usage_values = match extra_usage {
        ExtraUsage::On(cents) => Some(format!("{cents}, true")),
        ExtraUsage::Off(Some(cents)) => Some(format!("{cents}, false")),
        ExtraUsage::Off(None) => Some("NULL, false".to_owned()),
        ExtraUsage::Unflagged(cents) => Some(format!("{cents}, NULL")),
        ExtraUsage::Missing => None,
    };
    windows
        .iter()
        .map(|&(window, used, resets_at)| {
            let used = used.map_or_else(|| "NULL".to_owned(), |used| used.to_string());
            let resets_at =
                resets_at.map_or_else(|| "NULL".to_owned(), |resets_at| format!("'{resets_at}'"));
            row(window, &used, &resets_at, "NULL, NULL")
        })
        .chain(extra_usage_values.map(|values| row("extra_usage", "NULL", "NULL", &values)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Stores `samples`, each as a `claude_sample` helper writes it.
fn insert_claude_samples(ch: &ClickHouse, samples: &[String]) {
    ch.run(
        &format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, account, \
             window, used_basis_points, resets_at, fetched_at, source, \
             claude_code_extra_usage_used_cents, claude_code_extra_usage_is_enabled) VALUES {}",
            samples.join(", ")
        ),
        &[],
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one account per row of the rule's truth table"
)]
fn billing_kind_follows_the_rule_over_each_calls_own_accounts_samples() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let samples = [
        // Account a: below the limit, counter still, 15 minutes apart: included.
        claude_sample(tenant, "a", "2026-11-01 00:00:00", 5_000, 100),
        claude_sample(tenant, "a", "2026-11-01 00:15:00", 6_000, 100),
        // Account b: at the limit, counter rising: overflow.
        claude_sample(tenant, "b", "2026-11-01 00:00:00", 10_000, 100),
        claude_sample(tenant, "b", "2026-11-01 00:10:00", 10_000, 150),
        // Account c: as a, but 20 minutes apart: one window period has no distance limit, so
        // included.
        claude_sample(tenant, "c", "2026-11-01 00:00:00", 5_000, 100),
        claude_sample(tenant, "c", "2026-11-01 00:20:00", 5_000, 100),
        // Account d: at the limit, counter still: state and counter disagree, unknown.
        claude_sample(tenant, "d", "2026-11-01 00:00:00", 10_000, 100),
        claude_sample(tenant, "d", "2026-11-01 00:10:00", 10_000, 100),
        // Account r: as a, but its window resets between the samples: unknown.
        claude_sample_resetting(
            tenant,
            "r",
            "2026-11-01 00:00:00",
            5_000,
            100,
            "2026-11-01 00:07:00",
        ),
        claude_sample(tenant, "r", "2026-11-01 00:10:00", 1_000, 100),
        // Account w: its five-hour window keeps its period, but its seven-day window resets
        // between the samples: unknown.
        claude_sample_windows(
            tenant,
            "w",
            "2026-11-01 00:00:00",
            &[
                ("five_hour", Some(5_000), Some("2026-11-01 05:00:00")),
                ("seven_day", Some(9_000), Some("2026-11-01 00:07:00")),
            ],
            ExtraUsage::On(100),
        ),
        claude_sample_windows(
            tenant,
            "w",
            "2026-11-01 00:10:00",
            &[
                ("five_hour", Some(5_000), Some("2026-11-01 05:00:00")),
                ("seven_day", Some(100), Some("2026-11-08 00:07:00")),
            ],
            ExtraUsage::On(100),
        ),
        // Account m: as a, but the counter falls, as at its monthly reset: unknown.
        claude_sample(tenant, "m", "2026-11-01 00:00:00", 5_000, 900),
        claude_sample(tenant, "m", "2026-11-01 00:10:00", 5_000, 0),
        // Accounts t and j: as a, but the later sample's reset lies 60 s later (included) or 61 s
        // later (unknown), since a reset moves by under a second within its period.
        claude_sample(tenant, "t", "2026-11-01 00:00:00", 5_000, 100),
        claude_sample_resetting(
            tenant,
            "t",
            "2026-11-01 00:10:00",
            5_000,
            100,
            "2026-11-01 05:01:00",
        ),
        claude_sample(tenant, "j", "2026-11-01 00:00:00", 5_000, 100),
        claude_sample_resetting(
            tenant,
            "j",
            "2026-11-01 00:10:00",
            5_000,
            100,
            "2026-11-01 05:01:01",
        ),
        // Account n: as a, but a seven-day window idle at the earlier sample opens before the
        // later one: included.
        claude_sample(tenant, "n", "2026-11-01 00:00:00", 5_000, 100),
        claude_sample_windows(
            tenant,
            "n",
            "2026-11-01 00:10:00",
            &[
                ("five_hour", Some(5_000), Some("2026-11-01 05:00:00")),
                ("seven_day", Some(100), Some("2026-11-08 00:10:00")),
            ],
            ExtraUsage::On(100),
        ),
        // Account q: as a, but its seven-day window's share is unknown: unknown.
        claude_sample_windows(
            tenant,
            "q",
            "2026-11-01 00:00:00",
            &[
                ("five_hour", Some(5_000), Some("2026-11-01 05:00:00")),
                ("seven_day", None, Some("2026-11-08 00:00:00")),
            ],
            ExtraUsage::On(100),
        ),
        claude_sample_windows(
            tenant,
            "q",
            "2026-11-01 00:10:00",
            &[
                ("five_hour", Some(5_000), Some("2026-11-01 05:00:00")),
                ("seven_day", None, Some("2026-11-08 00:00:00")),
            ],
            ExtraUsage::On(100),
        ),
        // Account p: as b, with a seven-day window whose share is unknown: its five-hour window
        // is at the limit, so overflow.
        claude_sample_windows(
            tenant,
            "p",
            "2026-11-01 00:00:00",
            &[
                ("five_hour", Some(10_000), Some("2026-11-01 05:00:00")),
                ("seven_day", None, Some("2026-11-08 00:00:00")),
            ],
            ExtraUsage::On(100),
        ),
        claude_sample_windows(
            tenant,
            "p",
            "2026-11-01 00:10:00",
            &[
                ("five_hour", Some(10_000), Some("2026-11-01 05:00:00")),
                ("seven_day", None, Some("2026-11-08 00:00:00")),
            ],
            ExtraUsage::On(150),
        ),
        // Extra usage off at both samples bills no call to it: account o below the limit, l at it,
        // and k across a window reset, are all included; account h turns it off between its
        // samples, and account g's counter rises while both say off, so both unknown.
        claude_sample_off(
            tenant,
            "o",
            "2026-11-01 00:00:00",
            5_000,
            "2026-11-01 05:00:00",
        ),
        claude_sample_off(
            tenant,
            "o",
            "2026-11-01 00:10:00",
            6_000,
            "2026-11-01 05:00:00",
        ),
        claude_sample_off(
            tenant,
            "l",
            "2026-11-01 00:00:00",
            10_000,
            "2026-11-01 05:00:00",
        ),
        claude_sample_off(
            tenant,
            "l",
            "2026-11-01 00:10:00",
            10_000,
            "2026-11-01 05:00:00",
        ),
        claude_sample_off(
            tenant,
            "k",
            "2026-11-01 00:00:00",
            9_000,
            "2026-11-01 00:07:00",
        ),
        claude_sample_off(
            tenant,
            "k",
            "2026-11-01 00:10:00",
            1_000,
            "2026-11-01 05:07:00",
        ),
        claude_sample(tenant, "h", "2026-11-01 00:00:00", 5_000, 100),
        claude_sample_off(
            tenant,
            "h",
            "2026-11-01 00:10:00",
            5_000,
            "2026-11-01 05:00:00",
        ),
        claude_sample_windows(
            tenant,
            "g",
            "2026-11-01 00:00:00",
            &[("five_hour", Some(5_000), Some("2026-11-01 05:00:00"))],
            ExtraUsage::Off(Some(100)),
        ),
        claude_sample_windows(
            tenant,
            "g",
            "2026-11-01 00:10:00",
            &[("five_hour", Some(5_000), Some("2026-11-01 05:00:00"))],
            ExtraUsage::Off(Some(150)),
        ),
        // Account s turns extra usage on between its samples: unknown.
        claude_sample_off(
            tenant,
            "s",
            "2026-11-01 00:00:00",
            5_000,
            "2026-11-01 05:00:00",
        ),
        claude_sample(tenant, "s", "2026-11-01 00:10:00", 5_000, 100),
        // Account v: off at both, at the limit, with a counter that didn't move: only the off case
        // reaches it, so included.
        claude_sample_windows(
            tenant,
            "v",
            "2026-11-01 00:00:00",
            &[("five_hour", Some(10_000), Some("2026-11-01 05:00:00"))],
            ExtraUsage::Off(Some(100)),
        ),
        claude_sample_windows(
            tenant,
            "v",
            "2026-11-01 00:10:00",
            &[("five_hour", Some(10_000), Some("2026-11-01 05:00:00"))],
            ExtraUsage::Off(Some(100)),
        ),
        // Accounts u and x: at the limit, with no flag on either sample's entry (u) or no entry at
        // all (x): a missing flag isn't off, so unknown.
        claude_sample_windows(
            tenant,
            "u",
            "2026-11-01 00:00:00",
            &[("five_hour", Some(10_000), Some("2026-11-01 05:00:00"))],
            ExtraUsage::Unflagged(100),
        ),
        claude_sample_windows(
            tenant,
            "u",
            "2026-11-01 00:10:00",
            &[("five_hour", Some(10_000), Some("2026-11-01 05:00:00"))],
            ExtraUsage::Unflagged(100),
        ),
        claude_sample_windows(
            tenant,
            "x",
            "2026-11-01 00:00:00",
            &[("five_hour", Some(10_000), Some("2026-11-01 05:00:00"))],
            ExtraUsage::Missing,
        ),
        claude_sample_windows(
            tenant,
            "x",
            "2026-11-01 00:10:00",
            &[("five_hour", Some(10_000), Some("2026-11-01 05:00:00"))],
            ExtraUsage::Missing,
        ),
    ];
    insert_claude_samples(&ch, &samples);
    // One Claude Code call per case at 00:05, its account on its OTel facet: (call, account,
    // speed, requested model). The fifth names an account with no samples, the sixth none, the
    // seventh runs fast, the eighth is a Bedrock route, the ninth's window resets, and the rest
    // are the later cases, by their accounts.
    let calls = [
        (1, Some("a"), "standard", "claude-opus-5-5"),
        (2, Some("b"), "standard", "claude-opus-5-5"),
        (3, Some("c"), "standard", "claude-opus-5-5"),
        (4, Some("d"), "standard", "claude-opus-5-5"),
        (5, Some("e"), "standard", "claude-opus-5-5"),
        (6, None, "standard", "claude-opus-5-5"),
        (7, Some("a"), "fast", "claude-opus-5-5"),
        (8, None, "standard", "us.anthropic.claude-opus-5-5"),
        (9, Some("r"), "standard", "claude-opus-5-5"),
        (10, Some("w"), "standard", "claude-opus-5-5"),
        (11, Some("m"), "standard", "claude-opus-5-5"),
        (12, Some("t"), "standard", "claude-opus-5-5"),
        (13, Some("q"), "standard", "claude-opus-5-5"),
        (14, Some("p"), "standard", "claude-opus-5-5"),
        (15, Some("j"), "standard", "claude-opus-5-5"),
        (17, Some("n"), "standard", "claude-opus-5-5"),
        (18, Some("o"), "standard", "claude-opus-5-5"),
        (19, Some("l"), "standard", "claude-opus-5-5"),
        (20, Some("k"), "standard", "claude-opus-5-5"),
        (21, Some("h"), "standard", "claude-opus-5-5"),
        (22, Some("g"), "standard", "claude-opus-5-5"),
        (23, Some("s"), "standard", "claude-opus-5-5"),
        (24, Some("v"), "standard", "claude-opus-5-5"),
        (25, Some("u"), "standard", "claude-opus-5-5"),
        (26, Some("x"), "standard", "claude-opus-5-5"),
    ];
    let call_rows: Vec<_> = calls
        .iter()
        .map(|&(n, _, speed, requested)| {
            format!(
                "('{tenant}', {}, '2026-11-01 00:05:00', 'claude-code.transcript', '{requested}', \
                 '{speed}', 1)",
                id(n)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, requested_model, speed, \
             output) VALUES {}",
            call_rows.join(", ")
        ),
        &[],
    );
    let facets: Vec<_> = calls
        .iter()
        .filter_map(|&(n, account, _, _)| {
            account.map(|a| {
                format!(
                    "('{tenant}', {}, '2026-11-01 00:05:00', 'claude-code.otel', '{a}')",
                    id(n)
                )
            })
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, account) VALUES {}",
            facets.join(", ")
        ),
        &[],
    );

    assert_eq!(
        lines(
            &ch,
            tenant,
            "lower(hex(llm_call_id)), account, billing_kind",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [
            format!("{:032x}\ta\tincluded", 1),
            format!("{:032x}\tb\toverflow", 2),
            format!("{:032x}\tc\tincluded", 3),
            format!("{:032x}\td\tunknown", 4),
            format!("{:032x}\te\tunknown", 5),
            format!("{:032x}\t\tunknown", 6),
            format!("{:032x}\ta\toverflow", 7),
            format!("{:032x}\t\tmetered", 8),
            format!("{:032x}\tr\tunknown", 9),
            format!("{:032x}\tw\tunknown", 10),
            format!("{:032x}\tm\tunknown", 11),
            format!("{:032x}\tt\tincluded", 12),
            format!("{:032x}\tq\tunknown", 13),
            format!("{:032x}\tp\toverflow", 14),
            format!("{:032x}\tj\tunknown", 15),
            format!("{:032x}\tn\tincluded", 17),
            format!("{:032x}\to\tincluded", 18),
            format!("{:032x}\tl\tincluded", 19),
            format!("{:032x}\tk\tincluded", 20),
            format!("{:032x}\th\tunknown", 21),
            format!("{:032x}\tg\tunknown", 22),
            format!("{:032x}\ts\tunknown", 23),
            format!("{:032x}\tv\tincluded", 24),
            format!("{:032x}\tu\tunknown", 25),
            format!("{:032x}\tx\tunknown", 26),
        ]
    );
}

// A Claude Code OTel record with no claude.ai organization and no account comes from an API key
// or a cloud provider, with no login, so it is billed per token under its harness install.
#[test]
#[ignore = "needs the services"]
fn a_call_on_no_login_is_metered_under_its_install_and_any_account_is_a_login() {
    let ch = connect();
    let tenant = ch.new_tenant();
    // Per call, its OTel facet's (account, organization, install), or no facet.
    let calls = [
        (1, Some(("NULL", "NULL", "'install-1'"))),
        (2, None),
        (3, Some(("NULL", "'organization-1'", "'install-1'"))),
        (4, Some(("'a'", "'organization-1'", "'install-1'"))),
        (5, Some(("'a'", "NULL", "'install-1'"))),
    ];
    let call_rows: Vec<_> = calls
        .iter()
        .map(|&(n, _)| {
            format!(
                "('{tenant}', {}, '2026-11-01 00:05:00', 'claude-code.transcript', \
                 'claude-opus-5-5', 1)",
                id(n)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, requested_model, output) \
             VALUES {}",
            call_rows.join(", ")
        ),
        &[],
    );
    let facets: Vec<_> = calls
        .iter()
        .filter_map(|&(n, facet)| {
            facet.map(|(account, organization, install)| {
                format!(
                    "('{tenant}', {}, '2026-11-01 00:05:00', 'claude-code.otel', {account}, \
                     {organization}, {install})",
                    id(n)
                )
            })
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, account, \
             claude_code_organization_id, claude_code_user_id) VALUES {}",
            facets.join(", ")
        ),
        &[],
    );
    // A Codex facet with no rollout call counts as its own call, and its account is a login.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, requested_model, \
             account, check_output) VALUES \
             ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.otel', 'gpt-5', 'c', 1)",
            id(6)
        ),
        &[],
    );

    // The third is a claude.ai login whose record names no account, so nothing settles it; the
    // fifth names an account, which only a claude.ai login sends, so it is one too; the sixth is
    // Codex's, whose login no quota sample settles.
    assert_eq!(
        lines(
            &ch,
            tenant,
            "lower(hex(llm_call_id)), account, account_kind, billing_kind",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [
            format!("{:032x}\tinstall-1\tinstall\tmetered", 1),
            format!("{:032x}\t\t\tunknown", 2),
            format!("{:032x}\t\t\tunknown", 3),
            format!("{:032x}\ta\tlogin\tunknown", 4),
            format!("{:032x}\ta\tlogin\tunknown", 5),
            format!("{:032x}\tc\tlogin\tunknown", 6),
        ]
    );
}

// A fast call's subscription shows by its account's sample in the day before it, so its billing
// kind is the same whether the range starts at the call's day or days before it.
#[test]
#[ignore = "needs the services"]
fn a_fast_calls_billing_kind_is_the_same_in_a_narrow_and_a_wide_range() {
    let ch = connect();
    let tenant = ch.new_tenant();
    // Account f's last sample is 18.5 hours before its call, g's 28.5 hours.
    let samples = [
        claude_sample(tenant, "f", "2026-11-02 06:00:00", 5_000, 100),
        claude_sample(tenant, "g", "2026-11-01 20:00:00", 5_000, 100),
    ];
    insert_claude_samples(&ch, &samples);
    for (n, account) in [(1, "f"), (2, "g")] {
        ch.run(
            &format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, requested_model, \
                 speed, output) VALUES ('{tenant}', {}, '2026-11-03 00:30:00', \
                 'claude-code.transcript', 'claude-opus-5-5', 'fast', 1)",
                id(n)
            ),
            &[],
        );
        ch.run(
            &format!(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, account) VALUES \
                 ('{tenant}', {}, '2026-11-03 00:30:00', 'claude-code.otel', '{account}')",
                id(n)
            ),
            &[],
        );
    }

    let kinds = |from: &str| {
        lines(
            &ch,
            tenant,
            "account, billing_kind",
            from,
            "2026-11-04T00:00:00Z",
        )
    };
    let expected = ["f\toverflow", "g\tunknown"];
    assert_eq!(kinds("2026-11-03T00:00:00Z"), expected, "the call's day");
    assert_eq!(kinds("2026-11-01T00:00:00Z"), expected, "three days");
}

// Each sample of a Claude Code bracket, and the next sample a call after a reset waits on, lies
// within a day of the call, so a call's kind is the same whether or not the batch stored with it
// holds calls days before or after it, which move the samples read.
#[test]
#[ignore = "needs the services"]
fn a_claude_code_brackets_kind_is_the_same_whatever_calls_are_stored_with_it() {
    let ch = connect();
    let tenant = ch.new_tenant();
    // Accounts x, y, u and v: each sample holds one seven-day window below the limit in one
    // period, and a still counter. Account x's earlier sample lies a second more than a day before
    // its call and y's exactly a day; u's later sample lies exactly a day after its call and v's a
    // second less.
    let sample = |account: &str, fetched: &str| {
        claude_sample_windows(
            tenant,
            account,
            fetched,
            &[("seven_day", Some(1_000), Some("2026-11-08 00:00:00"))],
            ExtraUsage::On(100),
        )
    };
    // Accounts s and t: a five-hour window at 100% resets before the call, the later sample's
    // seven-day window is below the limit, and the counter stays still to the next sample, which
    // lies a second less than a day after the call for s and a second more for t.
    let after_reset = |account: &str, next_fetched: &str| {
        [
            (
                "2026-10-31 23:58:00",
                "five_hour",
                10_000,
                "2026-11-01 00:00:00",
                100,
            ),
            (
                "2026-11-01 00:10:00",
                "seven_day",
                1_000,
                "2026-11-08 00:00:00",
                150,
            ),
            (next_fetched, "seven_day", 2_000, "2026-11-08 00:00:00", 150),
        ]
        .map(|(fetched, window, used, reset, cents)| {
            claude_sample_windows(
                tenant,
                account,
                fetched,
                &[(window, Some(used), Some(reset))],
                ExtraUsage::On(cents),
            )
        })
    };
    let samples = [
        sample("x", "2026-10-31 00:04:59"),
        sample("x", "2026-11-01 00:10:00"),
        sample("y", "2026-10-31 00:05:00"),
        sample("y", "2026-11-01 00:10:00"),
        sample("u", "2026-11-01 00:00:00"),
        sample("u", "2026-11-02 00:05:00"),
        sample("v", "2026-11-01 00:00:00"),
        sample("v", "2026-11-02 00:04:59"),
    ]
    .into_iter()
    .chain(after_reset("s", "2026-11-02 00:04:59"))
    .chain(after_reset("t", "2026-11-02 00:05:01"))
    .collect::<Vec<_>>();
    insert_claude_samples(&ch, &samples);
    for (n, account) in (1..).zip(["s", "t", "u", "v", "x", "y"]) {
        claude_call(&ch, tenant, n, account, "2026-11-01 00:05:00");
    }

    let kinds = || {
        lines(
            &ch,
            tenant,
            "account, billing_kind",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z",
        )
    };
    let expected = [
        "s\tincluded",
        "t\tunknown",
        "u\tunknown",
        "v\tincluded",
        "x\tunknown",
        "y\tincluded",
    ];
    assert_eq!(kinds(), expected, "stored alone");
    // Another account's calls, with no samples, a day and a half either side.
    claude_call(&ch, tenant, 7, "z", "2026-10-30 12:00:00");
    claude_call(&ch, tenant, 8, "z", "2026-11-02 12:00:00");
    assert_eq!(kinds(), expected, "stored with calls days around it");
}

/// Stores `tenant`'s Claude Code call `n` at `ts` on `account`, with its OTel facet naming it.
fn claude_call(ch: &ClickHouse, tenant: TenantId, n: u32, account: &str, ts: &str) {
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, requested_model, speed, \
             output) VALUES ('{tenant}', {}, '{ts}', 'claude-code.transcript', 'claude-opus-5-5', \
             'standard', 1)",
            id(n)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, account) VALUES \
             ('{tenant}', {}, '{ts}', 'claude-code.otel', '{account}')",
            id(n)
        ),
        &[],
    );
}

// A reset between a Claude Code call's samples splits the bracket. A call before the reset of a
// window the earlier sample shows at 100% is `overflow` when the counter rose. A call after a
// reset, in the later sample's period of every window, each below 100%, is `included` when the
// counter then stays still to the account's next sample in one period of every window.
#[test]
#[ignore = "needs the services"]
#[expect(clippy::too_many_lines, reason = "one account per case of the split")]
fn a_reset_between_a_claude_code_calls_samples_splits_its_bracket() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let sample =
        |account: &str, fetched: &str, windows: &[(&str, Option<u32>, Option<&str>)], cents| {
            claude_sample_windows(tenant, account, fetched, windows, ExtraUsage::On(cents))
        };
    // Each call is at 00:05. Before it, a five-hour window at 100% resets at `reset`; the later
    // sample at 00:10 reads 10% in the five-hour period that resets at `later_reset`, and the
    // counter rose from 100 to 150.
    let split = |account: &str, reset: &str, later_reset: &str| {
        [
            sample(
                account,
                "2026-10-31 23:58:00",
                &[("five_hour", Some(10_000), Some(reset))],
                100,
            ),
            sample(
                account,
                "2026-11-01 00:10:00",
                &[("five_hour", Some(1_000), Some(later_reset))],
                150,
            ),
        ]
    };
    let after_reset = |account: &str| split(account, "2026-11-01 00:00:00", "2026-11-01 05:00:00");
    let next = |account: &str, fetched: &str, reset: &str, cents| {
        sample(
            account,
            fetched,
            &[("five_hour", Some(2_000), Some(reset))],
            cents,
        )
    };
    let mut samples = Vec::new();
    // before: the call lies before the reset: overflow. at-reset: it lies within a second of
    // it, so on neither side: unknown.
    samples.extend(split(
        "before",
        "2026-11-01 00:07:00",
        "2026-11-01 05:07:00",
    ));
    samples.extend(split(
        "at-reset",
        "2026-11-01 00:05:00.5",
        "2026-11-01 05:05:00",
    ));
    // weekly: its seven-day window stays at 100% while its five-hour window resets: overflow.
    samples.extend([
        sample(
            "weekly",
            "2026-11-01 00:00:00",
            &[
                ("five_hour", Some(7_500), Some("2026-11-01 00:03:00")),
                ("seven_day", Some(10_000), Some("2026-11-05 00:00:00")),
            ],
            100,
        ),
        sample(
            "weekly",
            "2026-11-01 00:10:00",
            &[("seven_day", Some(10_000), Some("2026-11-05 00:00:00"))],
            150,
        ),
    ]);
    // still: the call lies after the reset, and the counter stays still to the next sample in
    // the same period: included.
    samples.extend(after_reset("still"));
    samples.push(next(
        "still",
        "2026-11-01 00:20:00",
        "2026-11-01 05:00:00",
        150,
    ));
    // rose: as still, but the counter rises again by the next sample: unknown.
    samples.extend(after_reset("rose"));
    samples.push(next(
        "rose",
        "2026-11-01 00:20:00",
        "2026-11-01 05:00:00",
        160,
    ));
    // next-reset: as still, but the next sample lies in another five-hour period: unknown.
    samples.extend(after_reset("next-reset"));
    samples.push(next(
        "next-reset",
        "2026-11-01 05:10:00",
        "2026-11-01 10:00:00",
        150,
    ));
    // no-next: as still, with no next sample: unknown.
    samples.extend(after_reset("no-next"));
    // late-period: the later sample's period begins at 00:10, after the call: unknown.
    samples.extend(split(
        "late-period",
        "2026-11-01 00:00:00",
        "2026-11-01 05:10:00",
    ));
    samples.push(next(
        "late-period",
        "2026-11-01 00:20:00",
        "2026-11-01 05:10:00",
        150,
    ));
    // unplaced: as still, but the later sample holds a window of no stated length: unknown.
    samples.extend([
        sample(
            "unplaced",
            "2026-10-31 23:58:00",
            &[("five_hour", Some(10_000), Some("2026-11-01 00:00:00"))],
            100,
        ),
        sample(
            "unplaced",
            "2026-11-01 00:10:00",
            &[
                ("five_hour", Some(1_000), Some("2026-11-01 05:00:00")),
                ("seven_day_opus", Some(1_000), Some("2026-11-05 00:00:00")),
            ],
            150,
        ),
        sample(
            "unplaced",
            "2026-11-01 00:20:00",
            &[
                ("five_hour", Some(2_000), Some("2026-11-01 05:00:00")),
                ("seven_day_opus", Some(1_000), Some("2026-11-05 00:00:00")),
            ],
            150,
        ),
    ]);
    // A call 1 s or less from either end of the bracket's split lies on neither side of it.
    // reset-at-margin: the earlier reset lies exactly 1 s before the call: unknown.
    // reset-past-margin: it lies 1.5 s before: included. period-at-margin: the later period
    // begins exactly 1 s before the call: unknown. just-before: the reset at 100% lies 1.5 s after
    // the call: overflow. overflow-at-margin: it lies exactly 1 s after: unknown.
    for (account, reset, later_reset) in [
        (
            "reset-at-margin",
            "2026-11-01 00:04:59",
            "2026-11-01 05:00:00",
        ),
        (
            "reset-past-margin",
            "2026-11-01 00:04:58.5",
            "2026-11-01 05:00:00",
        ),
        (
            "period-at-margin",
            "2026-11-01 00:00:00",
            "2026-11-01 05:04:59",
        ),
    ] {
        samples.extend(split(account, reset, later_reset));
        samples.push(next(account, "2026-11-01 00:20:00", later_reset, 150));
    }
    samples.extend(split(
        "just-before",
        "2026-11-01 00:05:01.5",
        "2026-11-01 05:05:01.5",
    ));
    samples.extend(split(
        "overflow-at-margin",
        "2026-11-01 00:05:01",
        "2026-11-01 05:05:01",
    ));
    // Each of these brackets has a still next sample in one period with the later one, holding
    // the later one's windows, and only the case's own window state decides it.
    let with_still_next = |account: &str,
                           earlier: &[(&str, Option<u32>, Option<&str>)],
                           later: &[(&str, Option<u32>, Option<&str>)]| {
        [
            sample(account, "2026-10-31 23:58:00", earlier, 100),
            sample(account, "2026-11-01 00:10:00", later, 150),
            sample(account, "2026-11-01 00:20:00", later, 150),
        ]
    };
    // no-reset-before: no reset falls before the call: unknown.
    samples.extend(with_still_next(
        "no-reset-before",
        &[("five_hour", Some(5_000), Some("2026-11-01 05:00:00"))],
        &[("five_hour", Some(6_000), Some("2026-11-01 05:00:00"))],
    ));
    // later-without-reset: the later sample's five-hour window names no reset, so its period
    // can't be placed: unknown.
    samples.extend(with_still_next(
        "later-without-reset",
        &[
            ("five_hour", Some(10_000), Some("2026-11-01 00:00:00")),
            ("seven_day", Some(5_000), Some("2026-11-05 00:00:00")),
        ],
        &[
            ("five_hour", Some(0), None),
            ("seven_day", Some(5_100), Some("2026-11-05 00:00:00")),
        ],
    ));
    // later-without-window: the later sample holds no window but extra usage: unknown.
    samples.extend(with_still_next(
        "later-without-window",
        &[("five_hour", Some(10_000), Some("2026-11-01 00:00:00"))],
        &[],
    ));
    // later-at-limit: the plan runs out within the bracket, its seven-day window at 100% in the
    // later sample: unknown.
    samples.extend(with_still_next(
        "later-at-limit",
        &[
            ("five_hour", Some(10_000), Some("2026-11-01 00:00:00")),
            ("seven_day", Some(9_900), Some("2026-11-05 00:00:00")),
        ],
        &[
            ("five_hour", Some(1_000), Some("2026-11-01 05:00:00")),
            ("seven_day", Some(10_000), Some("2026-11-05 00:00:00")),
        ],
    ));
    // dropped-at-limit: the earlier sample's seven-day window at 100%, absent from the later
    // one, resets after the call, and a five-hour reset falls before it, so both the overflow and
    // the after-reset tests hold: the overflow test comes first.
    samples.extend(with_still_next(
        "dropped-at-limit",
        &[
            ("five_hour", Some(7_500), Some("2026-11-01 00:03:00")),
            ("seven_day", Some(10_000), Some("2026-11-05 00:00:00")),
        ],
        &[("five_hour", Some(1_000), Some("2026-11-01 05:03:00"))],
    ));
    // two-periods: the later sample's five-hour period began before the call, but its seven-day
    // period began at 00:07, after it: unknown.
    samples.extend(with_still_next(
        "two-periods",
        &[("five_hour", Some(10_000), Some("2026-11-01 00:00:00"))],
        &[
            ("five_hour", Some(1_000), Some("2026-11-01 05:00:00")),
            ("seven_day", Some(1_000), Some("2026-11-08 00:07:00")),
        ],
    ));
    insert_claude_samples(&ch, &samples);
    let accounts = [
        "at-reset",
        "before",
        "dropped-at-limit",
        "just-before",
        "late-period",
        "later-at-limit",
        "later-without-reset",
        "later-without-window",
        "next-reset",
        "no-next",
        "no-reset-before",
        "overflow-at-margin",
        "period-at-margin",
        "reset-at-margin",
        "reset-past-margin",
        "rose",
        "still",
        "two-periods",
        "unplaced",
        "weekly",
    ];
    for (n, account) in (1..).zip(accounts) {
        claude_call(&ch, tenant, n, account, "2026-11-01 00:05:00");
    }

    assert_eq!(
        lines(
            &ch,
            tenant,
            "account, billing_kind",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [
            "at-reset\tunknown",
            "before\toverflow",
            "dropped-at-limit\toverflow",
            "just-before\toverflow",
            "late-period\tunknown",
            "later-at-limit\tunknown",
            "later-without-reset\tunknown",
            "later-without-window\tunknown",
            "next-reset\tunknown",
            "no-next\tunknown",
            "no-reset-before\tunknown",
            "overflow-at-margin\tunknown",
            "period-at-margin\tunknown",
            "reset-at-margin\tunknown",
            "reset-past-margin\tincluded",
            "rose\tunknown",
            "still\tincluded",
            "two-periods\tunknown",
            "unplaced\tunknown",
            "weekly\toverflow",
        ]
    );
}

// A call after a reset waits on its account's next sample, so storing its lines again once that
// sample lands turns it from `unknown` to `included`.
#[test]
#[ignore = "needs the services"]
fn a_call_after_a_reset_bills_once_its_accounts_next_sample_lands() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let sample = |fetched: &str, used, reset: &str, cents| {
        claude_sample_windows(
            tenant,
            "a",
            fetched,
            &[("five_hour", Some(used), Some(reset))],
            ExtraUsage::On(cents),
        )
    };
    insert_claude_samples(
        &ch,
        &[
            sample("2026-10-31 23:58:00", 10_000, "2026-11-01 00:00:00", 100),
            sample("2026-11-01 00:10:00", 1_000, "2026-11-01 05:00:00", 150),
        ],
    );
    claude_call(&ch, tenant, 1, "a", "2026-11-01 00:05:00");
    let kinds = || {
        lines(
            &ch,
            tenant,
            "account, billing_kind",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z",
        )
    };
    assert_eq!(kinds(), ["a\tunknown"], "before the next sample");
    insert_claude_samples(
        &ch,
        &[sample(
            "2026-11-01 00:20:00",
            2_000,
            "2026-11-01 05:00:00",
            150,
        )],
    );
    assert_eq!(kinds(), ["a\tincluded"], "once the next sample lands");
}

/// Writes `tenant`'s Codex `response.completed` facet `facet` of session `unit` (account
/// `acct-<unit>`, tier `flex`, speed `fast`, and the SQL literals `person` and `email` as its
/// `scry.person` and email) and a `codex.tier` link batch of unit `unit` that ties it to the call
/// `call` by `tier_of`, since a Codex tier link's unit is its session.
fn link_tier_facet(
    ch: &ClickHouse,
    tenant: TenantId,
    (call, facet, unit): (u32, u32, u32),
    (person, email): (&str, &str),
) {
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, account, \
             service_tier, requested_speed, person, user_email) VALUES \
             ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.otel', {}, 'acct-{unit}', 'flex', \
              'fast', {person}, {email})",
            id(facet),
            id(unit)
        ),
        &[],
    );
    // A batch is one insert, so its rows share the block number that marks the current batch.
    ch.run(
        &format!(
            "INSERT INTO core_link (tenant_id, linker, linker_version, unit, generation, unit_version, \
             unit_digest, kind, child_event_id, parent_event_id) VALUES \
             ('{tenant}', 'codex.tier', 1, {unit_id}, 1, 1, {digest}, 'batch', {unit_id}, NULL), \
             ('{tenant}', 'codex.tier', 1, {unit_id}, 1, 1, {digest}, 'tier_of', {}, {})",
            id(facet),
            id(call),
            unit_id = id(unit),
            digest = id(0),
        ),
        &[],
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(clippy::too_many_lines, reason = "one session per case of the rule")]
fn codex_billing_reads_its_sessions_snapshot_its_sign_in_and_its_accounts_samples() {
    let ch = connect();
    let tenant = ch.new_tenant();
    // Session 1's snapshot before its turn is below every limit on a ChatGPT plan; session 2
    // signed in with an API key; session 3 has a snapshot at 100%, which on disk alone proves
    // nothing; session 4 runs through Azure; session 5's plan is billed per credit from the first
    // token; session 6's call reaches its account through its `tier_of` facet, whose samples 10
    // minutes apart show ordinary usage refused and credits left. Sessions 7 and 8 are as session
    // 6, but their samples lie 20 minutes apart, more than a polled bracket, or exactly 15.
    ch.run(
        &format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, used_basis_points, fetched_at, source, codex_plan_type, \
             codex_is_ordinary_usage_allowed, codex_has_credits) VALUES \
             ('{tenant}', {}, '2026-11-01 00:00:00', 'codex.rollout', 'codex', {}, NULL, 'five_hour', \
              4000, '2026-11-01 00:00:00', 'rollout', 'plus', NULL, NULL), \
             ('{tenant}', {}, '2026-11-01 00:00:00', 'codex.rollout', 'codex', {}, NULL, 'five_hour', \
              10000, '2026-11-01 00:00:00', 'rollout', 'plus', NULL, NULL), \
             ('{tenant}', {}, '2026-11-01 00:00:00', 'codex.rollout', 'codex', {}, NULL, 'five_hour', \
              0, '2026-11-01 00:00:00', 'rollout', 'self_serve_business_usage_based', NULL, NULL), \
             ('{tenant}', {}, '2026-11-01 00:00:00', 'codex.otel', 'codex', NULL, 'acct-6', 'five_hour', \
              10000, '2026-11-01 00:00:00', 'otel', NULL, false, true), \
             ('{tenant}', {}, '2026-11-01 00:10:00', 'codex.otel', 'codex', NULL, 'acct-6', 'five_hour', \
              10000, '2026-11-01 00:10:00', 'otel', NULL, false, true), \
             ('{tenant}', {}, '2026-10-31 23:55:00', 'codex.otel', 'codex', NULL, 'acct-7', 'five_hour', \
              10000, '2026-10-31 23:55:00', 'otel', NULL, false, true), \
             ('{tenant}', {}, '2026-11-01 00:15:00', 'codex.otel', 'codex', NULL, 'acct-7', 'five_hour', \
              10000, '2026-11-01 00:15:00', 'otel', NULL, false, true), \
             ('{tenant}', {}, '2026-11-01 00:00:00', 'codex.otel', 'codex', NULL, 'acct-8', 'five_hour', \
              10000, '2026-11-01 00:00:00', 'otel', NULL, false, true), \
             ('{tenant}', {}, '2026-11-01 00:15:00', 'codex.otel', 'codex', NULL, 'acct-8', 'five_hour', \
              10000, '2026-11-01 00:15:00', 'otel', NULL, false, true)",
            id(11),
            id(1),
            id(13),
            id(3),
            id(15),
            id(5),
            id(16),
            id(17),
            id(18),
            id(19),
            id(10),
            id(12)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream, provider, auth_mode) \
             VALUES ('{tenant}', {}, '2026-11-01 00:00:00', 'codex.otel', NULL, 'ApiKey'), \
                    ('{tenant}', {}, '2026-11-01 00:00:00', 'codex.otel', 'Azure', NULL)",
            id(2),
            id(4)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, output) VALUES \
             ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.rollout', {}, 1), \
             ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.rollout', {}, 1), \
             ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.rollout', {}, 1), \
             ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.rollout', {}, 1), \
             ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.rollout', {}, 1), \
             ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.rollout', {}, 1), \
             ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.rollout', {}, 1), \
             ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.rollout', {}, 1)",
            id(21),
            id(1),
            id(22),
            id(2),
            id(23),
            id(3),
            id(24),
            id(4),
            id(25),
            id(5),
            id(26),
            id(6),
            id(27),
            id(7),
            id(28),
            id(8)
        ),
        &[],
    );
    for unit in 6..=8 {
        link_tier_facet(&ch, tenant, (20 + unit, 30 + unit, unit), ("NULL", "NULL"));
    }
    assert_eq!(
        lines(
            &ch,
            tenant,
            "lower(hex(session_id)), account, speed, service_tier, billing_kind",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [
            format!("{:032x}\t\t\t\tincluded", 1),
            format!("{:032x}\t\t\t\tmetered", 2),
            format!("{:032x}\t\t\t\tunknown", 3),
            format!("{:032x}\t\t\t\tmetered", 4),
            format!("{:032x}\t\t\t\tmetered", 5),
            format!("{:032x}\tacct-6\tfast\tflex\toverflow", 6),
            format!("{:032x}\tacct-7\tfast\tflex\tunknown", 7),
            format!("{:032x}\tacct-8\tfast\tflex\toverflow", 8),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_codex_turn_bills_by_its_sessions_snapshot_however_long_before_the_range_it_was_fetched() {
    let ch = connect();
    let tenant = ch.new_tenant();
    // The session's last snapshot, below every limit on a ChatGPT plan, two days before the
    // session resumes.
    ch.run(
        &format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, used_basis_points, fetched_at, source, codex_plan_type) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:00', 'codex.rollout', 'codex', {}, NULL, \
              'five_hour', 2000, '2026-11-01 10:00:00', 'rollout', 'plus')",
            id(41),
            id(7)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, output) VALUES \
             ('{tenant}', {}, '2026-11-03 12:00:00', 'codex.rollout', {}, 1)",
            id(42),
            id(7)
        ),
        &[],
    );
    for from in ["2026-11-03T00:00:00Z", "2026-11-01T00:00:00Z"] {
        assert_eq!(
            lines(&ch, tenant, "billing_kind", from, "2026-11-04T00:00:00Z"),
            ["included"],
            "from {from}"
        );
    }
}

#[test]
#[ignore = "needs the services"]
fn a_codex_call_bills_by_its_sessions_snapshot_before_its_turn_not_before_the_call() {
    let ch = connect();
    let tenant = ch.new_tenant();
    // Before the turn starts at 00:00 the session is below every limit on a ChatGPT plan; at
    // 00:03, between the turn's start and its call, it is at the limit.
    ch.run(
        &format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, used_basis_points, fetched_at, source, codex_plan_type) VALUES \
             ('{tenant}', {}, '2026-10-31 23:50:00', 'codex.rollout', 'codex', {}, NULL, \
              'five_hour', 2000, '2026-10-31 23:50:00', 'rollout', 'plus'), \
             ('{tenant}', {}, '2026-11-01 00:03:00', 'codex.rollout', 'codex', {}, NULL, \
              'five_hour', 10000, '2026-11-01 00:03:00', 'rollout', 'plus')",
            id(41),
            id(7),
            id(42),
            id(7)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_turn (tenant_id, event_id, ts, stream, session_id, start_time) VALUES \
             ('{tenant}', {}, '2026-11-01 00:00:00', 'codex.rollout', {}, '2026-11-01 00:00:00')",
            id(43),
            id(7)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, turn_id, \
             output) VALUES ('{tenant}', {}, '2026-11-01 00:05:00', 'codex.rollout', {}, {}, 1)",
            id(44),
            id(7),
            id(43)
        ),
        &[],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "turn_start, billing_kind",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        ["2026-11-01 00:00:00.000000000\tincluded"]
    );
}

#[test]
#[ignore = "needs the services"]
#[expect(clippy::too_many_lines, reason = "one session per case of the rule")]
fn a_codex_call_with_no_snapshot_before_its_turn_bills_by_its_sessions_first_one_after_it() {
    let ch = connect();
    let tenant = ch.new_tenant();
    // A snapshot: its session, fetch, plan and whether ordinary usage is allowed (SQL literals),
    // and its windows as (name, stated minutes, used basis points and reset, each as SQL).
    let snapshot = |session: u32,
                    fetched: &str,
                    (plan, allowed): (&str, &str),
                    windows: &[(&str, &str, &str, &str)]| {
        windows
            .iter()
            .map(|&(window, minutes, used, resets)| {
                format!(
                    "('{tenant}', {}, '{fetched}', 'codex.rollout', 'codex', {}, NULL, '{window}', \
                      {minutes}, {used}, {resets}, '{fetched}', 'rollout', {plan}, {allowed})",
                    id(u32::try_from(random() % 1_000_000_000).expect("fits")),
                    id(session)
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let after = "2026-11-01 00:05:10";
    let plus = "'plus'";
    let later = "2026-11-01 00:06:00";
    let below = ("five_hour", "300", "4000", "'2026-11-01 04:05:00'");
    let at_limit = ("five_hour", "300", "10000", "'2026-11-01 04:05:00'");
    // Each session's one call runs at 00:05 with no snapshot before it, and its first snapshot
    // after it is fetched at 00:05:10 on a ChatGPT plan, its five-hour window stated as 300
    // minutes. Session 1: below the limit, resetting at 04:05, so its period began at 23:05:
    // included. Session 2: its window resets at 05:10, so its period began at 00:10, after the
    // call: unknown. Session 3: at the limit: unknown. Session 4: below the limit but with
    // ordinary usage refused: unknown. Session 5: as session 1, but a snapshot before its turn at
    // the limit decides: unknown. Sessions 6 and 7: a window of exactly 4,320 minutes, resetting
    // at 23:00 on 11-03 (its period began by the call: included) or at 00:10 on 11-04 (it began
    // after: unknown). Session 8 holds a second window beside session 1's: a seven-day one of
    // 10,080 minutes resetting at 00:04 on 11-08, so its period began at 00:04, a minute before
    // the call (its name's shortest length, 9,576 minutes, would place it after): included.
    // Sessions 9 and 10 hold a second window beside session 1's: a `primary` one with no stated
    // length, or a seven-day one at the limit: each unknown. Session 11: as session 1, with a
    // seven-day window whose share is unknown: unknown. Session 12: the same snapshot, but before
    // its turn: unknown. Sessions 13 and 14: as session 1, on a plan billed per credit from the
    // first token, or naming no plan: unknown. Sessions 15 and 16 hold two snapshots after the
    // call, and the first decides: at the limit at 00:05:10 and below it at 00:06 (unknown), or
    // the reverse (included). Session 17: as session 1, with a seven-day window that has no
    // reset, so its period can't be placed: unknown. Session 18: a five-hour window stated as
    // 290 minutes, resetting at 04:58, so its period began at 00:08, after the call (its name's
    // 300 minutes would place it at 23:58): unknown. Session 19: as session 1, with a seven-day
    // window resetting at 00:00 on 11-07 that states no length (its name's length would place
    // its period before the call): unknown.
    let snapshots = [
        snapshot(1, after, (plus, "NULL"), &[below]),
        snapshot(
            2,
            after,
            (plus, "NULL"),
            &[("five_hour", "300", "4000", "'2026-11-01 05:10:00'")],
        ),
        snapshot(3, after, (plus, "NULL"), &[at_limit]),
        snapshot(4, after, (plus, "false"), &[below]),
        snapshot(5, after, (plus, "NULL"), &[below]),
        snapshot(5, "2026-11-01 00:00:00", (plus, "NULL"), &[at_limit]),
        snapshot(
            6,
            after,
            (plus, "NULL"),
            &[("minutes_4320", "4320", "4000", "'2026-11-03 23:00:00'")],
        ),
        snapshot(
            7,
            after,
            (plus, "NULL"),
            &[("minutes_4320", "4320", "4000", "'2026-11-04 00:10:00'")],
        ),
        snapshot(
            8,
            after,
            (plus, "NULL"),
            &[
                below,
                ("seven_day", "10080", "1000", "'2026-11-08 00:04:00'"),
            ],
        ),
        snapshot(
            9,
            after,
            (plus, "NULL"),
            &[below, ("primary", "NULL", "1000", "'2026-11-01 04:05:00'")],
        ),
        snapshot(
            10,
            after,
            (plus, "NULL"),
            &[
                below,
                ("seven_day", "10080", "10000", "'2026-11-07 00:00:00'"),
            ],
        ),
        snapshot(
            11,
            after,
            (plus, "NULL"),
            &[
                below,
                ("seven_day", "10080", "NULL", "'2026-11-07 00:00:00'"),
            ],
        ),
        snapshot(
            12,
            "2026-11-01 00:00:00",
            (plus, "NULL"),
            &[
                below,
                ("seven_day", "10080", "NULL", "'2026-11-07 00:00:00'"),
            ],
        ),
        snapshot(
            13,
            after,
            ("'self_serve_business_usage_based'", "NULL"),
            &[below],
        ),
        snapshot(14, after, ("NULL", "NULL"), &[below]),
        snapshot(15, after, (plus, "NULL"), &[at_limit]),
        snapshot(15, later, (plus, "NULL"), &[below]),
        snapshot(16, after, (plus, "NULL"), &[below]),
        snapshot(16, later, (plus, "NULL"), &[at_limit]),
        snapshot(
            17,
            after,
            (plus, "NULL"),
            &[below, ("seven_day", "10080", "1000", "NULL")],
        ),
        snapshot(
            18,
            after,
            (plus, "NULL"),
            &[("five_hour", "290", "4000", "'2026-11-01 04:58:00'")],
        ),
        snapshot(
            19,
            after,
            (plus, "NULL"),
            &[
                below,
                ("seven_day", "NULL", "1000", "'2026-11-07 00:00:00'"),
            ],
        ),
    ];
    ch.run(
        &format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, window_minutes, used_basis_points, resets_at, fetched_at, source, \
             codex_plan_type, codex_is_ordinary_usage_allowed) VALUES {}",
            snapshots.join(", ")
        ),
        &[],
    );
    let expected = [
        "included", "unknown", "unknown", "unknown", "unknown", "included", "unknown", "included",
        "unknown", "unknown", "unknown", "unknown", "unknown", "unknown", "unknown", "included",
        "unknown", "unknown", "unknown",
    ];
    let calls: Vec<String> = (1_u32..)
        .take(expected.len())
        .map(|session| {
            format!(
                "('{tenant}', {}, '2026-11-01 00:05:00', 'codex.rollout', {}, 1)",
                id(100 + session),
                id(session)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, output) \
             VALUES {}",
            calls.join(", ")
        ),
        &[],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "lower(hex(session_id)), billing_kind",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        expected
            .iter()
            .zip(1_u32..)
            .map(|(kind, session)| format!("{session:032x}\t{kind}"))
            .collect::<Vec<_>>()
    );
}

#[test]
#[ignore = "needs the services"]
fn a_codex_calls_first_snapshot_after_it_decides_however_far_after_it_lies() {
    let ch = connect();
    let tenant = ch.new_tenant();
    // The session's one call runs at 00:05 on 11-01, and its only snapshot comes two days later,
    // below the limit on a ChatGPT plan, its seven-day window of 10,080 minutes resetting at 00:00
    // on 11-07, so its period began at 00:00 on 10-31, before the call.
    ch.run(
        &format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, window_minutes, used_basis_points, resets_at, fetched_at, source, \
             codex_plan_type) VALUES ('{tenant}', {}, '2026-11-03 00:00:00', 'codex.rollout', \
             'codex', {}, NULL, 'seven_day', 10080, 1000, '2026-11-07 00:00:00', \
             '2026-11-03 00:00:00', 'rollout', 'plus')",
            id(11),
            id(1)
        ),
        &[],
    );
    let call = |n: u32, session: u32, ts: &str| {
        ch.run(
            &format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, output) \
                 VALUES ('{tenant}', {}, '{ts}', 'codex.rollout', {}, 1)",
                id(n),
                id(session)
            ),
            &[],
        );
    };
    let kinds = || {
        lines(
            &ch,
            tenant,
            "lower(hex(session_id)), billing_kind",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z",
        )
    };
    let expected = [format!("{:032x}\tincluded", 1)];
    call(21, 1, "2026-11-01 00:05:00");
    assert_eq!(kinds(), expected, "stored alone");
    // Another session's later call, stored in the same batch, reaches further.
    call(22, 2, "2026-11-02 12:00:00");
    assert_eq!(kinds(), expected, "stored with a later call");
}

#[test]
#[ignore = "needs the services"]
fn a_people_lookup_keyed_by_one_tenant_never_returns_the_other_tenants_person() {
    let ch = connect();
    let (a, b) = (ch.new_tenant(), ch.new_tenant());
    let host = host_id(random());
    let people = [
        (a, add_person(a, "Ada", &[Identity::Host(host)])),
        (b, add_person(b, "Ada", &[Identity::Host(host)])),
    ];
    for (tenant, person_id) in people {
        ch.run(
            &format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, host, stream, output) VALUES \
                 ('{tenant}', {}, '2026-11-01 00:00:00', '{host}', 'codex.rollout', 1)",
                id(1)
            ),
            &[],
        );
        assert_eq!(
            lines(
                &ch,
                tenant,
                "person_id",
                "2026-11-01T00:00:00Z",
                "2026-11-02T00:00:00Z"
            ),
            [person_id.to_string()]
        );
    }
}

#[test]
#[ignore = "needs the services"]
fn the_costliest_sessions_keep_each_billing_kinds_cost_their_turns_and_top_model() {
    let ch = connect();
    seed_prices(&ch, price_catalog());
    let tenant = ch.new_tenant();
    // Session 9 runs two Opus 5.5 calls with no account or quota samples (`unknown`) and one
    // through Bedrock (`metered`); session 8 one `unknown` call. A million output tokens cost $20.
    // Session 7 runs two Haiku 5.5 calls at $0.50 each and one Sonnet 5.5 call at $0.70: its
    // costliest line is Sonnet's, but it spent the most on Haiku.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, requested_model, \
             served_model, output) VALUES \
             ('{tenant}', {}, '2026-11-01 00:00:01', 'claude-code.transcript', {}, NULL, 'claude-opus-5-5', 1000000), \
             ('{tenant}', {}, '2026-11-01 00:00:02', 'claude-code.transcript', {}, NULL, 'claude-opus-5-5', 1000000), \
             ('{tenant}', {}, '2026-11-01 00:00:03', 'claude-code.transcript', {}, \
              'us.anthropic.claude-opus-5-5', 'claude-opus-5-5', 1000000), \
             ('{tenant}', {}, '2026-11-01 00:00:04', 'claude-code.transcript', {}, NULL, 'claude-opus-5-5', 1000000), \
             ('{tenant}', {}, '2026-11-01 00:00:05', 'claude-code.transcript', {}, NULL, 'claude-haiku-5-5', 1000000), \
             ('{tenant}', {}, '2026-11-01 00:00:06', 'claude-code.transcript', {}, NULL, 'claude-haiku-5-5', 1000000), \
             ('{tenant}', {}, '2026-11-01 00:00:07', 'claude-code.transcript', {}, NULL, 'claude-sonnet-5-5', 70000)",
            id(1),
            id(9),
            id(2),
            id(9),
            id(4),
            id(9),
            id(3),
            id(8),
            id(5),
            id(7),
            id(6),
            id(7),
            id(10),
            id(7)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             title, cwd, turn_count) VALUES ('{tenant}', {s}, {s}, 'claude-code', \
             '2026-11-01 00:00:00', 'Renamed', '/work/a', 2)",
            s = id(9)
        ),
        &[],
    );
    let range = TimeRange::new(at("2026-11-01T00:00:00Z"), at("2026-11-02T00:00:00Z"))
        .expect("a valid range");
    let query = scry_feature_usage_cost::costliest_sessions(range, 8, SpendBasis::Spent);
    metric_defs::store_checked(&ch, tenant);
    let rows = ch.reading(tenant).fetch(&query);
    // Each row: session, harness, title, cwd, model, turns, calls, tokens, new tokens, then
    // the included, overflow, metered and unknown costs and the unpriced lines.
    assert_eq!(
        rows,
        [
            format!(
                "{:032x}\tclaude-code\tRenamed\t/work/a\tclaude-opus-5-5\t2\t3\t3000000\t3000000\t0\t0\t20000000000\t40000000000\t0",
                9
            ),
            format!(
                "{:032x}\tclaude-code\t\\N\t\\N\tclaude-opus-5-5\t0\t1\t1000000\t1000000\t0\t0\t0\t20000000000\t0",
                8
            ),
            format!(
                "{:032x}\tclaude-code\t\\N\t\\N\tclaude-haiku-5-5\t0\t3\t2070000\t2070000\t0\t0\t0\t1700000000\t0",
                7
            ),
        ]
    );
    // The read of stored facts keeps to the sessions with calls in range.
    let plan = ch.reading(tenant).explain(&query);
    assert_a_read_keeps_to(&plan, ".core_session_fact", "session_id in");
}

#[test]
#[ignore = "needs the services"]
fn the_costliest_sessions_rank_by_their_total_by_money_spent_or_by_plan_value() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Codex session 61 runs under a plan below its limits: $20.0002 included, its 1,000 cache
    // reads $0.0002 and no new token. Session 62 bills an API key for the same calls: $20.0002
    // metered, so it ties 61 on the total. Session 63 has no billing evidence: $30 unknown.
    let (included, metered, unknown) = (id(61), id(62), id(63));
    ch.run(
        &format!(
            "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream, auth_mode) VALUES \
             ('{tenant}', {metered}, '2026-11-01 00:00:00', 'codex.otel', 'ApiKey')"
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, used_basis_points, fetched_at, source, codex_plan_type) VALUES \
             ('{tenant}', {}, '2026-11-01 00:00:00', 'codex.rollout', 'codex', {included}, NULL, \
              'five_hour', 2000, '2026-11-01 00:00:00', 'rollout', 'plus')",
            id(64)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model, \
             cache_read, output) VALUES \
             ('{tenant}', {}, '2026-11-01 01:00:00', 'codex.rollout', {included}, '{m}', 1000, 1000000), \
             ('{tenant}', {}, '2026-11-01 01:00:00', 'codex.rollout', {metered}, '{m}', 1000, 1000000), \
             ('{tenant}', {}, '2026-11-01 01:00:00', 'codex.rollout', {unknown}, '{m}', 0, 1500000)",
            id(65),
            id(66),
            id(67)
        ),
        &[],
    );
    metric_defs::store_checked(&ch, tenant);
    let range = TimeRange::new(at("2026-11-01T00:00:00Z"), at("2026-11-02T00:00:00Z"))
        .expect("a valid range");
    // Each: session, tokens, new tokens, included, metered and unknown costs.
    let ranked = |basis| -> Vec<String> {
        ch.reading(tenant)
            .fetch(&scry_feature_usage_cost::costliest_sessions(
                range, 8, basis,
            ))
            .iter()
            .map(|row| {
                let columns: Vec<&str> = row.split('\t').collect();
                [0, 7, 8, 9, 11, 12].map(|column| columns[column]).join(" ")
            })
            .collect()
    };
    let included_row = format!("{} 1001000 1000000 20000200000 0 0", session(61));
    let metered_row = format!("{} 1001000 1000000 0 20000200000 0", session(62));
    let unknown_row = format!("{} 1500000 1500000 0 0 30000000000", session(63));
    // Sessions equal in the basis rank by money spent, then plan value: the total puts metered 62
    // above included 61, ahead of its lower id.
    assert_eq!(
        ranked(SpendBasis::Total),
        [
            unknown_row.clone(),
            metered_row.clone(),
            included_row.clone()
        ]
    );
    assert_eq!(
        ranked(SpendBasis::Spent),
        [
            metered_row.clone(),
            included_row.clone(),
            unknown_row.clone()
        ]
    );
    assert_eq!(
        ranked(SpendBasis::PlanValue),
        [included_row, metered_row, unknown_row]
    );
}

#[test]
#[ignore = "needs the services"]
fn both_costliest_lists_show_the_stored_folder_of_a_session_whose_own_row_states_none() {
    let ch = connect();
    let tenant = ch.new_tenant();
    // Session 8 is Antigravity's, whose own row never states its folder. Session 9 is a Codex
    // session with no rollout, so it has no row of its own.
    let (antigravity, codex) = (id(8), id(9));
    for insert in [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model, \
             output) VALUES ('{tenant}', {}, '2026-11-01 00:00:01', 'antigravity.transcript', \
             {antigravity}, 'unpriced-z', 20)",
            id(1)
        ),
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             requested_model, check_output) VALUES ('{tenant}', {}, '2026-11-01 00:00:02', \
             'codex.otel', {codex}, 'unpriced-z', 10)",
            id(2)
        ),
        format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) VALUES \
             ('{tenant}', {antigravity}, '2026-11-01 00:00:00', 'antigravity.transcript', \
              'antigravity')"
        ),
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             cwd) VALUES \
             ('{tenant}', {antigravity}, {antigravity}, 'antigravity', '2026-11-01 00:00:00', '/work/a'), \
             ('{tenant}', {codex}, {codex}, 'codex', '2026-11-01 00:00:00', '/work/b')"
        ),
    ] {
        ch.run(&insert, &[]);
    }
    metric_defs::store_checked(&ch, tenant);
    let range = TimeRange::new(at("2026-11-01T00:00:00Z"), at("2026-11-02T00:00:00Z"))
        .expect("a valid range");
    let sessions = scry_feature_usage_cost::costliest_sessions(range, 8, SpendBasis::Spent);
    let trees = scry_feature_usage_cost::costliest_trees(range, 8, SpendBasis::Spent);
    let folders = |rows: Vec<String>| -> Vec<String> {
        rows.iter()
            .map(|row| {
                let columns: Vec<&str> = row.split('\t').collect();
                [0, 1, 3].map(|column| columns[column]).join(" ")
            })
            .collect()
    };
    let expected = [
        format!("{} antigravity /work/a", session(8)),
        format!("{} codex /work/b", session(9)),
    ];
    assert_eq!(folders(ch.reading(tenant).fetch(&sessions)), expected);
    assert_eq!(folders(ch.reading(tenant).fetch(&trees)), expected);
}

#[test]
#[ignore = "needs the services"]
fn a_costliest_session_or_tree_stored_twice_counts_its_spend_once_and_shows_its_newest_facts() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Session 71 makes one $2 call, and its facts were stored twice, first in another folder.
    let s = id(71);
    for insert in [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model, \
             output) VALUES ('{tenant}', {}, '2026-11-01 00:00:01', 'claude-code.transcript', \
             {s}, '{m}', 100000)",
            id(72)
        ),
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, generation, root_session_id, \
             harness, start, cwd) VALUES \
             ('{tenant}', {s}, 1, {s}, 'claude-code', '2026-11-01 00:00:00', '/work/old')"
        ),
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, generation, root_session_id, \
             harness, start, cwd) VALUES \
             ('{tenant}', {s}, 2, {s}, 'claude-code', '2026-11-01 00:00:00', '/work/a')"
        ),
    ] {
        ch.run(&insert, &[]);
    }
    metric_defs::store_checked(&ch, tenant);
    let range = TimeRange::new(at("2026-11-01T00:00:00Z"), at("2026-11-02T00:00:00Z"))
        .expect("a valid range");
    // The columns both rollups share: session, harness, title, cwd, model, turns, calls, tokens,
    // new tokens, the four billing kinds' costs and the unpriced lines.
    let shared = |rows: Vec<String>| -> Vec<String> {
        rows.iter()
            .map(|row| row.split('\t').take(14).collect::<Vec<_>>().join(" "))
            .collect()
    };
    let expected = [format!(
        "{} claude-code \\N /work/a {m} 0 1 100000 100000 0 0 0 2000000000 0",
        session(71)
    )];
    let sessions = scry_feature_usage_cost::costliest_sessions(range, 8, SpendBasis::Spent);
    let trees = scry_feature_usage_cost::costliest_trees(range, 8, SpendBasis::Spent);
    assert_eq!(shared(ch.reading(tenant).fetch(&sessions)), expected);
    assert_eq!(shared(ch.reading(tenant).fetch(&trees)), expected);
}

/// Maps the model id `alias` to `model`'s prices for all of history, as a person's row, then
/// reloads the dictionaries.
fn map_model(ch: &ClickHouse, alias: &str, model: &str) {
    block_on(async {
        let stores = TestStores::migrated_for(&sets()).await;
        stores
            .postgres
            .fetch(
                site_tenant(),
                &scry_feature_usage_cost::add_model_alias(
                    &alias.parse().expect("a model id"),
                    &model.parse().expect("a model id"),
                    "1970-01-01".parse().expect("a day"),
                ),
            )
            .await
            .expect("maps the model");
    });
    reload_prices(ch);
}

#[test]
#[ignore = "needs the services"]
fn a_call_is_priced_by_its_speed_tier_region_catalog_match_and_mapping() {
    let ch = connect();
    seed_prices(&ch, price_catalog());
    // A person's mapping of an id the catalog would price as Opus 5.5 to Haiku 5.5's prices.
    let mapped = format!("claude-opus-5-5-{:x}", random());
    map_model(&ch, &mapped, "claude-haiku-5-5");
    let tenant = ch.new_tenant();
    // (call, stream, model, speed, service tier, region, input, output).
    let calls = [
        // Opus 5.5 fast in the US region: the supplement's fast row times 1.1, $8.80.
        (
            1,
            "claude-code.transcript",
            "claude-opus-5-5",
            "fast",
            "",
            "us",
            1_000_000,
            0,
        ),
        // A region no row names takes the region-less row, $4.
        (
            2,
            "claude-code.transcript",
            "claude-opus-5-5",
            "",
            "",
            "global",
            1_000_000,
            0,
        ),
        // A dated id the catalog's rule prices as Opus 5.5, $4.
        (
            3,
            "claude-code.transcript",
            "claude-opus-5-5-20261101",
            "",
            "",
            "",
            1_000_000,
            0,
        ),
        // The person's mapping wins over the catalog: 50,000 at Haiku 5.5's $0.10.
        (
            4,
            "claude-code.transcript",
            mapped.as_str(),
            "",
            "",
            "",
            50_000,
            0,
        ),
        // GPT-6 Luna on the flex tier: $0.05 input and $0.25 output per million.
        (
            5,
            "codex.rollout",
            "gpt-6-luna",
            "",
            "flex",
            "",
            100_000,
            1_000_000,
        ),
        // Above its 272,000-token long-prompt size, flex's long rate: $0.10.
        (6, "codex.rollout", "gpt-6-luna", "", "flex", "", 300_000, 0),
    ];
    let rows: Vec<_> = calls
        .iter()
        .map(|&(n, stream, model, speed, tier, region, input, output)| {
            format!(
                "('{tenant}', {}, '2026-11-01 00:00:{n:02}', '{stream}', '{model}', '{speed}', \
                 '{tier}', '{region}', {input}, {output})",
                id(n)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, speed, \
             service_tier, claude_code_inference_geo, input_uncached, output) VALUES {}",
            rows.join(", ")
        ),
        &[],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "ts, priced_model, is_aliased, prompt_tier, cost_estimated_nano_usd",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [
            "2026-11-01 00:00:01.000000000\tclaude-opus-5-5\tfalse\tbase\t8800000000",
            "2026-11-01 00:00:02.000000000\tclaude-opus-5-5\tfalse\tbase\t4000000000",
            "2026-11-01 00:00:03.000000000\tclaude-opus-5-5\ttrue\tbase\t4000000000",
            "2026-11-01 00:00:04.000000000\tclaude-haiku-5-5\ttrue\tbase\t5000000",
            "2026-11-01 00:00:05.000000000\tgpt-6-luna\tfalse\tbase\t255000000",
            "2026-11-01 00:00:06.000000000\tgpt-6-luna\tfalse\tlong\t30000000",
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_claude_code_call_with_no_served_speed_takes_its_attempts_requested_one() {
    let ch = connect();
    seed_prices(&ch, price_catalog());
    let tenant = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_claude_code_api_request (tenant_id, event_id, ts, stream, session_id, \
             requested_speed) VALUES ('{tenant}', {}, '2026-11-01 00:00:00', 'claude-code.otel', \
             {}, 'fast')",
            id(2),
            id(9)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
             claude_code_api_request_id, served_model, input_uncached) VALUES ('{tenant}', {}, \
             '2026-11-01 00:00:00', 'claude-code.transcript', {}, {}, 'claude-opus-5-5', 1000000)",
            id(1),
            id(9),
            id(2)
        ),
        &[],
    );
    // A million uncached input tokens at Opus 5.5's fast rate, $8.
    assert_eq!(
        lines(
            &ch,
            tenant,
            "speed, cost_estimated_nano_usd",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        ["fast\t8000000000"]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_long_us_prompt_keeps_the_regions_multiplier() {
    let ch = connect();
    let m = model("m-us-long");
    // Shaped like Opus 4.6's rows: long-context prices until 2026-03-13, flat ones after, and
    // the US region's own rows of each tier.
    let catalog = PriceCatalog::parse(
        &format!(
            r#"[[model]]
id = "{m}"
equals = ["{m}"]
long_prompt_above_tokens = 200000
source = "https://example.com"
read_on = "2026-11-04"
[[model.price]]
speed = "standard"
prompt_tier = "base"
input_uncached = "5"
[[model.price]]
speed = "standard"
prompt_tier = "long"
input_uncached = "10"
[[model.price]]
speed = "standard"
prompt_tier = "long"
effective_from = "2026-03-13"
input_uncached = "5"
[[model.price]]
speed = "standard"
region = "us"
prompt_tier = "base"
input_uncached = "5.5"
[[model.price]]
speed = "standard"
region = "us"
prompt_tier = "long"
input_uncached = "11"
[[model.price]]
speed = "standard"
region = "us"
prompt_tier = "long"
effective_from = "2026-03-13"
input_uncached = "6"
"#
        ),
        "[]",
    )
    .expect("parses");
    seed_prices(&ch, &catalog);
    let tenant = ch.new_tenant();
    // 250,000 uncached input tokens pass the 200,000-token long-prompt size: in the US region,
    // $11 a million before 2026-03-13 and $6 from then, never the region-less long rows' $10
    // and $5 or the region's base $5.50; 200,000 stay base.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, \
             claude_code_inference_geo, input_uncached) VALUES \
             ('{tenant}', {}, '2026-02-20 00:00:01', 'claude-code.transcript', '{m}', 'us', 250000), \
             ('{tenant}', {}, '2026-02-20 00:00:02', 'claude-code.transcript', '{m}', '', 250000), \
             ('{tenant}', {}, '2026-11-01 00:00:01', 'claude-code.transcript', '{m}', 'us', 250000), \
             ('{tenant}', {}, '2026-11-01 00:00:02', 'claude-code.transcript', '{m}', '', 250000), \
             ('{tenant}', {}, '2026-11-01 00:00:03', 'claude-code.transcript', '{m}', 'us', 200000)",
            id(1),
            id(2),
            id(3),
            id(4),
            id(5)
        ),
        &[],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "ts, prompt_tier, cost_estimated_nano_usd",
            "2026-02-20T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [
            "2026-02-20 00:00:01.000000000\tlong\t2750000000",
            "2026-02-20 00:00:02.000000000\tlong\t2500000000",
            "2026-11-01 00:00:01.000000000\tlong\t1500000000",
            "2026-11-01 00:00:02.000000000\tlong\t1250000000",
            "2026-11-01 00:00:03.000000000\tbase\t1100000000",
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn an_accounts_person_wins_unless_the_account_is_shared() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let (h1, h2) = (host_id(1), host_id(2));
    let quinn = add_person(tenant, "Quinn", &[Identity::Host(h1)]);
    let rae = add_person(tenant, "Rae", &[Identity::Host(h2)]);
    let pat = add_person(tenant, "Pat", &[Identity::Account("acct-p".to_owned())]);
    write_people(
        tenant,
        &scry_feature_usage_cost::put_shared_accounts(&["acct-s".to_owned()]),
    );
    // (call, host, account): a mapped account, an account marked shared (whose person its calls
    // never take), and an unmapped account used from two hosts, whose calls each take their own
    // host's person.
    let calls = [
        (1, h1, "acct-p"),
        (2, h1, "acct-s"),
        (3, h1, "acct-u"),
        (4, h2, "acct-u"),
    ];
    let call_rows: Vec<_> = calls
        .iter()
        .map(|&(n, host, _)| {
            format!(
                "('{tenant}', {}, '2026-11-01 00:00:0{n}', '{host}', 'claude-code.transcript', 1)",
                id(n)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, host, stream, output) VALUES {}",
            call_rows.join(", ")
        ),
        &[],
    );
    let facets: Vec<_> = calls
        .iter()
        .map(|&(n, _, account)| {
            format!(
                "('{tenant}', {}, '2026-11-01 00:00:0{n}', 'claude-code.otel', '{account}')",
                id(n)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, account) VALUES {}",
            facets.join(", ")
        ),
        &[],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "ts, account, person_id",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [
            format!("2026-11-01 00:00:01.000000000\tacct-p\t{pat}"),
            format!("2026-11-01 00:00:02.000000000\tacct-s\t{quinn}"),
            format!("2026-11-01 00:00:03.000000000\tacct-u\t{quinn}"),
            format!("2026-11-01 00:00:04.000000000\tacct-u\t{rae}"),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_calls_scry_person_wins_then_its_account_then_its_email_then_its_host() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let h1 = host_id(1);
    let ada = add_person(tenant, "Ada", &[Identity::ScryPerson("ada".to_owned())]);
    let pat = add_person(tenant, "Pat", &[Identity::Account("acct-p".to_owned())]);
    let eve = add_person(
        tenant,
        "Eve",
        &[Identity::Email("eve@example.com".to_owned())],
    );
    let quinn = add_person(tenant, "Quinn", &[Identity::Host(h1)]);
    write_people(
        tenant,
        &scry_feature_usage_cost::put_shared_accounts(&["acct-s".to_owned()]),
    );
    // (call, `scry.person`, account, email): the sender's person over a mapped account; a mapped
    // account over a mapped email; a mapped email with an unmapped account; a shared account's
    // email, which names no one; an unmapped `scry.person`, which falls through to the host; and
    // the sender's person on a shared account's call.
    let calls = [
        (1, "'ada'", "'acct-p'", "'eve@example.com'"),
        (2, "NULL", "'acct-p'", "'eve@example.com'"),
        (3, "NULL", "'acct-u'", "'eve@example.com'"),
        (4, "NULL", "'acct-s'", "'eve@example.com'"),
        (5, "'nobody'", "NULL", "NULL"),
        (6, "'ada'", "'acct-s'", "'eve@example.com'"),
    ];
    for (n, person, account, email) in calls {
        ch.run(
            &format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, host, stream, output) VALUES \
                 ('{tenant}', {id}, '2026-11-01 00:00:0{n}', '{h1}', 'claude-code.transcript', 1)",
                id = id(n)
            ),
            &[],
        );
        ch.run(
            &format!(
                "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, account, \
                 user_email, person) VALUES ('{tenant}', {id}, '2026-11-01 00:00:0{n}', \
                 'claude-code.otel', {account}, {email}, {person})",
                id = id(n)
            ),
            &[],
        );
    }
    // Two Codex calls whose `scry.person` or email only their `tier_of` facet carries.
    for (n, person, email) in [(7, "'ada'", "NULL"), (8, "NULL", "'eve@example.com'")] {
        ch.run(
            &format!(
                "INSERT INTO core_llm_call (tenant_id, event_id, ts, host, stream, session_id, \
                 output) VALUES ('{tenant}', {}, '2026-11-01 00:00:0{n}', '{h1}', 'codex.rollout', \
                 {}, 1)",
                id(n),
                id(n)
            ),
            &[],
        );
        link_tier_facet(&ch, tenant, (n, n + 30, n), (person, email));
    }
    assert_eq!(
        lines(
            &ch,
            tenant,
            "ts, person_id",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [ada, pat, eve, quinn, quinn, ada, ada, eve]
            .into_iter()
            .zip(1..)
            .map(|(person, n)| format!("2026-11-01 00:00:0{n}.000000000\t{person}"))
            .collect::<Vec<_>>()
    );
}

#[test]
#[ignore = "needs the services"]
fn a_record_that_isnt_a_call_takes_its_hosts_person() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let (h1, h2) = (host_id(1), host_id(2));
    let quinn = add_person(tenant, "Quinn", &[Identity::Host(h1)]);
    ch.run(
        &format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, host, stream) VALUES \
             ('{tenant}', {}, '2026-11-01 00:00:01', '{h1}', 'claude-code.transcript'), \
             ('{tenant}', {}, '2026-11-01 00:00:02', '{h2}', 'claude-code.transcript')",
            id(1),
            id(2)
        ),
        &[],
    );
    let persons = ch.reading(tenant).run(
        &format!(
            "SELECT ifNull(toString(host_person_id), '') FROM core_session AS row {} \
             WHERE row.tenant_id = {{tenant_id:UUID}} ORDER BY row.ts FORMAT TSV",
            host_person_join_sql(TenantCondition::Setting, "row")
        ),
        &[("tenant_id", tenant.to_string())],
    );
    assert_eq!(persons, format!("{quinn}\n\n"));
}

#[test]
#[ignore = "needs the services"]
fn a_features_read_of_the_people_view_sees_only_its_tenant() {
    let new_tenant = || -> TenantId { format!("{:032x}", random()).parse().expect("a UUID") };
    let (a, b) = (new_tenant(), new_tenant());
    let host = host_id(random());
    let identity = host.to_string();
    let ada = add_person(a, "Ada", &[Identity::Host(host)]);
    add_person(b, "Bob", &[Identity::Host(host)]);
    let seen = block_on(async {
        let stores = TestStores::migrated_for(&sets()).await;
        let query: CompiledQuery<serde_json::Value> = CompiledQuery::new(
            "SELECT identity_kind, identity, person_id FROM people_all_tenants \
             WHERE identity = $1",
            vec![Param::new("identity", ParamValue::Text(identity.clone()))],
        );
        stores.postgres.fetch(a, &query).await.expect("reads")
    });
    assert_eq!(
        seen,
        [serde_json::json!({
            "identity_kind": "host",
            "identity": identity,
            "person_id": ada.to_string(),
        })]
    );
}

#[test]
#[ignore = "needs the services"]
fn seeding_the_same_catalog_again_adds_no_row() {
    let catalog = supplement(
        &model("m-seed"),
        "context_window_tokens = 1000",
        r#"input_uncached = "1""#,
    );
    let added = block_on(async {
        let stores = TestStores::migrated_for(&sets()).await;
        let mut added = Vec::new();
        for _ in 0..2 {
            for statement in seed_statements(&catalog) {
                added.push(
                    stores
                        .postgres
                        .execute(site_tenant(), &statement)
                        .await
                        .expect("seeds"),
                );
            }
        }
        added
    });
    assert_eq!(added, [1, 1, 0, 0]);
}

// The rules are replaced whole: a catalog with fewer rules than the last leaves none of the
// last one's behind. In a database of its own, since the rules are install-wide.
#[test]
#[ignore = "needs the services"]
fn seeding_a_smaller_catalog_drops_the_rules_it_no_longer_holds() {
    let (kept, dropped) = (model("m-kept"), model("m-dropped"));
    let larger = PriceCatalog::parse(
        &format!(
            r#"[[model]]
id = "{kept}"
equals = ["{kept}"]
source = "https://example.com"
read_on = "2026-11-04"

[[model]]
id = "{dropped}"
equals = ["{dropped}"]
starts_with = ["{dropped}-"]
source = "https://example.com"
read_on = "2026-11-04"
"#
        ),
        "[]",
    )
    .expect("parses");
    let smaller = supplement(&kept, "", r#"input_uncached = "1""#);
    let database = DedicatedDatabase::new("model-rules");
    let rules = block_on(async {
        let stores = TestStores::migrated((*database).clone(), &sets()).await;
        for catalog in [&larger, &smaller] {
            stores
                .postgres
                .execute(site_tenant(), &model_rule_statement(catalog))
                .await
                .expect("replaces the rules");
        }
        let query: CompiledQuery<serde_json::Value> = CompiledQuery::new(
            "SELECT position, model, kind, pattern FROM model_rules ORDER BY position",
            Vec::new(),
        );
        stores
            .postgres
            .fetch(site_tenant(), &query)
            .await
            .expect("reads the rules")
    });
    assert_eq!(
        rules,
        [serde_json::json!({ "position": 1, "model": kept, "kind": "equals", "pattern": kept })]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_tenants_own_rows_neither_stand_in_for_nor_stop_the_seed() {
    let (windowed, bare) = (model("m-windowed"), model("m-bare"));
    let catalog = PriceCatalog::parse(
        &format!(
            r#"[[model]]
id = "{windowed}"
equals = ["{windowed}"]
source = "https://example.com"
read_on = "2026-11-04"
context_window_tokens = 1000
[[model.price]]
speed = "standard"
prompt_tier = "base"
input_uncached = "1"

[[model]]
id = "{bare}"
equals = ["{bare}"]
source = "https://example.com"
read_on = "2026-11-04"
[[model.price]]
speed = "standard"
prompt_tier = "base"
input_uncached = "1"
"#
        ),
        "[]",
    )
    .expect("parses");
    let seeded = block_on(async {
        let stores = TestStores::migrated_for(&sets()).await;
        // A tenant's seed-origin rows equal to the catalog's, and a model row for the model with
        // neither value, as if a seed had cleared one.
        let tenant = Param::new("tenant", ParamValue::Text(format!("{:032x}", random())));
        let models = Param::new(
            "models",
            ParamValue::TextList([windowed.clone(), bare.clone()].into()),
        );
        for statement in [
            scry_query::Statement::new(
                "INSERT INTO prices (tenant_id, model, bucket, nano_usd_per_mtok, origin) \
                 SELECT $1::uuid, model, 'input_uncached', 1000000000, 'seed' \
                 FROM unnest($2::text[]) AS model",
                vec![tenant.clone(), models.clone()],
            ),
            scry_query::Statement::new(
                "INSERT INTO models (tenant_id, model, context_window_tokens, origin) \
                 VALUES ($1::uuid, ($2::text[])[1], 1000, 'seed'), \
                        ($1::uuid, ($2::text[])[2], NULL, 'seed')",
                vec![tenant, models.clone()],
            ),
        ] {
            stores
                .postgres
                .execute(site_tenant(), &statement)
                .await
                .expect("writes the tenant's rows");
        }
        for statement in seed_statements(&catalog) {
            stores
                .postgres
                .execute(site_tenant(), &statement)
                .await
                .expect("seeds");
        }
        let install_wide = async |sql: &str| {
            let query: CompiledQuery<serde_json::Value> =
                CompiledQuery::new(sql, vec![models.clone()]);
            stores
                .postgres
                .fetch(site_tenant(), &query)
                .await
                .expect("reads the rows")
        };
        (
            install_wide(
                "SELECT model FROM prices \
                 WHERE tenant_id IS NULL AND model = ANY ($1::text[]) ORDER BY model",
            )
            .await,
            install_wide(
                "SELECT model, context_window_tokens FROM models \
                 WHERE tenant_id IS NULL AND model = ANY ($1::text[]) ORDER BY model",
            )
            .await,
        )
    });
    // Both prices, and only the windowed model: the bare one has no install-wide row to clear.
    assert_eq!(
        seeded,
        (
            vec![
                serde_json::json!({ "model": bare }),
                serde_json::json!({ "model": windowed }),
            ],
            vec![serde_json::json!({ "model": windowed, "context_window_tokens": 1000 })],
        )
    );
}

#[test]
#[ignore = "needs the services"]
fn a_later_dated_long_prompt_size_leaves_earlier_calls_tier_alone() {
    let ch = connect();
    let m = model("m-resized");
    let prices = r#"input_uncached = "1"
[[model.price]]
speed = "standard"
prompt_tier = "long"
input_uncached = "2""#;
    seed_prices(
        &ch,
        &supplement(&m, "long_prompt_above_tokens = 100", prices),
    );
    seed_prices(
        &ch,
        &supplement(
            &m,
            "long_prompt_above_tokens = 50\neffective_from = \"2026-06-01\"",
            prices,
        ),
    );
    let tenant = ch.new_tenant();
    // 70 prompt tokens: under the first size, over the one from 2026-06-01.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, \
             input_uncached) VALUES \
             ('{tenant}', {}, '2026-05-01 00:00:00', 'codex.rollout', '{m}', 70), \
             ('{tenant}', {}, '2026-07-01 00:00:00', 'codex.rollout', '{m}', 70)",
            id(1),
            id(2)
        ),
        &[],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "ts, prompt_tier",
            "2026-01-01T00:00:00Z",
            "2027-01-01T00:00:00Z"
        ),
        [
            "2026-05-01 00:00:00.000000000\tbase",
            "2026-07-01 00:00:00.000000000\tlong",
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_catalog_that_drops_a_models_window_clears_the_seeded_one() {
    let ch = connect();
    let m = model("m-cleared");
    seed_prices(
        &ch,
        &supplement(
            &m,
            "context_window_tokens = 1000",
            r#"input_uncached = "1""#,
        ),
    );
    seed_prices(&ch, &supplement(&m, "", r#"input_uncached = "1""#));
    let tenant = ch.new_tenant();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, served_model, \
             input_uncached) VALUES ('{tenant}', {}, '2026-11-01 00:00:00', 'codex.rollout', '{m}', 1)",
            id(1)
        ),
        &[],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "context_window_tokens",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        ["\\N"]
    );
}

/// The metrics' catalog: `m` at $1 uncached, $0.10 cache read and $10 output per million in a
/// 1,000-token window, and `m2` at $1 uncached in a 2,000-token window.
fn metrics_catalog(m: &str, m2: &str) -> PriceCatalog {
    PriceCatalog::parse(
        &format!(
            r#"[[model]]
id = "{m}"
equals = ["{m}"]
context_window_tokens = 1000
source = "https://example.com"
read_on = "2026-11-04"
[[model.price]]
speed = "standard"
prompt_tier = "base"
input_uncached = "1"
cache_read = "0.1"
output = "10"

[[model]]
id = "{m2}"
equals = ["{m2}"]
context_window_tokens = 2000
source = "https://example.com"
read_on = "2026-11-04"
[[model.price]]
speed = "standard"
prompt_tier = "base"
input_uncached = "1"
"#
        ),
        "[]",
    )
    .expect("parses")
}

/// The metrics' fixture, as (tenant, priced model, its second model, unpriced model) with the
/// sessions `S1` = `id(101)`, `S2` = `id(102)` and `S3` = `id(103)`:
///
/// - S1 (Claude Code): `c1` at 10:00 (100 uncached, 300 cache read, 10 output; its stop line at
///   10:06 and an OTel cost of 250,000 n$), `c2` at 10:06:10 (100 and 300), `c3` at 10:30 on the
///   unpriced model (10 uncached).
/// - S2 (Codex, signed in with an API key, so `metered`): `d0` on 2026-10-30, `d1` at 08:00 on
///   2026-11-01 (1,000 uncached), a turn cost of 999 n$ at 08:00 and an aborted request at
///   11:00.
/// - S3 (Claude Code): `c4` at 12:00, served by the second model, two iterations on the priced
///   model of 10 uncached and 30 cache read each; its own row holds 20 and 60.
fn metrics_fixture(ch: &ClickHouse) -> (TenantId, String, String, String) {
    let (m, m2, u) = (model("m-metric"), model("m2-metric"), model("u-unpriced"));
    seed_prices(ch, &metrics_catalog(&m, &m2));
    let tenant = ch.new_tenant();
    let (s1, s2, s3) = (id(101), id(102), id(103));
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, \
             served_model, input_uncached, cache_read, output) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:00', '2026-11-01 10:00:00', 'claude-code.transcript', {s1}, '{m}', 100, 300, 10), \
             ('{tenant}', {}, '2026-11-01 10:06:10', '2026-11-01 10:06:10', 'claude-code.transcript', {s1}, '{m}', 100, 300, 0), \
             ('{tenant}', {}, '2026-11-01 10:30:00', '2026-11-01 10:30:00', 'claude-code.transcript', {s1}, '{u}', 10, 0, 0), \
             ('{tenant}', {}, '2026-10-30 09:00:00', '2026-10-30 09:00:00', 'codex.rollout', {s2}, '{m}', 0, 0, 1), \
             ('{tenant}', {}, '2026-11-01 08:00:00', '2026-11-01 08:00:00', 'codex.rollout', {s2}, '{m}', 1000, 0, 0), \
             ('{tenant}', {}, '2026-11-01 12:00:00', '2026-11-01 12:00:00', 'claude-code.transcript', {s3}, '{m2}', 20, 60, 0)",
            id(1),
            id(2),
            id(3),
            id(4),
            id(5),
            id(6)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_claude_code_llm_call_iteration (tenant_id, event_id, ts, stream, \
             session_id, parent_event_id, iteration, model, input_uncached, cache_read, output) VALUES \
             ('{tenant}', {}, '2026-11-01 12:00:00', 'claude-code.transcript', {s3}, {}, 0, '{m}', 10, 30, 0), \
             ('{tenant}', {}, '2026-11-01 12:00:00', 'claude-code.transcript', {s3}, {}, 1, '{m}', 10, 30, 0)",
            id(7),
            id(6),
            id(8),
            id(6)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, session_id, \
             output) VALUES ('{tenant}', {}, '2026-11-01 10:06:00', 'claude-code.transcript', {s1}, 10)",
            id(1)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             cost_reported_nano_usd) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:00', 'claude-code.otel', {s1}, 250000)",
            id(1)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_codex_turn_cost (tenant_id, event_id, ts, stream, session_id, turn_id, \
             cost_reported_nano_usd) VALUES \
             ('{tenant}', {}, '2026-11-01 08:00:00', 'codex.otel', {s2}, {}, 999)",
            id(9),
            id(10)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_error (tenant_id, event_id, ts, stream, session_id, is_cost_unknown) \
             VALUES ('{tenant}', {}, '2026-11-01 11:00:00', 'codex.otel', {s2}, true)",
            id(11)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream, auth_mode) VALUES \
             ('{tenant}', {s2}, '2026-10-30 00:00:00', 'codex.otel', 'ApiKey')"
        ),
        &[],
    );
    (tenant, m, m2, u)
}

const DAY: (&str, &str) = ("2026-11-01T00:00:00Z", "2026-11-02T00:00:00Z");
const TOTAL: &str = "2026-11-01 00:00:00.000000000";

/// A session's id as the `session_id` dimension spells it.
fn session(n: u32) -> String {
    format!("{n:032x}")
}

#[test]
#[ignore = "needs the services"]
fn the_call_and_session_counts_count_each_once_per_series() {
    let ch = connect();
    let (tenant, m, _, u) = metrics_fixture(&ch);
    // Dimensions: model, harness, speed, billing kind, account, account kind, starter, person,
    // source.
    assert_eq!(
        metric(&ch, tenant, "usage.calls", DAY, None),
        [
            format!("{TOTAL}\t{m}\tclaude-code\t\tunknown\t\t\t\t\trecorded\t3"),
            format!("{TOTAL}\t{m}\tcodex\t\tmetered\t\t\t\t\trecorded\t1"),
            format!("{TOTAL}\t{u}\tclaude-code\t\tunknown\t\t\t\t\trecorded\t1"),
        ]
    );
    // Dimensions: model, harness, billing kind, account, account kind, person.
    assert_eq!(
        metric(&ch, tenant, "usage.sessions", DAY, None),
        [
            format!("{TOTAL}\t{m}\tclaude-code\tunknown\t\t\t\t2"),
            format!("{TOTAL}\t{m}\tcodex\tmetered\t\t\t\t1"),
            format!("{TOTAL}\t{u}\tclaude-code\tunknown\t\t\t\t1"),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn the_cost_metrics_keep_each_billing_kind_and_harness_apart() {
    let ch = connect();
    let (tenant, m, _, _) = metrics_fixture(&ch);
    // c1 230,000 n$, c2 130,000 and c4's two lines 13,000 each; d1 1,000,000; c3 is unpriced.
    assert_eq!(
        metric(&ch, tenant, "usage.cost_estimated", DAY, None),
        [
            format!("{TOTAL}\t{m}\tclaude-code\t\tunknown\t\t\t\t\trecorded\t386000"),
            format!("{TOTAL}\t{m}\tcodex\t\tmetered\t\t\t\t\trecorded\t1000000"),
        ]
    );
    assert_eq!(
        metric(&ch, tenant, "usage.session_cost_estimated", DAY, None),
        [
            format!("{TOTAL}\t{}\tunknown\t360000", session(101)),
            format!("{TOTAL}\t{}\tmetered\t1000000", session(102)),
            format!("{TOTAL}\t{}\tunknown\t26000", session(103)),
        ]
    );
    // Dimensions: harness, then the call's model; a Codex turn cost names none.
    assert_eq!(
        metric(&ch, tenant, "usage.cost_reported", DAY, None),
        [
            format!("{TOTAL}\tclaude-code\t{m}\t250000"),
            format!("{TOTAL}\tcodex\t\t999"),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_reported_cost_names_its_calls_model_when_the_call_row_falls_before_the_range() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = model("m-straddle");
    let s1 = id(301);
    // The transcript dates the call 09:59:30, its OTel log 10:00:10.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model) \
             VALUES ('{tenant}', {}, '2026-11-01 09:59:30', 'claude-code.transcript', {s1}, '{m}')",
            id(31)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             cost_reported_nano_usd) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:10', 'claude-code.otel', {s1}, 7000)",
            id(31)
        ),
        &[],
    );
    for (from, label) in [
        ("2026-11-01T10:00:00Z", "2026-11-01 10:00:00.000000000"),
        ("2026-11-01T09:59:00Z", "2026-11-01 09:59:00.000000000"),
    ] {
        assert_eq!(
            metric(
                &ch,
                tenant,
                "usage.cost_reported",
                (from, "2026-11-01T11:00:00Z"),
                None
            ),
            [format!("{label}\tclaude-code\t{m}\t7000")],
            "from {from}"
        );
    }
}

#[test]
#[ignore = "needs the services"]
fn a_reported_cost_names_a_subagent_calls_model_though_its_otel_log_names_the_root_session() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = model("m-subagent");
    let (root, agent) = (id(301), id(302));
    // The call row names the subagent's session, its OTel log the root session's.
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
             root_session_id, served_model) VALUES \
             ('{tenant}', {}, '2026-11-01 09:59:30', 'claude-code.transcript', {agent}, {root}, '{m}')",
            id(32)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             cost_reported_nano_usd) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:10', 'claude-code.otel', {root}, 7000)",
            id(32)
        ),
        &[],
    );
    for (from, label) in [
        ("2026-11-01T10:00:00Z", "2026-11-01 10:00:00.000000000"),
        ("2026-11-01T09:59:00Z", "2026-11-01 09:59:00.000000000"),
    ] {
        assert_eq!(
            metric(
                &ch,
                tenant,
                "usage.cost_reported",
                (from, "2026-11-01T11:00:00Z"),
                None
            ),
            [format!("{label}\tclaude-code\t{m}\t7000")],
            "from {from}"
        );
    }
}

#[test]
#[ignore = "needs the services"]
fn coverage_names_a_priced_call_by_its_own_model_and_an_unpriced_one_by_the_models_lacking_a_price()
{
    let ch = connect();
    let (tenant, m, m2, u) = metrics_fixture(&ch);
    // Dimensions: status, model, harness. c4's lines ran on the priced model, but the call is
    // the second model's.
    assert_eq!(
        metric(&ch, tenant, "usage.coverage", DAY, None),
        [
            format!("{TOTAL}\taborted\t\tcodex\t1"),
            format!("{TOTAL}\tpriced\t{m}\tclaude-code\t2"),
            format!("{TOTAL}\tpriced\t{m}\tcodex\t1"),
            format!("{TOTAL}\tpriced\t{m2}\tclaude-code\t1"),
            format!("{TOTAL}\tunpriced\t{u}\tclaude-code\t1"),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn the_cache_metrics_read_the_shares_and_the_idle_gaps_from_each_calls_end() {
    let ch = connect();
    let (tenant, m, m2, u) = metrics_fixture(&ch);
    // (300 + 300 + 30 + 30) cache reads over (400 + 400 + 40 + 40) input-side tokens.
    assert_eq!(
        metric(&ch, tenant, "usage.cache_read_share", DAY, None),
        [
            format!("{TOTAL}\t{m}\tclaude-code\t0.75"),
            format!("{TOTAL}\t{m}\tcodex\t0"),
            format!("{TOTAL}\t{u}\tclaude-code\t0"),
        ]
    );
    // c2 starts 10 s after c1's stop line, so it hits; c3 starts 23 minutes after c2; d1 is S2's
    // first call since one more than a day before the range. Querying from two days earlier
    // counts the same calls in the same bucket. A model whose calls all hit counts 0.
    let misses = [
        format!("{TOTAL}\t{m}\tclaude-code\t0"),
        format!("{TOTAL}\t{m}\tcodex\t1"),
        format!("{TOTAL}\t{m2}\tclaude-code\t0"),
        format!("{TOTAL}\t{u}\tclaude-code\t1"),
    ];
    assert_eq!(
        metric(&ch, tenant, "usage.cache_misses_after_idle", DAY, None),
        misses
    );
    let wider: Vec<_> = metric(
        &ch,
        tenant,
        "usage.cache_misses_after_idle",
        ("2026-10-30T00:00:00Z", "2026-11-02T00:00:00Z"),
        Some("1d"),
    )
    .into_iter()
    .filter(|row| row.starts_with(TOTAL))
    .collect();
    assert_eq!(wider, misses);
}

#[test]
#[ignore = "needs the services"]
fn a_calls_idle_gap_reads_its_previous_calls_stop_line_after_to_and_its_one_hour_write() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let (a, b, c) = (model("m-idle-a"), model("m-idle-b"), model("m-idle-c"));
    // Session 201: `p` at 10:00 with no `end_time`, its stop line at 10:07; `n` starts at 10:06,
    // before `p` ended, so it hits whether or not the range reaches 10:07. Session 202: a
    // one-hour cache write ending 12:00, the next call at 12:30, inside the hour, so it hits.
    // Session 203: the same write ending 14:00, the next call at 15:01, past the hour.
    let (s1, s2, s3) = (id(201), id(202), id(203));
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, end_time, stream, \
             session_id, served_model, input_uncached, cache_write_1h) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:00', '2026-11-01 10:00:00', NULL, 'claude-code.transcript', {s1}, '{a}', 1, 0), \
             ('{tenant}', {}, '2026-11-01 10:06:00', '2026-11-01 10:06:00', NULL, 'claude-code.transcript', {s1}, '{a}', 1, 0), \
             ('{tenant}', {}, '2026-11-01 12:00:00', '2026-11-01 12:00:00', '2026-11-01 12:00:00', 'claude-code.transcript', {s2}, '{b}', 1, 1), \
             ('{tenant}', {}, '2026-11-01 12:30:00', '2026-11-01 12:30:00', NULL, 'claude-code.transcript', {s2}, '{b}', 1, 0), \
             ('{tenant}', {}, '2026-11-01 14:00:00', '2026-11-01 14:00:00', '2026-11-01 14:00:00', 'claude-code.transcript', {s3}, '{c}', 1, 1), \
             ('{tenant}', {}, '2026-11-01 15:01:00', '2026-11-01 15:01:00', NULL, 'claude-code.transcript', {s3}, '{c}', 1, 0)",
            id(21),
            id(22),
            id(23),
            id(24),
            id(25),
            id(26)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, session_id, \
             output) VALUES ('{tenant}', {}, '2026-11-01 10:07:00', 'claude-code.transcript', {s1}, 1)",
            id(21)
        ),
        &[],
    );
    let start = "2026-11-01 10:00:00.000000000";
    assert_eq!(
        metric(
            &ch,
            tenant,
            "usage.cache_misses_after_idle",
            ("2026-11-01T10:00:00Z", "2026-11-01T10:06:30Z"),
            None
        ),
        [format!("{start}\t{a}\tclaude-code\t0")]
    );
    assert_eq!(
        metric(
            &ch,
            tenant,
            "usage.cache_misses_after_idle",
            ("2026-11-01T10:00:00Z", "2026-11-01T16:00:00Z"),
            None
        ),
        [
            format!("{start}\t{a}\tclaude-code\t0"),
            format!("{start}\t{b}\tclaude-code\t0"),
            format!("{start}\t{c}\tclaude-code\t1"),
        ]
    );
}

/// A model priced as Opus 5.5 is, per million tokens: input $4, cache read $0.20, five-minute
/// cache write $5, one-hour cache write $8, output $20.
fn cache_priced_model(ch: &ClickHouse) -> String {
    let m = model("m-rebuild");
    seed_prices(
        ch,
        &supplement(
            &m,
            "",
            "input_uncached = \"4\"\ncache_read = \"0.2\"\ncache_write_5m = \"5\"\n\
             cache_write_1h = \"8\"\noutput = \"20\"",
        ),
    );
    m
}

#[test]
#[ignore = "needs the services"]
fn the_rebuild_cost_is_the_whole_cache_write_cost_of_a_claude_code_call_after_an_idle_gap() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Session 301, Claude Code: a first call; a warm call 110 s after it ended, whose 2,000-token
    // write costs nothing here; then a call 28 minutes after that, past the five-minute cache.
    // Session 302, Codex: the same gap, with writes that never count.
    let (s1, s2) = (id(301), id(302));
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, end_time, stream, \
             session_id, served_model, cache_write_5m, cache_write_1h) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:00', '2026-11-01 10:00:00', '2026-11-01 10:00:10', 'claude-code.transcript', {s1}, '{m}', 1000, 0), \
             ('{tenant}', {}, '2026-11-01 10:02:00', '2026-11-01 10:02:00', '2026-11-01 10:02:10', 'claude-code.transcript', {s1}, '{m}', 2000, 0), \
             ('{tenant}', {}, '2026-11-01 10:30:00', '2026-11-01 10:30:00', '2026-11-01 10:30:10', 'claude-code.transcript', {s1}, '{m}', 100000, 30000), \
             ('{tenant}', {}, '2026-11-01 10:00:00', '2026-11-01 10:00:00', '2026-11-01 10:00:10', 'codex.rollout', {s2}, '{m}', 1000, 0), \
             ('{tenant}', {}, '2026-11-01 10:30:00', '2026-11-01 10:30:00', '2026-11-01 10:30:10', 'codex.rollout', {s2}, '{m}', 1000, 0)",
            id(311),
            id(312),
            id(313),
            id(314),
            id(315)
        ),
        &[],
    );
    // 100,000 tokens at $5 and 30,000 at $8 per million: $0.50 + $0.24. Dimensions: model,
    // harness, billing kind, session.
    assert_eq!(
        metric(
            &ch,
            tenant,
            "usage.cache_rebuild_cost",
            ("2026-11-01T10:00:00Z", "2026-11-01T11:00:00Z"),
            None
        ),
        [format!(
            "2026-11-01 10:00:00.000000000\t{m}\tclaude-code\tunknown\t{}\t740000000",
            session(301)
        )]
    );
}

#[test]
#[ignore = "needs the services"]
fn the_costliest_trees_roll_a_child_sessions_spend_into_a_root_that_started_before_the_range() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Root 401 started the day before with a $20 call, outside the range, and makes a $2 call in
    // it, 11 hours after, which writes nothing. Its child 402 makes a $10 call, then 35 minutes
    // later a 200,000-token five-minute write, $1, a rebuild. Session 403, with no stored facts
    // yet, is its own root and spends $8.
    let (root, child, other) = (id(401), id(402), id(403));
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, end_time, stream, \
             session_id, served_model, cache_write_5m, output) VALUES \
             ('{tenant}', {}, '2026-10-31 23:00:00', '2026-10-31 23:00:00', '2026-10-31 23:00:10', 'claude-code.transcript', {root}, '{m}', 0, 1000000), \
             ('{tenant}', {}, '2026-11-01 10:00:00', '2026-11-01 10:00:00', '2026-11-01 10:00:10', 'claude-code.transcript', {root}, '{m}', 0, 100000), \
             ('{tenant}', {}, '2026-11-01 10:05:00', '2026-11-01 10:05:00', '2026-11-01 10:05:10', 'claude-code.transcript', {child}, '{m}', 0, 500000), \
             ('{tenant}', {}, '2026-11-01 10:40:00', '2026-11-01 10:40:00', '2026-11-01 10:40:10', 'claude-code.transcript', {child}, '{m}', 200000, 0), \
             ('{tenant}', {}, '2026-11-01 10:10:00', '2026-11-01 10:10:00', '2026-11-01 10:10:10', 'claude-code.transcript', {other}, '{m}', 0, 400000)",
            id(411),
            id(412),
            id(413),
            id(414),
            id(415)
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             title, cwd, turn_count, compaction_count, context_peak_tokens, context_window_tokens) \
             VALUES \
             ('{tenant}', {root}, {root}, 'claude-code', '2026-10-31 23:00:00', 'First', \
              '/work/root', 1, 2, 500, 1000), \
             ('{tenant}', {child}, {root}, 'claude-code', '2026-11-01 10:05:00', 'Child', \
              '/work/child', 3, 5, 900, 1000)"
        ),
        &[],
    );
    // The OTel record and stop line of the root's call in range, so every read of the plan has a
    // row of the tenant.
    let call = id(412);
    for insert in [
        format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id) VALUES \
             ('{tenant}', {call}, '2026-11-01 10:00:10', 'claude-code.otel', {root})"
        ),
        format!(
            "INSERT INTO core_claude_code_llm_call_end (tenant_id, event_id, ts, stream, \
             session_id, output) VALUES ('{tenant}', {call}, '2026-11-01 10:00:10', \
             'claude-code.transcript', {root}, 100000)"
        ),
    ] {
        ch.run(&insert, &[]);
    }
    let range = TimeRange::new(at("2026-11-01T10:00:00Z"), at("2026-11-01T11:00:00Z"))
        .expect("a valid range");
    let query = scry_feature_usage_cost::costliest_trees(range, 8, SpendBasis::Spent);
    metric_defs::store_checked(&ch, tenant);
    // Each row: root, harness, title, cwd, model, turns, calls, tokens, new tokens, the tree's included,
    // overflow, metered and unknown costs, unpriced lines, the root's own four costs, children,
    // compactions, context peak and window, then the four kinds' rebuild costs.
    assert_eq!(
        ch.reading(tenant).fetch(&query),
        [
            format!(
                "{}\tclaude-code\tFirst\t/work/root\t{m}\t1\t3\t800000\t800000\t0\t0\t0\t13000000000\t0\t\
                 0\t0\t0\t2000000000\t1\t2\t500\t1000\t0\t0\t0\t1000000000",
                session(401)
            ),
            format!(
                "{}\tclaude-code\t\\N\t\\N\t{m}\t0\t1\t400000\t400000\t0\t0\t0\t8000000000\t0\t\
                 0\t0\t0\t8000000000\t0\t0\t\\N\t\\N\t0\t0\t0\t0",
                session(403)
            ),
        ]
    );
    // No read of the stored facts scans the tenant: `root_session_id` is off the table's key.
    assert_reads_are_keyed(
        &ch,
        tenant,
        &query,
        &[
            ("core_claude_code_llm_call_end", "session_id", 0),
            // Unkeyed by session: `llm_call_idle_gaps` reads the calls in range by `ts`, and the
            // facets counted as calls by the tenant alone, as its own fixture states.
            ("core_llm_call", "session_id", 1),
            // `llm_usage_lines` reads its sessions' newest batches by a set of
            // `(session_id, linker_version, generation)`, which no `session_id in` condition
            // spells.
            ("core_llm_call_line", "session_id", 1),
            ("core_llm_call_otel", "ts", 2),
            ("core_session_fact", "session_id", 0),
        ],
    );
}

#[test]
#[ignore = "needs the services"]
fn the_costliest_trees_keep_each_billing_kind_apart_and_rank_by_their_total_by_money_spent_or_by_plan_value()
 {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Root 501 runs Claude Code through Bedrock (`metered`): a $2 call, then 40 minutes later a
    // 200,000-token five-minute write, $1, a rebuild. Its child 502 makes a $1 call. Root 503,
    // a Codex session on a Plus plan below its limits (`included`), makes a $20 call. Root 504, a
    // Codex session with no billing evidence (`unknown`), makes a $30 call.
    let (root, child, plan, unknown) = (id(501), id(502), id(503), id(504));
    let bedrock = format!("us.anthropic.{m}");
    for insert in [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, end_time, stream, \
             session_id, requested_model, served_model, cache_write_5m, output) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:00', '2026-11-01 10:00:00', '2026-11-01 10:00:10', 'claude-code.transcript', {root}, '{bedrock}', '{m}', 0, 100000), \
             ('{tenant}', {}, '2026-11-01 10:40:00', '2026-11-01 10:40:00', '2026-11-01 10:40:10', 'claude-code.transcript', {root}, '{bedrock}', '{m}', 200000, 0), \
             ('{tenant}', {}, '2026-11-01 10:05:00', '2026-11-01 10:05:00', '2026-11-01 10:05:10', 'claude-code.transcript', {child}, '{bedrock}', '{m}', 0, 50000), \
             ('{tenant}', {}, '2026-11-01 10:10:00', '2026-11-01 10:10:00', '2026-11-01 10:10:10', 'codex.rollout', {plan}, NULL, '{m}', 0, 1000000), \
             ('{tenant}', {}, '2026-11-01 10:15:00', '2026-11-01 10:15:00', '2026-11-01 10:15:10', 'codex.rollout', {unknown}, NULL, '{m}', 0, 1500000)",
            id(511),
            id(512),
            id(513),
            id(514),
            id(516)
        ),
        format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, used_basis_points, fetched_at, source, codex_plan_type) VALUES \
             ('{tenant}', {}, '2026-11-01 09:00:00', 'codex.rollout', 'codex', {plan}, NULL, \
              'five_hour', 2000, '2026-11-01 09:00:00', 'rollout', 'plus')",
            id(515)
        ),
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             compaction_count, context_peak_tokens, context_window_tokens) VALUES \
             ('{tenant}', {root}, {root}, 'claude-code', '2026-11-01 10:00:00', 1, 300, 1000), \
             ('{tenant}', {child}, {root}, 'claude-code', '2026-11-01 10:05:00', 4, 900, 1000)"
        ),
    ] {
        ch.run(&insert, &[]);
    }
    metric_defs::store_checked(&ch, tenant);
    let range = TimeRange::new(at("2026-11-01T10:00:00Z"), at("2026-11-01T11:00:00Z"))
        .expect("a valid range");
    let ranked = |basis| {
        ch.reading(tenant)
            .fetch(&scry_feature_usage_cost::costliest_trees(range, 8, basis))
    };
    // Each row as the costliest trees' first test lists its columns: the tree's four costs, the
    // root's own four, then the four kinds' rebuild costs.
    let metered_tree = format!(
        "{}\tclaude-code\t\\N\t\\N\t{m}\t0\t3\t350000\t350000\t0\t0\t4000000000\t0\t0\t\
         0\t0\t3000000000\t0\t1\t1\t300\t1000\t0\t0\t1000000000\t0",
        session(501)
    );
    let included_tree = format!(
        "{}\tcodex\t\\N\t\\N\t{m}\t0\t1\t1000000\t1000000\t20000000000\t0\t0\t0\t0\t\
         20000000000\t0\t0\t0\t0\t0\t\\N\t\\N\t0\t0\t0\t0",
        session(503)
    );
    let unknown_tree = format!(
        "{}\tcodex\t\\N\t\\N\t{m}\t0\t1\t1500000\t1500000\t0\t0\t0\t30000000000\t0\t\
         0\t0\t0\t30000000000\t0\t0\t\\N\t\\N\t0\t0\t0\t0",
        session(504)
    );
    assert_eq!(
        ranked(SpendBasis::Total),
        [
            unknown_tree.clone(),
            included_tree.clone(),
            metered_tree.clone()
        ]
    );
    assert_eq!(
        ranked(SpendBasis::Spent),
        [
            metered_tree.clone(),
            included_tree.clone(),
            unknown_tree.clone()
        ]
    );
    assert_eq!(
        ranked(SpendBasis::PlanValue),
        [included_tree, metered_tree, unknown_tree]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_facet_counted_as_a_call_starts_at_its_own_time() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let (codex, side) = (model("m-idle-codex"), model("m-idle-side"));
    // Session 204, a Codex session with no rollout, and session 205's Claude Code side
    // requests, which no transcript call keys: each has two facet calls 30 minutes apart.
    let (s1, s2) = (id(204), id(205));
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             requested_model) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:00', 'codex.otel', {s1}, '{codex}'), \
             ('{tenant}', {}, '2026-11-01 10:30:00', 'codex.otel', {s1}, '{codex}'), \
             ('{tenant}', {}, '2026-11-01 10:00:00', 'claude-code.otel', {s2}, '{side}'), \
             ('{tenant}', {}, '2026-11-01 10:30:00', 'claude-code.otel', {s2}, '{side}')",
            id(41),
            id(42),
            id(43),
            id(44)
        ),
        &[],
    );
    let start = "2026-11-01 10:00:00.000000000";
    assert_eq!(
        metric(
            &ch,
            tenant,
            "usage.cache_misses_after_idle",
            ("2026-11-01T10:00:00Z", "2026-11-01T11:00:00Z"),
            None
        ),
        [
            format!("{start}\t{codex}\tcodex\t1"),
            format!("{start}\t{side}\tclaude-code\t1"),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn a_facet_counted_as_a_call_keeps_its_account_its_person_and_its_sessions_billing() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let cleo = add_person(
        tenant,
        "Cleo",
        &[Identity::Account("acct-counted".to_owned())],
    );
    // Session 206, a Codex session with no rollout, whose one facet is its own call, and the
    // session's sign-in through Azure, which bills it as metered.
    let session = id(206);
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, \
             requested_model, account) VALUES ('{tenant}', {}, '2026-11-01 10:00:00', \
             'codex.otel', {session}, '{}', 'acct-counted')",
            id(45),
            model("m-counted"),
        ),
        &[],
    );
    ch.run(
        &format!(
            "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream, provider, auth_mode) \
             VALUES ('{tenant}', {session}, '2026-11-01 00:00:00', 'codex.otel', 'Azure', NULL)"
        ),
        &[],
    );
    assert_eq!(
        lines(
            &ch,
            tenant,
            "account, person_id, billing_kind",
            "2026-11-01T00:00:00Z",
            "2026-11-02T00:00:00Z"
        ),
        [format!("acct-counted\t{cleo}\tmetered")]
    );
}

#[test]
#[ignore = "needs the services"]
fn the_context_metrics_read_each_calls_own_prompt_against_its_models_window() {
    let ch = connect();
    let (tenant, m, _, u) = metrics_fixture(&ch);
    // Dimensions: model, harness, session.
    assert_eq!(
        metric(&ch, tenant, "usage.context_growth", DAY, None),
        [
            format!("{TOTAL}\t{m}\tclaude-code\t{}\t400", session(101)),
            format!("{TOTAL}\t{m}\tclaude-code\t{}\t80", session(103)),
            format!("{TOTAL}\t{m}\tcodex\t{}\t1000", session(102)),
            format!("{TOTAL}\t{u}\tclaude-code\t{}\t10", session(101)),
        ]
    );
    assert_eq!(
        metric(&ch, tenant, "usage.context_window_share", DAY, None),
        [
            format!("{TOTAL}\t{m}\tclaude-code\t{}\t0.4", session(101)),
            format!("{TOTAL}\t{m}\tclaude-code\t{}\t0.08", session(103)),
            format!("{TOTAL}\t{m}\tcodex\t{}\t1", session(102)),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn every_read_of_the_cache_miss_records_keeps_to_its_tenant_and_the_previous_calls_to_its_sessions()
{
    let ch = connect();
    // ClickHouse plans a read of a table with no parts as `ReadNothing`, so every table the
    // plan must read needs rows of its own.
    let (tenant, ..) = metrics_fixture(&ch);
    let def = metric_def("usage.cache_misses_after_idle");
    let range = TimeRange::new(at(DAY.0), at(DAY.1)).expect("a valid range");
    let compiled = def
        .compile(&metric_query(range, None, &[]))
        .expect("compiles")
        .query;
    let plan = ch.reading(tenant).explain(&compiled);
    let reads = key_conditions(&plan);
    for (table, condition) in &reads {
        assert!(condition.contains("tenant_id in"), "{table}: {condition}");
    }
    assert_a_read_keeps_to(&plan, ".core_claude_code_llm_call_end", "session_id in");
    let calls: Vec<&str> = reads
        .iter()
        .filter(|(table, _)| table.ends_with(".core_llm_call"))
        .map(|&(_, condition)| condition)
        .collect();
    assert!(
        calls.iter().any(|condition| condition.contains("ts in [")),
        "the call read keeps to the range: {calls:?}"
    );
    assert!(
        calls
            .iter()
            .any(|condition| condition.contains("session_id in")),
        "the previous-call read keeps to the in-range sessions: {calls:?}"
    );
}

#[test]
#[ignore = "needs the services"]
fn cost_by_work_counts_each_call_once_under_its_roots_repository_branch_and_pull_request() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Root 601 works in `Org/Repo`: it started on T3 Code's placeholder branch, its thread now
    // names `feat/thread`, and it moved to `main` at 10:00, to `feat/a` at 10:20 and to a detached
    // `HEAD` at 10:50. Its subagent 602, started on `feat/sub`, calls at 10:30. Root 603 names no
    // remote. Output costs $20 a million tokens, so 100,000 tokens cost $2.
    let (root, child, loose) = (id(601), id(602), id(603));
    for insert in [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model, \
             output) VALUES \
             ('{tenant}', {}, '2026-11-01 09:30:00', 'claude-code.transcript', {root}, '{m}', 200000), \
             ('{tenant}', {}, '2026-11-01 10:10:00', 'claude-code.transcript', {root}, '{m}', 100000), \
             ('{tenant}', {}, '2026-11-01 10:22:00', 'claude-code.transcript', {root}, '{m}', 25000), \
             ('{tenant}', {}, '2026-11-01 10:30:00', 'claude-code.transcript', {child}, '{m}', 50000), \
             ('{tenant}', {}, '2026-11-01 10:55:00', 'claude-code.transcript', {root}, '{m}', 150000), \
             ('{tenant}', {}, '2026-11-01 10:00:00', 'codex.rollout', {loose}, '{m}', 250000)",
            id(611),
            id(612),
            id(613),
            id(614),
            id(615),
            id(616)
        ),
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             git_repository_url, git_branch, orchestrator_branch) VALUES \
             ('{tenant}', {root}, {root}, 'claude-code', '2026-11-01 09:00:00', \
              'git@github.com:Org/Repo.git', 't3/0a1b2c3d', 'feat/thread'), \
             ('{tenant}', {child}, {root}, 'claude-code', '2026-11-01 10:30:00', NULL, 'feat/sub', NULL), \
             ('{tenant}', {loose}, {loose}, 'codex', '2026-11-01 10:00:00', NULL, 'feat/x', NULL)"
        ),
        format!(
            "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, session_id, kind, title) \
             VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:00', 'claude-code.transcript', {root}, 'git_branch', 'main'), \
             ('{tenant}', {}, '2026-11-01 10:20:00', 'claude-code.transcript', {root}, 'git_branch', 'feat/a'), \
             ('{tenant}', {}, '2026-11-01 10:50:00', 'claude-code.transcript', {root}, 'git_branch', 'HEAD')",
            id(621),
            id(622),
            id(623)
        ),
        // On `feat/a`, the root links #9 at 10:25 and the subagent #7 at 10:40, each twice; on
        // `main` it links #8 of another repository, which names no branch of this one.
        format!(
            "INSERT INTO core_artifact (tenant_id, event_id, ts, stream, session_id, kind, url, \
             repository, number, title) VALUES \
             ('{tenant}', {}, '2026-11-01 10:25:00', 'claude-code.transcript', {root}, 'pull_request', \
              'https://github.com/Org/Repo/pull/9', 'Org/Repo', 9, 'Nine'), \
             ('{tenant}', {}, '2026-11-01 10:45:00', 'claude-code.transcript', {root}, 'pull_request', \
              'https://github.com/Org/Repo/pull/9', 'Org/Repo', 9, 'Nine'), \
             ('{tenant}', {}, '2026-11-01 10:40:00', 'claude-code.transcript', {child}, 'pull_request', \
              'https://github.com/Org/Repo/pull/7', 'Org/Repo', 7, 'Seven'), \
             ('{tenant}', {}, '2026-11-01 10:58:00', 'claude-code.transcript', {child}, 'pull_request', \
              'https://github.com/Org/Repo/pull/7', 'Org/Repo', 7, 'Seven'), \
             ('{tenant}', {}, '2026-11-01 10:15:00', 'claude-code.transcript', {root}, 'pull_request', \
              'https://github.com/other/elsewhere/pull/8', 'other/elsewhere', 8, 'Eight')",
            id(631),
            id(632),
            id(633),
            id(634),
            id(635)
        ),
    ] {
        ch.run(&insert, &[]);
    }
    // Another tenant's facts, branch move and links for the same sessions change nothing.
    write_another_tenants_work(&ch, &root);
    metric_defs::store_checked(&ch, tenant);
    let range = TimeRange::new(at("2026-11-01T09:00:00Z"), at("2026-11-01T11:00:00Z"))
        .expect("a valid range");
    let read = |grouping, repository| unknown_work_costs(&ch, tenant, range, grouping, repository);
    let repo = "github.com/org/repo";
    let pull = |n: u32, title: &str| format!("https://github.com/Org/Repo/pull/{n} {n} {title}");
    assert_eq!(
        read(WorkGrouping::Repository, None),
        [
            format!("{repo} \\N \\N \\N \\N 1 10500000000"),
            "\\N \\N \\N \\N \\N 1 5000000000".to_owned(),
        ]
    );
    // Before its first move the root is on its thread's branch, and a detached `HEAD` keeps
    // `feat/a`; the subagent's call counts on its root's branch.
    let branches = read(WorkGrouping::Branch, None);
    assert_eq!(
        branches,
        [
            "\\N feat/x \\N \\N \\N 1 5000000000".to_owned(),
            format!("{repo} feat/a \\N \\N \\N 1 4500000000"),
            format!("{repo} feat/thread \\N \\N \\N 1 4000000000"),
            format!("{repo} main \\N \\N \\N 1 2000000000"),
        ]
    );
    // A call counts toward the first pull request its branch led to at or after it, else the
    // branch's newest: 10:22 toward #9, 10:30 and 10:55 toward #7.
    assert_eq!(
        read(WorkGrouping::PullRequest, None),
        [
            "\\N \\N \\N \\N \\N 2 11000000000".to_owned(),
            format!("{repo} feat/a {} 1 4000000000", pull(7, "Seven")),
            format!("{repo} feat/a {} 1 500000000", pull(9, "Nine")),
        ]
    );
    // The repository filter matches its project identity in any case.
    for filter in [repo, "github.com/Org/Repo"] {
        assert_eq!(
            read(WorkGrouping::Branch, Some(filter)),
            branches[1..],
            "{filter}"
        );
    }
}

/// Writes a new tenant's facts, branch move and pull request links for `root`, which a read that
/// drops its tenant filter would count.
fn write_another_tenants_work(ch: &ClickHouse, root: &str) {
    let other = ch.new_tenant();
    for insert in [
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             git_repository_url, git_branch, orchestrator_branch) VALUES \
             ('{other}', {root}, {root}, 'claude-code', '2026-11-01 09:00:00', \
              'git@github.com:Org/Repo.git', 'other/start', 'other/thread')"
        ),
        format!(
            "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, session_id, kind, title) \
             VALUES ('{other}', {}, '2026-11-01 10:05:00', 'claude-code.transcript', {root}, \
              'git_branch', 'other/branch')",
            id(641)
        ),
        format!(
            "INSERT INTO core_artifact (tenant_id, event_id, ts, stream, session_id, kind, url, \
             repository, number, title) VALUES \
             ('{other}', {}, '2026-11-01 10:23:00', 'claude-code.transcript', {root}, 'pull_request', \
              'https://github.com/Org/Repo/pull/5', 'Org/Repo', 5, 'Five'), \
             ('{other}', {}, '2026-11-01 10:59:00', 'claude-code.transcript', {root}, 'pull_request', \
              'https://github.com/Org/Repo/pull/9', 'Org/Repo', 9, 'Other nine')",
            id(642),
            id(643)
        ),
    ] {
        ch.run(&insert, &[]);
    }
}

/// `tenant`'s ten costliest groups of work over `range` by money spent, each row's repository,
/// branch, pull request URL, number and title, sessions and unknown cost, joined by spaces.
///
/// # Panics
///
/// When a row has an included, overflow or metered cost: no call of these fixtures has an account.
fn unknown_work_costs(
    ch: &ClickHouse,
    tenant: TenantId,
    range: TimeRange,
    grouping: WorkGrouping,
    repository: Option<&str>,
) -> Vec<String> {
    ch.reading(tenant)
        .fetch(&scry_feature_usage_cost::work_costs(
            range,
            grouping,
            repository,
            SpendBasis::Spent,
            10,
        ))
        .iter()
        .map(|row| {
            let columns: Vec<&str> = row.split('\t').collect();
            assert_eq!(&columns[6..9], ["0", "0", "0"], "{row}");
            [&columns[..6], &columns[9..10]].concat().join(" ")
        })
        .collect()
}

/// Writes `tenant`'s Claude Code calls of `model` on 2026-11-01, each `(session, time, output
/// tokens)`, and its pull request links, each `(session, time, URL, title)`, whose repository and
/// number the URL names, then stores the call lines.
fn write_calls_and_links(
    ch: &ClickHouse,
    tenant: TenantId,
    model: &str,
    calls: &[(&str, &str, u32)],
    links: &[(&str, &str, &str, Option<&str>)],
) {
    let calls: Vec<String> = (1000..)
        .zip(calls)
        .map(|(n, (session, time, output))| {
            format!(
                "('{tenant}', {}, '2026-11-01 {time}:00', 'claude-code.transcript', {session}, \
                 '{model}', {output})",
                id(n)
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, served_model, \
             output) VALUES {}",
            calls.join(", ")
        ),
        &[],
    );
    let links: Vec<String> = (2000..)
        .zip(links)
        .map(|(n, (session, time, url, title))| {
            let (repository, number) = url
                .trim_start_matches("https://github.com/")
                .rsplit_once("/pull/")
                .expect("a GitHub pull request's URL");
            let title = title.map_or_else(|| "NULL".to_owned(), |title| format!("'{title}'"));
            format!(
                "('{tenant}', {}, '2026-11-01 {time}:00', 'claude-code.transcript', {session}, \
                 'pull_request', '{url}', '{repository}', {number}, {title})",
                id(n)
            )
        })
        .collect();
    if !links.is_empty() {
        ch.run(
            &format!(
                "INSERT INTO core_artifact (tenant_id, event_id, ts, stream, session_id, kind, \
                 url, repository, number, title) VALUES {}",
                links.join(", ")
            ),
            &[],
        );
    }
    metric_defs::store_checked(ch, tenant);
}

#[test]
#[ignore = "needs the services"]
fn cost_by_pull_request_counts_a_pull_request_once_whatever_the_case_of_its_url() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Root 701 stays on `main` of `Acme/Widgets`. Claude Code links #7 at 11:00 as the transcript
    // spells it, and T3 Code at 12:00 from the lowercase repository it was given.
    let root = id(701);
    ch.run(
        &format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             git_repository_url, git_branch) VALUES ('{tenant}', {root}, {root}, 'claude-code', \
             '2026-11-01 09:00:00', 'git@github.com:Acme/Widgets.git', 'main')"
        ),
        &[],
    );
    write_calls_and_links(
        &ch,
        tenant,
        &m,
        &[(&root, "10:30", 50_000), (&root, "11:30", 100_000)],
        &[
            (
                &root,
                "11:00",
                "https://github.com/Acme/Widgets/pull/7",
                None,
            ),
            (
                &root,
                "12:00",
                "https://github.com/acme/widgets/pull/7",
                Some("Seven"),
            ),
        ],
    );
    let range = TimeRange::new(at("2026-11-01T09:00:00Z"), at("2026-11-01T13:00:00Z"))
        .expect("a valid range");
    // One row, spelled as its first link spelled it.
    assert_eq!(
        unknown_work_costs(&ch, tenant, range, WorkGrouping::PullRequest, None),
        [
            "github.com/acme/widgets main https://github.com/Acme/Widgets/pull/7 7 Seven 1 \
             3000000000"
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn cost_by_pull_request_names_each_pull_request_by_its_own_newest_title() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Roots of `Org/Titles`, each on the branch it started on: 711 on `feat/a`, 712 on `feat/b`,
    // 713 and 714 on `feat/c`, 715 and 716 on `feat/d`.
    let ids = [711, 712, 713, 714, 715, 716].map(id);
    let [on_a, on_b, on_c, also_on_c, on_d, also_on_d] = ids.each_ref().map(String::as_str);
    let facts: Vec<String> = [(on_a, "feat/a"), (on_b, "feat/b"), (on_c, "feat/c")]
        .into_iter()
        .chain([
            (also_on_c, "feat/c"),
            (on_d, "feat/d"),
            (also_on_d, "feat/d"),
        ])
        .map(|(session, branch)| {
            format!(
                "('{tenant}', {session}, {session}, 'claude-code', '2026-11-01 09:00:00', \
                 'git@github.com:Org/Titles.git', '{branch}')"
            )
        })
        .collect();
    ch.run(
        &format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             git_repository_url, git_branch) VALUES {}",
            facts.join(", ")
        ),
        &[],
    );
    // On `feat/a` an untitled #9 then #7, and on `feat/b` #19 then an untitled #17. #5 and #6 were
    // retitled between their two roots' links, in mirrored order; the root that named #5's old
    // title links it again untitled, which keeps the other root's newer title, and the root that
    // named #6's newest title links it again untitled, which keeps that title.
    let pull = |n: u32| format!("https://github.com/Org/Titles/pull/{n}");
    let urls = [9, 7, 19, 17, 5, 6].map(pull);
    let [nine, seven, nineteen, seventeen, five, six] = urls.each_ref().map(String::as_str);
    write_calls_and_links(
        &ch,
        tenant,
        &m,
        &[
            (on_a, "10:22", 50_000),
            (on_a, "10:45", 100_000),
            (on_b, "10:30", 50_000),
            (on_b, "10:55", 100_000),
            (on_c, "10:30", 200_000),
            (on_d, "10:30", 250_000),
        ],
        &[
            (on_a, "10:25", nine, None),
            (on_a, "10:40", seven, Some("Seven")),
            (on_b, "10:25", nineteen, Some("Nineteen")),
            (on_b, "10:40", seventeen, None),
            (on_c, "10:10", five, Some("Old five")),
            (also_on_c, "10:20", five, Some("Five")),
            (on_c, "10:50", five, None),
            (also_on_d, "10:10", six, Some("Old six")),
            (on_d, "10:20", six, Some("Six")),
            (on_d, "10:50", six, None),
        ],
    );
    let range = TimeRange::new(at("2026-11-01T09:00:00Z"), at("2026-11-01T13:00:00Z"))
        .expect("a valid range");
    let repo = "github.com/org/titles";
    assert_eq!(
        unknown_work_costs(&ch, tenant, range, WorkGrouping::PullRequest, None),
        [
            format!("{repo} feat/d {six} 6 Six 1 5000000000"),
            format!("{repo} feat/c {five} 5 Five 1 4000000000"),
            format!("{repo} feat/b {seventeen} 17 \\N 1 3000000000"),
            format!("{repo} feat/a {seven} 7 Seven 1 2000000000"),
            format!("{repo} feat/a {nine} 9 \\N 1 1000000000"),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn cost_by_pull_request_takes_the_branch_of_its_first_link() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // In `Org/First`, root 721 starts on `main` and moves to `feat/a` at 10:20; it links #5 at
    // 10:05, and its subagent 722 links #5 again at 10:40. In `Org/Second`, root 723 is on no
    // branch (a detached start and an empty thread branch) when it links #6 first, at 10:00, and
    // root 724, on `main`, links #6 at 11:00.
    let ids = [721, 722, 723, 724].map(id);
    let [first, child, detached, second] = ids.each_ref().map(String::as_str);
    for insert in [
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             git_repository_url, git_branch, orchestrator_branch) VALUES \
             ('{tenant}', {first}, {first}, 'claude-code', '2026-11-01 09:00:00', \
              'git@github.com:Org/First.git', 'main', NULL), \
             ('{tenant}', {child}, {first}, 'claude-code', '2026-11-01 10:35:00', NULL, 'feat/a', NULL), \
             ('{tenant}', {detached}, {detached}, 'claude-code', '2026-11-01 09:00:00', \
              'git@github.com:Org/Second.git', 'HEAD', ''), \
             ('{tenant}', {second}, {second}, 'claude-code', '2026-11-01 09:00:00', \
              'git@github.com:Org/Second.git', 'main', NULL)"
        ),
        format!(
            "INSERT INTO core_session_event (tenant_id, event_id, ts, stream, session_id, kind, title) \
             VALUES ('{tenant}', {}, '2026-11-01 10:20:00', 'claude-code.transcript', {first}, \
              'git_branch', 'feat/a')",
            id(725)
        ),
    ] {
        ch.run(&insert, &[]);
    }
    let pr_5 = "https://github.com/Org/First/pull/5";
    let pr_6 = "https://github.com/Org/Second/pull/6";
    write_calls_and_links(
        &ch,
        tenant,
        &m,
        &[
            (first, "10:10", 50_000),
            (first, "10:30", 100_000),
            (detached, "10:05", 200_000),
            (second, "10:30", 400_000),
        ],
        &[
            (first, "10:05", pr_5, Some("Five")),
            (child, "10:40", pr_5, Some("Five")),
            (detached, "10:00", pr_6, Some("Six")),
            (second, "11:00", pr_6, Some("Six")),
        ],
    );
    let range = TimeRange::new(at("2026-11-01T09:00:00Z"), at("2026-11-01T13:00:00Z"))
        .expect("a valid range");
    // #5 belongs to `main`, so `feat/a`'s call has no pull request; #6 belongs to no branch, so
    // 724's call on `main` has none either.
    assert_eq!(
        unknown_work_costs(&ch, tenant, range, WorkGrouping::PullRequest, None),
        [
            "\\N \\N \\N \\N \\N 3 14000000000".to_owned(),
            format!("github.com/org/first main {pr_5} 5 Five 1 1000000000"),
        ]
    );
    let repo = "github.com/org/second";
    assert_eq!(
        unknown_work_costs(&ch, tenant, range, WorkGrouping::Branch, Some(repo)),
        [
            format!("{repo} main \\N \\N \\N 1 8000000000"),
            format!("{repo} \\N \\N \\N \\N 1 4000000000"),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn cost_by_pull_request_starts_a_pull_request_at_its_first_link() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Root 741 stays on `main` of `Org/Relinked`: it links #5 at 10:00 and #6 at 10:20, and its
    // subagent 742 links #5 again at 10:40.
    let (root, child) = (id(741), id(742));
    ch.run(
        &format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             git_repository_url, git_branch) VALUES \
             ('{tenant}', {root}, {root}, 'claude-code', '2026-11-01 09:00:00', \
              'git@github.com:Org/Relinked.git', 'main'), \
             ('{tenant}', {child}, {root}, 'claude-code', '2026-11-01 10:35:00', NULL, 'main')"
        ),
        &[],
    );
    let pr_5 = "https://github.com/Org/Relinked/pull/5";
    let pr_6 = "https://github.com/Org/Relinked/pull/6";
    write_calls_and_links(
        &ch,
        tenant,
        &m,
        &[(&root, "09:50", 50_000), (&root, "10:30", 100_000)],
        &[
            (&root, "10:00", pr_5, Some("Five")),
            (&root, "10:20", pr_6, Some("Six")),
            (&child, "10:40", pr_5, Some("Five")),
        ],
    );
    let range = TimeRange::new(at("2026-11-01T09:00:00Z"), at("2026-11-01T13:00:00Z"))
        .expect("a valid range");
    // #5 dates from its first link, at 10:00, so no pull request follows the 10:30 call, which
    // counts toward the branch's newest, #6.
    let repo = "github.com/org/relinked";
    assert_eq!(
        unknown_work_costs(&ch, tenant, range, WorkGrouping::PullRequest, None),
        [
            format!("{repo} main {pr_6} 6 Six 1 2000000000"),
            format!("{repo} main {pr_5} 5 Five 1 1000000000"),
        ]
    );
}

#[test]
#[ignore = "needs the services"]
fn cost_by_pull_request_breaks_a_tie_of_link_times_by_url() {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Root 751 stays on `main` of `Org/Tied` and links #3, #5, #7 and #9 at the same instant, as
    // T3 Code writes a thread's links; it calls before and after them.
    let root = id(751);
    ch.run(
        &format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             git_repository_url, git_branch) VALUES ('{tenant}', {root}, {root}, 'claude-code', \
             '2026-11-01 09:00:00', 'git@github.com:Org/Tied.git', 'main')"
        ),
        &[],
    );
    let pull = |n: u32| format!("https://github.com/Org/Tied/pull/{n}");
    let urls = [3, 5, 7, 9].map(pull);
    let links: Vec<_> = urls
        .iter()
        .map(|url| (root.as_str(), "10:00", url.as_str(), None))
        .collect();
    write_calls_and_links(
        &ch,
        tenant,
        &m,
        &[(&root, "09:50", 50_000), (&root, "10:10", 100_000)],
        &links,
    );
    let range = TimeRange::new(at("2026-11-01T09:00:00Z"), at("2026-11-01T13:00:00Z"))
        .expect("a valid range");
    // The greatest URL wins the tie, whether a call came before the links or after them.
    assert_eq!(
        unknown_work_costs(&ch, tenant, range, WorkGrouping::PullRequest, None),
        [format!(
            "github.com/org/tied main {} 9 \\N 1 3000000000",
            pull(9)
        )]
    );
}

#[test]
#[ignore = "needs the services"]
fn cost_by_work_keeps_each_billing_kind_apart_and_ranks_by_its_total_by_money_spent_or_by_plan_value()
 {
    let ch = connect();
    let tenant = ch.new_tenant();
    let m = cache_priced_model(&ch);
    // Root 731 runs Claude Code through Bedrock (`metered`) in `Org/Metered`, a $2 call. Root 732,
    // a Codex session on a Plus plan below its limits (`included`), makes a $20 call in
    // `Org/Included`. Root 736, a Codex session with no billing evidence (`unknown`), makes a $30
    // call in `Org/Unknown`.
    let (metered, included, unknown) = (id(731), id(732), id(736));
    let bedrock = format!("us.anthropic.{m}");
    for insert in [
        format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, stream, session_id, \
             requested_model, served_model, output) VALUES \
             ('{tenant}', {}, '2026-11-01 10:00:00', 'claude-code.transcript', {metered}, '{bedrock}', '{m}', 100000), \
             ('{tenant}', {}, '2026-11-01 10:10:00', 'codex.rollout', {included}, NULL, '{m}', 1000000), \
             ('{tenant}', {}, '2026-11-01 10:20:00', 'codex.rollout', {unknown}, NULL, '{m}', 1500000)",
            id(733),
            id(734),
            id(737)
        ),
        format!(
            "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, session_id, \
             account, window, used_basis_points, fetched_at, source, codex_plan_type) VALUES \
             ('{tenant}', {}, '2026-11-01 09:00:00', 'codex.rollout', 'codex', {included}, NULL, \
              'five_hour', 2000, '2026-11-01 09:00:00', 'rollout', 'plus')",
            id(735)
        ),
        format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id, harness, start, \
             git_repository_url, git_branch) VALUES \
             ('{tenant}', {metered}, {metered}, 'claude-code', '2026-11-01 10:00:00', \
              'git@github.com:Org/Metered.git', 'main'), \
             ('{tenant}', {included}, {included}, 'codex', '2026-11-01 10:10:00', \
              'git@github.com:Org/Included.git', 'main'), \
             ('{tenant}', {unknown}, {unknown}, 'codex', '2026-11-01 10:20:00', \
              'git@github.com:Org/Unknown.git', 'main')"
        ),
    ] {
        ch.run(&insert, &[]);
    }
    metric_defs::store_checked(&ch, tenant);
    let range = TimeRange::new(at("2026-11-01T10:00:00Z"), at("2026-11-01T11:00:00Z"))
        .expect("a valid range");
    let ranked = |basis| {
        ch.reading(tenant)
            .fetch(&scry_feature_usage_cost::work_costs(
                range,
                WorkGrouping::Repository,
                None,
                basis,
                10,
            ))
    };
    // Each row: repository, branch, pull request URL, number and title, sessions, the included,
    // overflow, metered and unknown costs, and unpriced lines.
    let metered_row = "github.com/org/metered\t\\N\t\\N\t\\N\t\\N\t1\t0\t0\t2000000000\t0\t0";
    let included_row = "github.com/org/included\t\\N\t\\N\t\\N\t\\N\t1\t20000000000\t0\t0\t0\t0";
    let unknown_row = "github.com/org/unknown\t\\N\t\\N\t\\N\t\\N\t1\t0\t0\t0\t30000000000\t0";
    // Each basis gives its own order: groups equal in it rank by money spent, then plan value.
    assert_eq!(
        ranked(SpendBasis::Total),
        [unknown_row, included_row, metered_row]
    );
    assert_eq!(
        ranked(SpendBasis::Spent),
        [metered_row, included_row, unknown_row]
    );
    assert_eq!(
        ranked(SpendBasis::PlanValue),
        [included_row, metered_row, unknown_row]
    );
}
