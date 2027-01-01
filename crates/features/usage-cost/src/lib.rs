//! The usage-cost feature: tokens, estimated and reported cost, coverage, cache economics and
//! context window use. Its metric definitions, logic and SQL live here; the server's `features.rs`
//! collects them and serves its endpoints.
//!
//! Every metric reads a records view: core's `llm_usage_lines`, which every metric over priced
//! lines reads, so a call's attribution, billing kind and estimated cost are computed in one place,
//! or one of the feature's own (`migrations/20261228105811_records_views.sql`). No metric sums
//! money across billing kinds: each one that carries money has `billing_kind` as a dimension.

use scry_query::{
    Dimension, EmptyBucket, MetricDef, MetricUnit, MetricValue, Records, TokenBucket, is_call_sql,
};
use scry_schema::{DataClass, Migration, MigrationSet};

mod costliest_sessions;
mod figures;
mod people;
mod prices;
mod seed;
mod work_costs;

pub use costliest_sessions::{SessionCostRow, TreeCostRow, costliest_sessions, costliest_trees};
pub use figures::{
    CallSpanRow, CompileFiguresError, CompiledFigures, Figure, FigureAnswer, FigureRow,
    FiguresAnswer, FiguresQuery, GroupedAnswer, Groupings, Period, PeriodAnswer, QueryAnswer,
    call_span,
};
pub use people::{
    HostMapping, Identity, PersonRow, SharedAccountRow, add_person, delete_person, get_person,
    list_people, list_shared_accounts, map_host, put_person, put_shared_accounts,
};
pub use prices::{
    ModelAliasId, ModelAliasRow, NewPrice, Origin, PriceId, PriceRow, add_model_alias, add_price,
    list_model_aliases, list_prices,
};
pub use seed::{model_rule_statement, seed_statements};
pub use work_costs::{WorkCostRow, WorkGrouping, work_costs};

/// The feature's ClickHouse migrations: its records views, which read core's tables, so the set
/// applies after core's.
pub fn migrations() -> MigrationSet {
    const MIGRATIONS: &[Migration] = include!(concat!(env!("OUT_DIR"), "/migrations.rs"));
    MigrationSet::new("usage-cost".parse().expect("a valid id"), MIGRATIONS)
}

/// The feature's metric definitions.
pub fn metrics() -> impl Iterator<Item = MetricDef> {
    [
        tokens(),
        calls(),
        sessions(),
        cost_estimated(),
        session_cost_estimated(),
        cost_reported(),
        coverage(),
        unpriced_tokens(),
        cache_read_share(),
        cache_misses_after_idle(),
        cache_rebuild_cost(),
        context_growth(),
        context_window_share(),
    ]
    .into_iter()
}

/// Each dimension a usage-cost metric can carry, by the column a priced line or a template
/// outputs; [`Self::dimension`] is its registry entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UsageDimension {
    Model,
    CallModel,
    CoverageModel,
    Kind,
    Harness,
    Speed,
    BillingKind,
    Account,
    AccountKind,
    StartedBy,
    PersonId,
    SessionId,
    Source,
    Status,
}

impl UsageDimension {
    fn name(self) -> &'static str {
        match self {
            Self::Model | Self::CallModel | Self::CoverageModel => "model",
            Self::Kind => "kind",
            Self::Harness => "harness",
            Self::Speed => "speed",
            Self::BillingKind => "billing_kind",
            Self::Account => "account",
            Self::AccountKind => "account_kind",
            Self::StartedBy => "started_by",
            Self::PersonId => "person_id",
            Self::SessionId => "session_id",
            Self::Source => "source",
            Self::Status => "status",
        }
    }

    fn dimension(self, is_required: bool) -> Dimension {
        let (description, class) = match self {
            Self::Model => (
                "The model that served the tokens: a Claude Code iteration's, else the served, \
                 else the requested; null when none is known."
                    .to_owned(),
                DataClass::Meta,
            ),
            Self::CallModel => (
                "The call's served model, else its requested; null when none is known.".to_owned(),
                DataClass::Meta,
            ),
            Self::CoverageModel => (
                "For a `priced` call, the served model or, if unknown, the requested model. \
                 For an `unpriced` call, the models of the lines without an estimate, \
                 separated by commas. Null for an `aborted` request."
                    .to_owned(),
                DataClass::Meta,
            ),
            Self::Kind => (
                format!(
                    "The token bucket, one of {}.",
                    TokenBucket::usage_columns()
                        .map(|kind| format!("`{kind}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                DataClass::Meta,
            ),
            Self::Harness => (
                "The harness that wrote the call, from its stream's owner, such as `claude-code`."
                    .to_owned(),
                DataClass::Meta,
            ),
            Self::Speed => (
                "The call's speed, such as `fast`; null when unknown.".to_owned(),
                DataClass::Meta,
            ),
            Self::BillingKind => (
                "Whether the call cost money: `included` (plan usage, its cost an API-price \
                 estimate), `overflow` (past a plan's limit), `metered` (billed per token) or \
                 `unknown`. The answer keeps each kind's money apart; their sum is the total at \
                 API prices, not money spent."
                    .to_owned(),
                DataClass::Meta,
            ),
            Self::Account => (
                "The account the call ran on, from its OTel record; for a call on no login, its \
                 harness install's id; null when unknown."
                    .to_owned(),
                DataClass::Identity,
            ),
            Self::AccountKind => (
                scry_query::AccountKind::DIMENSION_DESCRIPTION.to_owned(),
                DataClass::Meta,
            ),
            Self::StartedBy => (
                "Who started the call's turn, `person` or `harness`; null when the harness \
                 doesn't record it."
                    .to_owned(),
                DataClass::Meta,
            ),
            Self::PersonId => (
                "Whose usage it is, as the person's id, which `GET /api/v0/people` names: the \
                 person of the `scry.person` the record's sender named, else, unless its account \
                 is shared, its account's person, else its email's, else its host's; null when \
                 no identity names one."
                    .to_owned(),
                DataClass::Meta,
            ),
            Self::SessionId => (
                "The session, as 32 lowercase hex digits.".to_owned(),
                DataClass::Meta,
            ),
            Self::Source => (
                "Where the tokens come from: `recorded`, a reply the harness wrote down with its \
                 usage; `worked_out`, the rise of a running total no written reply explains; \
                 `unexplained`, what such a total holds of no known model or day; or `unlisted`, \
                 what Claude Code's running total holds past the calls it lists, such as a \
                 compaction's. Only the first two count as calls."
                    .to_owned(),
                DataClass::Meta,
            ),
            Self::Status => (
                "A call is `unpriced` if any line lacks all token counts or a price for a \
                 bucket with tokens. Other calls are `priced`. An `aborted` request failed \
                 without a reported cost."
                    .to_owned(),
                DataClass::Meta,
            ),
        };
        Dimension {
            name: self.name().parse().expect("a plain identifier"),
            description: description.into(),
            class,
            is_required,
        }
    }
}

/// The column a dimension reads on a priced line. A dimension a records query computes itself
/// (`status`, coverage's `model`) is never read from a line.
fn line_column(dimension: UsageDimension) -> &'static str {
    match dimension {
        UsageDimension::SessionId => "lower(hex(session_id))",
        UsageDimension::Model => "line_model",
        UsageDimension::CallModel
        | UsageDimension::CoverageModel
        | UsageDimension::Kind
        | UsageDimension::Harness
        | UsageDimension::Speed
        | UsageDimension::BillingKind
        | UsageDimension::Account
        | UsageDimension::AccountKind
        | UsageDimension::StartedBy
        | UsageDimension::PersonId
        | UsageDimension::Source
        | UsageDimension::Status => dimension.name(),
    }
}

/// A metric as the records query it reads and the one value it takes over them: the records hold
/// one row per sample (`tenant_id`, `ts`, `sample`, one `Nullable(String)` column per dimension
/// with null for unknown, and the columns the value reads), selected from a records view.
struct UsageMetric {
    id: &'static str,
    description: &'static str,
    dimensions: &'static [UsageDimension],
    /// The dimensions every query must keep: spend never sums across billing kinds, nor reported
    /// cost across harnesses.
    required: &'static [UsageDimension],
    records: String,
    value: UsageValue,
}

/// A usage metric's one value.
struct UsageValue {
    name: &'static str,
    description: &'static str,
    unit: MetricUnit,
    /// The aggregate expression, returning `Float64` for [`EmptyBucket::Zero`] and
    /// `Nullable(Float64)` for [`EmptyBucket::Gap`].
    sql: String,
    /// Whether the value of two groups adds up to the value of their union (a sum or a count of
    /// records); a distinct count, a maximum or a ratio does not.
    is_additive: bool,
    empty_bucket: EmptyBucket,
}

impl UsageMetric {
    /// The registry's definition: a metadata-class metric, each dimension required when
    /// `required` names it, and its one value.
    fn into_def(self) -> MetricDef {
        let Self {
            id,
            description,
            dimensions,
            required,
            records,
            value,
        } = self;
        MetricDef {
            id: id.parse().expect("a valid metric id"),
            description: description.into(),
            class: DataClass::Meta,
            dimensions: dimensions
                .iter()
                .map(|&dimension| dimension.dimension(required.contains(&dimension)))
                .collect(),
            records: Records(records.into()),
            values: Box::new([MetricValue {
                name: value.name.parse().expect("a plain identifier"),
                description: value.description.into(),
                unit: value.unit,
                sql: value.sql.into_boxed_str(),
                is_additive: value.is_additive,
                empty_bucket: value.empty_bucket,
            }]),
        }
    }
}

/// Records of `llm_usage_lines`, one per line with its call as the sample: `dimensions` as
/// nullable text, then `measures` (columns over a line, each with its alias).
fn line_records(dimensions: &[UsageDimension], measures: &str) -> String {
    let columns = dimensions
        .iter()
        .map(|&dimension| {
            format!(
                "CAST(nullIf({}, '') AS Nullable(String)) AS {}, ",
                line_column(dimension),
                dimension.name()
            )
        })
        .collect::<Vec<_>>()
        .concat();
    format!("SELECT tenant_id, ts, llm_call_id AS sample, {columns}{measures} FROM llm_usage_lines")
}

/// Records of the lines that have an estimate. A model whose lines all lack counts or a
/// required rate has no cost samples. `usage.coverage` counts the gaps.
fn priced_line_records(dimensions: &[UsageDimension]) -> String {
    format!(
        "{} WHERE {IS_PRICED_SQL}",
        line_records(dimensions, "cost_estimated_nano_usd")
    )
}

/// Whether a priced line has an estimate.
const IS_PRICED_SQL: &str = "cost_estimated_nano_usd IS NOT NULL";

/// A line's estimated cost, or zero when the estimate is unavailable.
const COST_ESTIMATED_SQL: &str = "ifNull(cost_estimated_nano_usd, 0)";

/// Whether a line knows its tokens in the token bucket `column`.
fn has_tokens_sql(column: &str) -> String {
    format!("{column} IS NOT NULL")
}

/// A line's tokens in the token bucket `column`, 0 where the line doesn't know them.
fn bucket_tokens_sql(column: &str) -> String {
    format!("ifNull({column}, 0)")
}

/// The sum of `column` over a group's records, as a `Float64`.
fn sum_sql(column: &str) -> String {
    format!("toFloat64(sum({column}))")
}

/// The share of `prompt_tokens` read from cache, `cache_read`, summed over a group's records;
/// null where they hold no prompt tokens.
fn cache_read_share_sql(cache_read: &str, prompt_tokens: &str) -> String {
    format!("sum({cache_read}) / nullIf(toFloat64(sum({prompt_tokens})), 0)")
}

/// The dimensions every metric of money and tokens over calls carries.
const CALL_DIMENSIONS: [UsageDimension; 9] = [
    UsageDimension::Model,
    UsageDimension::Harness,
    UsageDimension::Speed,
    UsageDimension::BillingKind,
    UsageDimension::Account,
    UsageDimension::AccountKind,
    UsageDimension::StartedBy,
    UsageDimension::PersonId,
    UsageDimension::Source,
];

const TOKEN_DIMENSIONS: [UsageDimension; 10] = [
    UsageDimension::Model,
    UsageDimension::Kind,
    UsageDimension::Harness,
    UsageDimension::Speed,
    UsageDimension::BillingKind,
    UsageDimension::Account,
    UsageDimension::AccountKind,
    UsageDimension::StartedBy,
    UsageDimension::PersonId,
    UsageDimension::Source,
];

/// `scry.tokens`: the tokens of every call line, one record per known token bucket (`kind`). A
/// bucket that is null on a line is unknown and adds no record.
fn tokens() -> MetricDef {
    let counts = TokenBucket::usage_columns().collect::<Vec<_>>();
    let pairs = counts
        .iter()
        .map(|kind| format!("('{kind}', {kind})"))
        .collect::<Vec<_>>()
        .join(", ");
    // `kind` comes from the bucket each record unrolls; every other dimension is its line's.
    let columns = TOKEN_DIMENSIONS
        .map(|dimension| {
            if dimension == UsageDimension::Kind {
                "CAST(token_bucket.1 AS Nullable(String)) AS kind"
            } else {
                dimension.name()
            }
        })
        .join(", ");
    let records = format!(
        "SELECT tenant_id, ts, sample, {columns}, assumeNotNull(token_bucket.2) AS tokens \
         FROM ({lines}) ARRAY JOIN [{pairs}] AS token_bucket \
         WHERE {has_tokens}",
        has_tokens = has_tokens_sql("token_bucket.2"),
        lines = line_records(&CALL_DIMENSIONS, &counts.join(", ")),
    );
    UsageMetric {
        id: "scry.tokens",
        description: "Model tokens per token bucket, counting each Claude Code iteration at its \
                      own model.",
        dimensions: &TOKEN_DIMENSIONS,
        required: &[],
        records,
        value: UsageValue {
            name: "tokens",
            description: "The sum of the tokens over the call lines.",
            unit: MetricUnit::Tokens,
            sql: sum_sql("tokens"),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        },
    }
    .into_def()
}

/// `usage.calls`: model calls. A call whose iterations ran on two models counts under each.
fn calls() -> MetricDef {
    UsageMetric {
        id: "usage.calls",
        description: "Model calls; a call whose iterations ran on several models counts once \
                      under each.",
        dimensions: &CALL_DIMENSIONS,
        required: &[],
        records: format!(
            "{} WHERE {}",
            line_records(&CALL_DIMENSIONS, "llm_call_id"),
            is_call_sql("source")
        ),
        value: UsageValue {
            name: "calls",
            description: "The count of distinct calls.",
            unit: MetricUnit::Count,
            sql: "toFloat64(uniqExact(llm_call_id))".to_owned(),
            is_additive: false,
            empty_bucket: EmptyBucket::Zero,
        },
    }
    .into_def()
}

const SESSION_COUNT_DIMENSIONS: [UsageDimension; 6] = [
    UsageDimension::Model,
    UsageDimension::Harness,
    UsageDimension::BillingKind,
    UsageDimension::Account,
    UsageDimension::AccountKind,
    UsageDimension::PersonId,
];

/// `usage.sessions`: sessions that made a model call in each bucket.
fn sessions() -> MetricDef {
    UsageMetric {
        id: "usage.sessions",
        description: "Sessions that made at least one model call.",
        dimensions: &SESSION_COUNT_DIMENSIONS,
        required: &[],
        records: line_records(&SESSION_COUNT_DIMENSIONS, "session_id"),
        value: UsageValue {
            name: "sessions",
            description: "The count of distinct sessions.",
            unit: MetricUnit::Count,
            sql: "toFloat64(uniqExact(session_id))".to_owned(),
            is_additive: false,
            empty_bucket: EmptyBucket::Zero,
        },
    }
    .into_def()
}

/// `usage.cost_estimated`: each priced line's tokens at the price in force. A line missing all
/// counts or a required rate adds nothing. `usage.coverage` counts it.
fn cost_estimated() -> MetricDef {
    UsageMetric {
        id: "usage.cost_estimated",
        description: "Estimated cost at API list prices, per billing kind: money spent for \
                      `metered` and `overflow`, the API-equivalent value of plan usage for \
                      `included`. It leaves out the usage of a model without a price, which \
                      `usage.unpriced_tokens` names with its tokens.",
        dimensions: &CALL_DIMENSIONS,
        required: &[UsageDimension::BillingKind],
        records: priced_line_records(&CALL_DIMENSIONS),
        value: UsageValue {
            name: "cost_estimated",
            description: "The sum of the lines' estimated cost.",
            unit: MetricUnit::NanoUsd,
            sql: sum_sql(COST_ESTIMATED_SQL),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        },
    }
    .into_def()
}

const SESSION_COST_DIMENSIONS: [UsageDimension; 2] =
    [UsageDimension::SessionId, UsageDimension::BillingKind];

/// `usage.session_cost_estimated`: [`cost_estimated`] per session, for rules on one session's
/// spend.
fn session_cost_estimated() -> MetricDef {
    UsageMetric {
        id: "usage.session_cost_estimated",
        description: "Estimated cost per session and billing kind, over the session's calls in \
                      the range. It leaves out the usage of a model without a price, which \
                      `usage.unpriced_tokens` names with its tokens.",
        dimensions: &SESSION_COST_DIMENSIONS,
        required: &[UsageDimension::BillingKind],
        records: priced_line_records(&SESSION_COST_DIMENSIONS),
        value: UsageValue {
            name: "cost_estimated",
            description: "The sum of the lines' estimated cost.",
            unit: MetricUnit::NanoUsd,
            sql: sum_sql(COST_ESTIMATED_SQL),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        },
    }
    .into_def()
}

/// `usage.cost_reported`: the cost each harness reports, as received: Claude Code's per call from
/// OTel `api_request`, Codex's per turn from `codex.turn_cost`. Each harness prices on its own
/// basis, so its series never sums with another harness's. A call's model never depends on the
/// query range (`reported_costs`).
fn cost_reported() -> MetricDef {
    let records = "SELECT tenant_id, ts, report_id AS sample, nullIf(harness, '') AS harness, \
        nullIf(model, '') AS model, cost_reported_nano_usd FROM reported_costs"
        .to_owned();
    UsageMetric {
        id: "usage.cost_reported",
        description: "The cost each harness reports, as received: Claude Code's per call, \
                      Codex's per turn. Never summed across harnesses.",
        dimensions: &[UsageDimension::Harness, UsageDimension::CallModel],
        required: &[UsageDimension::Harness],
        records,
        value: UsageValue {
            name: "cost_reported",
            description: "The sum of the reported cost.",
            unit: MetricUnit::NanoUsd,
            sql: "toFloat64(sum(ifNull(cost_reported_nano_usd, 0)))".to_owned(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        },
    }
    .into_def()
}

/// `usage.coverage`: calls by whether their estimate is whole, and requests that failed for
/// good with a cost no surface reports, so a gap shows as a count, never as $0.
fn coverage() -> MetricDef {
    let records = format!(
        "SELECT tenant_id, ts, sample, \
        CAST(if(is_unpriced, 'unpriced', 'priced') AS Nullable(String)) AS status, \
            nullIf(if(is_unpriced, unpriced_models, call_model), '') AS model, \
            nullIf(call_harness, '') AS harness \
         FROM (SELECT any(tenant_id) AS tenant_id, min(ts) AS ts, llm_call_id AS sample, \
                countIf(cost_estimated_nano_usd IS NULL) > 0 AS is_unpriced, \
                arrayStringConcat(arraySort(groupUniqArrayIf(line_model, \
                    cost_estimated_nano_usd IS NULL)), ', ') AS unpriced_models, \
                any(model) AS call_model, any(harness) AS call_harness \
               FROM llm_usage_lines WHERE {is_call} GROUP BY llm_call_id) \
         UNION ALL \
         SELECT tenant_id, ts, error_id, 'aborted', NULL, nullIf(harness, '') \
         FROM errors WHERE is_cost_unknown",
        is_call = is_call_sql("source"),
    );
    UsageMetric {
        id: "usage.coverage",
        description: "Calls with an estimate for every line (`priced`) or a missing estimate \
                      (`unpriced`), and aborted requests with no reported cost. \
                      `usage.unpriced_tokens` gives the tokens no cost includes, those of no \
                      listed call among them.",
        dimensions: &[
            UsageDimension::Status,
            UsageDimension::CoverageModel,
            UsageDimension::Harness,
        ],
        required: &[],
        records,
        value: UsageValue {
            name: "calls",
            description: "The count of calls and aborted requests.",
            unit: MetricUnit::Count,
            sql: "toFloat64(count())".to_owned(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        },
    }
    .into_def()
}

const MODEL_HARNESS_DIMENSIONS: [UsageDimension; 2] =
    [UsageDimension::Model, UsageDimension::Harness];

/// `usage.unpriced_tokens`: the tokens of the lines without an estimate, which every cost leaves
/// out, so a cost can name the models it lacks and how much they used. A line that knows none of its
/// counts has no estimate either, and no tokens to name.
fn unpriced_tokens() -> MetricDef {
    let tokens = TokenBucket::usage_columns()
        .map(bucket_tokens_sql)
        .collect::<Vec<_>>()
        .join(" + ");
    UsageMetric {
        id: "usage.unpriced_tokens",
        description: "The tokens no cost includes: those of the call lines whose model has no \
                      price for them, as `usage.coverage` counts their calls.",
        dimensions: &MODEL_HARNESS_DIMENSIONS,
        required: &[],
        records: format!(
            "{} WHERE NOT ({IS_PRICED_SQL}) AND tokens > 0",
            line_records(&MODEL_HARNESS_DIMENSIONS, &format!("{tokens} AS tokens"))
        ),
        value: UsageValue {
            name: "tokens",
            description: "The sum of the tokens over the call lines without an estimate.",
            unit: MetricUnit::Tokens,
            sql: sum_sql("tokens"),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        },
    }
    .into_def()
}

/// `usage.cache_read_share`: the share of input-side tokens read from the prompt cache, the sum
/// of reads over the sum of input-side tokens, never a mean of per-call shares.
fn cache_read_share() -> MetricDef {
    UsageMetric {
        id: "usage.cache_read_share",
        description: "The share of input-side tokens (uncached, cache read and cache write) read \
                      from cache.",
        dimensions: &MODEL_HARNESS_DIMENSIONS,
        required: &[],
        records: line_records(
            &MODEL_HARNESS_DIMENSIONS,
            &format!(
                "{} AS cache_read, prompt_tokens",
                bucket_tokens_sql("cache_read")
            ),
        ),
        value: UsageValue {
            name: "cache_read_share",
            description: "The sum of cache reads over the sum of input-side tokens.",
            unit: MetricUnit::Ratio,
            sql: cache_read_share_sql("cache_read", "prompt_tokens"),
            is_additive: false,
            empty_bucket: EmptyBucket::Gap,
        },
    }
    .into_def()
}

const CALL_MODEL_HARNESS_DIMENSIONS: [UsageDimension; 2] =
    [UsageDimension::CallModel, UsageDimension::Harness];

/// `usage.cache_misses_after_idle`: calls that started after their session sat idle past the
/// previous call's cache lifetime, as `llm_call_idle_gaps` tells it.
///
/// A call's previous call comes from the whole history of its session, never only the range,
/// so a call whose previous call ran before the range still counts.
fn cache_misses_after_idle() -> MetricDef {
    let records = "SELECT tenant_id, ts, llm_call_id AS sample, nullIf(model, '') AS model, \
        nullIf(harness, '') AS harness, is_idle_past_cache_ttl AS is_idle FROM llm_call_idle_gaps"
        .to_owned();
    UsageMetric {
        id: "usage.cache_misses_after_idle",
        description: "Calls that started after their session sat idle past the prompt cache's \
                      lifetime (five minutes, or an hour after a one-hour cache write), so their \
                      prompt was written again.",
        dimensions: &CALL_MODEL_HARNESS_DIMENSIONS,
        required: &[],
        records,
        value: UsageValue {
            name: "misses",
            description: "The count of calls after an idle gap.",
            unit: MetricUnit::Count,
            sql: "toFloat64(countIf(is_idle))".to_owned(),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        },
    }
    .into_def()
}

/// A line's cache-write cost, in nano-dollars, rounded once per line: its five-minute and
/// one-hour cache-write tokens at their prices in force. Read it only on a line with an estimate
/// ([`IS_PRICED_SQL`]), where every bucket with tokens has a price.
fn cache_write_cost_sql() -> String {
    let costs = [TokenBucket::CacheWrite5m, TokenBucket::CacheWrite1h]
        .map(|bucket| {
            format!(
                "toUInt128(ifNull({}, 0)) * toUInt128(ifNull({}, 0))",
                bucket.as_str(),
                bucket.price_column()
            )
        })
        .join(" + ");
    format!("toUInt64(intDiv({costs} + 500000, 1000000))")
}

/// Whether a line's call is a Claude Code call that `llm_call_idle_gaps` marks idle past its
/// prompt cache's lifetime, so its cache writes rebuilt the prompt. Codex has no cache-write
/// bucket, so its rebuilds can't be told from new input.
const IS_CACHE_REBUILD_SQL: &str = "harness = 'claude-code' AND llm_call_id IN \
    (SELECT llm_call_id FROM llm_call_idle_gaps WHERE is_idle_past_cache_ttl)";

const CACHE_REBUILD_DIMENSIONS: [UsageDimension; 4] = [
    UsageDimension::Model,
    UsageDimension::Harness,
    UsageDimension::BillingKind,
    UsageDimension::SessionId,
];

/// `usage.cache_rebuild_cost`: the whole cache-write cost of the Claude Code calls
/// [`cache_misses_after_idle`] counts, an upper bound on what the rebuilds cost, since a call
/// after the gap also writes its new content, which a warm call writes too.
fn cache_rebuild_cost() -> MetricDef {
    UsageMetric {
        id: "usage.cache_rebuild_cost",
        description: "An upper bound on what rebuilding Claude Code's prompt cache cost: the \
                      whole cache-write cost, at API list prices, of each call that started after \
                      its session sat idle past the cache's lifetime \
                      (`usage.cache_misses_after_idle`), its new content included.",
        dimensions: &CACHE_REBUILD_DIMENSIONS,
        required: &[UsageDimension::BillingKind],
        records: format!(
            "{} WHERE {IS_PRICED_SQL} AND {IS_CACHE_REBUILD_SQL}",
            line_records(
                &CACHE_REBUILD_DIMENSIONS,
                &format!("{} AS cache_rebuild_nano_usd", cache_write_cost_sql()),
            )
        ),
        value: UsageValue {
            name: "cache_rebuild_cost",
            description: "The sum of the calls' cache-write cost.",
            unit: MetricUnit::NanoUsd,
            sql: sum_sql("cache_rebuild_nano_usd"),
            is_additive: true,
            empty_bucket: EmptyBucket::Zero,
        },
    }
    .into_def()
}

const SESSION_CONTEXT_DIMENSIONS: [UsageDimension; 3] = [
    UsageDimension::Model,
    UsageDimension::Harness,
    UsageDimension::SessionId,
];

/// `usage.context_growth`: the largest prompt (input-side tokens) any call sent, per session.
fn context_growth() -> MetricDef {
    UsageMetric {
        id: "usage.context_growth",
        description: "The largest prompt a call sent, in input-side tokens (uncached input, cache \
                      read and cache write; output excluded, as Claude Code's own context figure \
                      counts it).",
        dimensions: &SESSION_CONTEXT_DIMENSIONS,
        required: &[],
        records: line_records(&SESSION_CONTEXT_DIMENSIONS, "call_prompt_tokens"),
        value: UsageValue {
            name: "prompt_tokens",
            description: "The maximum of the calls' input-side tokens.",
            unit: MetricUnit::Tokens,
            sql: "toFloat64(maxOrNull(call_prompt_tokens))".to_owned(),
            is_additive: false,
            empty_bucket: EmptyBucket::Gap,
        },
    }
    .into_def()
}

/// `usage.context_window_share`: [`context_growth`] against the model's context window.
fn context_window_share() -> MetricDef {
    UsageMetric {
        id: "usage.context_window_share",
        description: "The largest share of its model's context window a call's prompt filled.",
        dimensions: &SESSION_CONTEXT_DIMENSIONS,
        required: &[],
        records: line_records(
            &SESSION_CONTEXT_DIMENSIONS,
            "call_prompt_tokens / context_window_tokens AS window_share",
        ),
        value: UsageValue {
            name: "window_share",
            description: "The maximum of the calls' shares of their context window.",
            unit: MetricUnit::Ratio,
            sql: "toFloat64(maxOrNull(window_share))".to_owned(),
            is_additive: false,
            empty_bucket: EmptyBucket::Gap,
        },
    }
    .into_def()
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use chrono::DateTime;
    use proptest::prelude::*;

    use scry_query::test_util::{metric_query, snapshot_queries, time_zone};
    use scry_query::{
        BucketUnit, CalendarBucket, MetricQuery, Page, PageSize, ParamValue, QueryShape,
        SortDirection, TableOrder, TimeRange,
    };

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

    #[test]
    fn the_token_dimensions_are_the_call_dimensions_and_kind() {
        let without_kind: Vec<_> = TOKEN_DIMENSIONS
            .into_iter()
            .filter(|&dimension| dimension != UsageDimension::Kind)
            .collect();
        assert_eq!(without_kind, CALL_DIMENSIONS);
    }

    // Records select from records views, which bound each read themselves, never from a table.
    #[test]
    fn every_metric_reads_only_records_views() {
        for def in metrics() {
            for layer in ["core_", "feat_", "raw_"] {
                assert!(
                    !def.records.0.contains(layer),
                    "{} reads a {layer} table",
                    def.id
                );
            }
        }
    }

    #[test]
    fn every_metric_of_money_requires_billing_kind_or_harness() {
        for def in metrics().filter(|def| {
            def.values
                .iter()
                .any(|value| value.unit == MetricUnit::NanoUsd)
        }) {
            let split = if def.id.as_str() == "usage.cost_reported" {
                "harness"
            } else {
                "billing_kind"
            };
            assert!(
                def.dimensions
                    .iter()
                    .any(|d| d.name.as_str() == split && d.is_required),
                "{} doesn't require {split}",
                def.id
            );
        }
    }

    #[test]
    fn every_metric_keeps_the_rules_of_a_definition() {
        for def in metrics() {
            assert_eq!(def.check(), Ok(()), "{}", def.id);
        }
    }

    const DAY: i64 = 86_400_000_000_000;

    /// A query's shape, by what its SQL text may depend on: a series' unit, or a table.
    #[derive(Clone, Copy, Debug)]
    enum Form {
        Series(BucketUnit),
        Totals,
        Table,
    }

    fn form() -> impl Strategy<Value = Form> {
        prop_oneof![
            prop::sample::select(vec![
                BucketUnit::Minute,
                BucketUnit::Hour,
                BucketUnit::Day,
                BucketUnit::Week,
            ])
            .prop_map(Form::Series),
            Just(Form::Totals),
            Just(Form::Table),
        ]
    }

    /// A query of `form` over `[from, to)` filtering `model` on `value`, its bucket `count`
    /// units in `zone` or its table ascending, reading `page`.
    fn query(
        form: Form,
        (from, to): (i64, i64),
        value: &str,
        count: u32,
        zone: &str,
        page: Page,
    ) -> MetricQuery {
        let range = TimeRange::new(
            DateTime::from_timestamp_nanos(from),
            DateTime::from_timestamp_nanos(to),
        )
        .expect("a valid range");
        let totals = MetricQuery {
            page,
            ..metric_query(range, None, &[("model", value)])
        };
        match form {
            Form::Series(unit) => MetricQuery {
                shape: QueryShape::Series {
                    bucket: CalendarBucket::new(NonZeroU32::new(count).expect("a count"), unit)
                        .expect("a calendar bucket"),
                    time_zone: time_zone(zone),
                },
                ..totals
            },
            Form::Totals => totals,
            Form::Table => MetricQuery {
                shape: QueryShape::Table(TableOrder {
                    value: "tokens".parse().expect("a plain identifier"),
                    direction: SortDirection::Ascending,
                }),
                ..totals
            },
        }
    }

    proptest! {
        // The SQL text depends only on the query's form: every value travels as a parameter,
        // the bucket's count, the zone and the page too.
        #[test]
        fn values_never_reach_the_sql_text(
            form in form(),
            from in 400 * DAY..1000 * DAY,
            len in 1..DAY,
            value in any::<String>(),
            count in any::<prop::sample::Index>(),
            zone in prop::sample::select(vec!["UTC", "America/Los_Angeles", "Asia/Kathmandu"]),
            offset in any::<u64>(),
            size in 1..=1000u32,
        ) {
            // A count the series' unit takes: one dividing the next unit for minutes and hours.
            let count = match form {
                Form::Series(unit) => unit.counts().map_or_else(
                    || u32::try_from(count.index(48)).expect("fits") + 1,
                    |counts| *count.get(counts),
                ),
                Form::Totals | Form::Table => 1,
            };
            let page = Page { offset, size: PageSize::new(size).expect("a valid size") };
            let compiled = tokens()
                .compile(&query(form, (from, from + len), &value, count, zone, page))
                .expect("compiles");
            let baseline = tokens()
                .compile(&query(form, (500 * DAY, 501 * DAY), "", 1, "UTC", Page::default()))
                .expect("compiles");
            prop_assert_eq!(compiled.query.sql(), baseline.query.sql());
            let params = compiled.query.params();
            let has = |value: ParamValue| params.iter().any(|p| p.value == value);
            prop_assert!(has(ParamValue::Text(value)));
            prop_assert!(has(ParamValue::UInt64(offset)));
            prop_assert!(has(ParamValue::UInt32(compiled.series_max())));
            match form {
                Form::Series(_) => {
                    prop_assert!(has(ParamValue::UInt32(count)));
                    prop_assert!(has(ParamValue::Text(zone.to_owned())));
                }
                Form::Totals | Form::Table => prop_assert_eq!(compiled.series_max(), size),
            }
        }
    }
}
