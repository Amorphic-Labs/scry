//! The helpers both integration test files read metrics and priced lines and seed prices with;
//! each includes this file with `#[path]`.

use chrono::{DateTime, Utc};
use scry_count::{PriceCatalog, price_catalog};
use scry_feature_usage_cost::{model_rule_statement, seed_statements};
use scry_query::{
    CompiledQuery, MetricDef, TenantCondition, TimeRange, priced_call_lines_sql,
    sessions_in_range_sql, ts_in_range_sql,
};
use scry_schema::{MigrationSet, TenantId};
use scry_store::test_util::{HttpClickHouse, postgres_config, site_tenant};
use scry_store::{Postgres, core_migrations};

/// The ClickHouse migration sets the feature's tests apply: core's, then the feature's.
pub(crate) fn sets() -> [MigrationSet; 2] {
    [core_migrations(), scry_feature_usage_cost::migrations()]
}

/// This worktree's test database of [`sets`], as the test user.
pub(crate) fn connect() -> HttpClickHouse {
    HttpClickHouse::migrated_for(&sets())
}

/// `text`, an RFC 3339 time.
pub(crate) fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("an RFC 3339 time")
}

/// Every column `llm_usage_lines` shares with scry-query's priced lines: all of the view's but
/// its iteration and its turn's start, which the shared lines don't carry.
const SHARED_COLUMNS: &str = "tenant_id, llm_call_id, ts, session_id, turn_id, host, harness, \
    model, requested_model, speed, service_tier, region, account, account_kind, started_by, \
    person_id, billing_kind, source, line_count, call_prompt_tokens, line_model, priced_model, \
    is_aliased, input_uncached, cache_read, cache_write_5m, cache_write_1h, cache_write_unspecified, output, \
    prompt_tokens, prompt_tier, context_window_tokens, cost_estimated_nano_usd, \
    price_input_uncached_nano_usd_per_mtok, price_cache_read_nano_usd_per_mtok, \
    price_cache_write_5m_nano_usd_per_mtok, price_cache_write_1h_nano_usd_per_mtok, \
    price_output_nano_usd_per_mtok";

/// `columns` of `tenant`'s `llm_usage_lines` over `start`..`end`, ordered by them, once the
/// tenant's call lines are stored as the link loop stores them.
///
/// The view copies scry-query's priced lines, which the sessions feature reads over a session's
/// whole life, so every case is also a drift check: the shared lines of the range's sessions,
/// kept to the range's calls, must answer the same in every column both carry.
pub(crate) fn lines(
    ch: &HttpClickHouse,
    tenant: TenantId,
    columns: &str,
    start: &str,
    end: &str,
) -> Vec<String> {
    store_checked(ch, tenant);
    let reader = ch.reading(tenant);
    // The shared lines name the line's model `model` and the call's `call_model`, which the view
    // names `line_model` and `model`.
    let session_lines = format!(
        "(SELECT * EXCEPT (model, call_model), call_model AS model \
          FROM (SELECT *, model AS line_model FROM {} WHERE {}))",
        priced_call_lines_sql(
            TenantCondition::Setting,
            &format!("session_id IN {}", sessions_in_range_sql())
        ),
        ts_in_range_sql()
    );
    assert_eq!(
        reader.fetch(&lines_query(SHARED_COLUMNS, start, end)),
        reader.fetch(&lines_query_from(
            &session_lines,
            SHARED_COLUMNS,
            start,
            end
        )),
        "llm_usage_lines and the shared priced lines differ"
    );
    reader.fetch(&lines_query(columns, start, end))
}

/// The query [`lines`] runs on the view.
pub(crate) fn lines_query(columns: &str, start: &str, end: &str) -> CompiledQuery<()> {
    lines_query_from("llm_usage_lines", columns, start, end)
}

/// `columns` of `source`'s lines over `start`..`end`, ordered by them.
fn lines_query_from(source: &str, columns: &str, start: &str, end: &str) -> CompiledQuery<()> {
    let range = TimeRange::new(at(start), at(end)).expect("a valid range");
    CompiledQuery::over(
        range,
        format!("SELECT {columns} FROM {source} ORDER BY {columns}"),
        Vec::new(),
    )
}

/// The usage-cost metric `id`, as the registry holds it.
pub(crate) fn metric_def(id: &str) -> MetricDef {
    let id = id.parse().expect("a valid metric id");
    scry_feature_usage_cost::metrics()
        .find(|def| def.id == id)
        .expect("usage-cost defines it")
}

/// Seeds `catalog`'s prices and models, and the model rules of the catalog built into the
/// binary, as the server seeds them, into the Postgres of `ch`'s database, then reloads the price
/// dictionaries, so a query sees them at once; seeding it again adds no row.
///
/// The rules are never `catalog`'s own: they are install-wide, one set for every test sharing the
/// database, so a test's smaller catalog would drop the rules a concurrent test prices by.
pub(crate) fn seed_prices(ch: &HttpClickHouse, catalog: &PriceCatalog) {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(async {
            // A plain connection: migrating again would reset the readers' tenant.
            let postgres = Postgres::connect(&postgres_config(), ch.database().clone())
                .await
                .expect("connects");
            let rules = model_rule_statement(price_catalog());
            for statement in seed_statements(catalog).iter().chain([&rules]) {
                postgres
                    .execute(site_tenant(), statement)
                    .await
                    .expect("seeds");
            }
        });
    reload_prices(ch);
}

/// Reloads every price dictionary of `ch`'s database, so a query sees the prices, models,
/// aliases and model rules Postgres holds now.
pub(crate) fn reload_prices(ch: &HttpClickHouse) {
    for dictionary in [
        "dict_prices",
        "dict_models",
        "dict_model_aliases",
        "dict_model_rules",
    ] {
        ch.run(&format!("SYSTEM RELOAD DICTIONARY {dictionary}"), &[]);
    }
}

#[derive(serde::Deserialize)]
struct Usage {
    day: chrono::NaiveDate,
    line_model: String,
    #[serde(rename = "speed_read")]
    speed: Option<scry_schema::Speed>,
    service_tier: String,
    region: String,
    source: scry_schema::UsageSource,
    counts: [Option<u32>; 6],
    priced_model: String,
    prompt_tier: scry_count::PromptTier,
    context_window_tokens: Option<u64>,
    prices: [Option<u64>; 5],
    cost_estimated_nano_usd: Option<u64>,
}

/// Compare each line before a metric groups it, including calls outside the requested range.
pub(crate) fn store_checked(ch: &HttpClickHouse, tenant: TenantId) {
    use scry_count::{Cost, PricedCallKey, PromptTier, Rates, Tokens};

    ch.store_call_lines(tenant);
    let query = CompiledQuery::<Usage>::over(
        TimeRange::new(at("1970-01-01T00:00:00Z"), at("2100-01-01T00:00:00Z"))
            .expect("valid range"),
        "SELECT toDate(ts) AS day, line_model, nullIf(speed, '') AS speed_read, service_tier, region, source, \
            [input_uncached, cache_read, cache_write_5m, cache_write_1h, output, cache_write_unspecified] AS counts, \
            priced_model, prompt_tier, context_window_tokens, cost_estimated_nano_usd, \
            [price_input_uncached_nano_usd_per_mtok, price_cache_read_nano_usd_per_mtok, \
             price_cache_write_5m_nano_usd_per_mtok, price_cache_write_1h_nano_usd_per_mtok, \
             price_output_nano_usd_per_mtok] AS prices FROM llm_usage_lines",
        Vec::new(),
    );
    let book = stored_prices(ch);
    for line in ch.reading(tenant).fetch_rows(&query) {
        let tokens = Tokens(line.counts.map(Option::unwrap_or_default));
        let key = PricedCallKey {
            model: &line.line_model,
            speed: line.speed,
            service_tier: &line.service_tier,
            region: &line.region,
            source: line.source,
            prompt_tokens: tokens.prompt(),
        };
        let rates = book.rates(key, line.day).unwrap_or(Rates {
            model: &line.line_model,
            tier: PromptTier::Base,
            window: None,
            prices: [None; 5],
        });
        assert_eq!(
            rates,
            Rates {
                model: &line.priced_model,
                tier: line.prompt_tier,
                window: line.context_window_tokens,
                prices: line.prices,
            },
            "{key:?} on {}",
            line.day
        );
        let cost = line.counts[..5]
            .iter()
            .any(Option::is_some)
            .then(|| rates.cost(tokens))
            .flatten();
        assert_eq!(
            cost.map(Cost::nano_usd),
            line.cost_estimated_nano_usd.map(u128::from),
            "{key:?} on {}",
            line.day
        );
    }
}

/// Read the rows of this database, never SQL's choice of a rate for a call.
/// A test can seed only a few models, or no prices at all.
fn stored_prices(ch: &HttpClickHouse) -> scry_count::PriceBook {
    use scry_count::{CatalogPrice, PriceBook, PriceEntry, PriceKind, PriceRow};

    #[derive(serde::Deserialize)]
    struct Rate {
        model: Box<str>,
        #[serde(flatten)]
        price: CatalogPrice,
    }

    #[derive(serde::Deserialize)]
    struct Size {
        model: Box<str>,
        range_start: chrono::NaiveDate,
        context_window_tokens: Option<u64>,
        long_prompt_above_tokens: Option<u64>,
    }

    #[derive(serde::Deserialize)]
    struct Mapping {
        alias: Box<str>,
        range_start: chrono::NaiveDate,
        model: Box<str>,
    }

    #[derive(serde::Deserialize)]
    struct Rule {
        pattern: String,
        model: String,
    }
    let rules = ch.fetch_rows(&CompiledQuery::<Rule>::new(
        "SELECT pattern, model FROM dict_model_rules ORDER BY position",
        Vec::new(),
    ));
    let rates = ch.fetch_rows(&CompiledQuery::<Rate>::new(
        "SELECT model, bucket, speed, service_tier, region, prompt_tier, range_start AS effective_from, \
         nano_usd_per_mtok FROM dict_prices", Vec::new()));
    let sizes = ch.fetch_rows(&CompiledQuery::<Size>::new(
        "SELECT * FROM dict_models",
        Vec::new(),
    ));
    let aliases = ch.fetch_rows(&CompiledQuery::<Mapping>::new(
        "SELECT * FROM dict_model_aliases",
        Vec::new(),
    ));
    let mut entries = Vec::new();
    for rate in rates {
        entries.push(PriceEntry {
            kind: PriceKind::Change,
            model: rate.model,
            row: PriceRow::Rate(rate.price),
        });
    }
    for size in sizes {
        entries.push(PriceEntry {
            kind: PriceKind::Change,
            model: size.model,
            row: PriceRow::Size {
                from: size.range_start,
                window: size.context_window_tokens,
                long_above: size.long_prompt_above_tokens,
            },
        });
    }
    for alias in aliases {
        entries.push(PriceEntry {
            kind: PriceKind::Change,
            model: alias.alias,
            row: PriceRow::Alias {
                from: alias.range_start,
                target: alias.model,
            },
        });
    }
    PriceBook::from_rules(rules.iter().map(|r| (r.pattern.as_str(), r.model.as_str())))
        .with(entries)
}
