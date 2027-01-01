//! usage-cost's endpoints, each running a query the feature crate builds: prices (`GET` and
//! `POST /prices`), model mappings (`GET` and `POST /model-aliases`), people (`GET` and
//! `POST /people`; `GET`, `PUT` and `DELETE /people/{person_id}`), shared accounts (`GET` and
//! `PUT /shared-accounts`), the costliest sessions (`GET /usage/sessions`), the costliest
//! repositories, branches and pull requests (`GET /usage/work`) and the Usage page's figures
//! (`GET /usage/figures`); and the price history's seed, which the server runs at start.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroU32;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::{StatusCode, header};
use chrono::{DateTime, FixedOffset, NaiveDate, TimeDelta, Utc};
use scry_feature_usage_cost::{
    self as usage_cost, CallSpanRow, Figure, ModelAliasRow, PriceRow, SessionCostRow, TreeCostRow,
    WorkCostRow, WorkGrouping,
};
use scry_query::{
    BUCKETS_MAX, BucketUnit, CalendarBucket, MetricDef, MetricPage, MetricRow, TimeRange, TimeZone,
    TokenBucket, epoch_day, price_catalog,
};
use scry_schema::{HostId, ModelId, Person as PersonName, PersonId, TenantId};
use scry_store::{PostgresQueryError, ReaderPool};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use super::sessions::{TokenCounts, first_prompt_lines};
use super::{
    DEFAULT_PAGE_LIMIT, JsonBody, ListRange, PageParams, Params, PathParams, RangeParams, next_page,
};
use crate::caller::Caller;
use crate::metrics::{self, Interface, MetricResponse};
use crate::problem::{FieldError, RangeNames};
use crate::{App, Problem, ProblemKind, Stores};

/// Who this host's records belong to, unless a record's own `scry.person`, account or email names
/// a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HostPerson {
    /// Set as `[agent] person`, which replaces any mapping of the host.
    Configured(PersonName),
    /// Read from `git config user.email`, which maps the host only where nothing does yet, so a
    /// person's own mapping of the host stays.
    FromGit(PersonName),
}

/// Maps `host` to the person whose `scry.person` is the host's person, adding that person when
/// none is.
///
/// # Errors
///
/// When the write fails.
pub async fn record_host_person(
    stores: &Stores,
    tenant: TenantId,
    host: HostId,
    person: &HostPerson,
) -> Result<(), PostgresQueryError> {
    let (name, mapping) = match person {
        HostPerson::Configured(name) => (name, usage_cost::HostMapping::Replace),
        HostPerson::FromGit(name) => (name, usage_cost::HostMapping::IfUnmapped),
    };
    let statement = usage_cost::map_host(host, name, new_person_id(), mapping);
    stores.postgres.execute(tenant, &statement).await?;
    Ok(())
}

/// Brings the price history up to the price catalog built into this binary, adding only rows
/// whose price differs from the latest seeded one, and replaces the model rules with its.
pub(crate) async fn seed_prices(
    stores: &Stores,
    tenant: TenantId,
) -> Result<(), PostgresQueryError> {
    let catalog = price_catalog();
    for statement in usage_cost::seed_statements(catalog)
        .into_iter()
        .chain([usage_cost::model_rule_statement(catalog)])
    {
        stores.postgres.execute(tenant, &statement).await?;
    }
    Ok(())
}

/// A call's speed, as prices tell them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PriceSpeed {
    /// Standard speed.
    Standard,
    /// Claude Code fast mode, Codex `priority`.
    Fast,
    /// Codex `ultrafast`.
    Ultrafast,
}

impl From<scry_query::PriceSpeed> for PriceSpeed {
    fn from(speed: scry_query::PriceSpeed) -> Self {
        match speed {
            scry_query::PriceSpeed::Standard => Self::Standard,
            scry_query::PriceSpeed::Fast => Self::Fast,
            scry_query::PriceSpeed::Ultrafast => Self::Ultrafast,
        }
    }
}

impl From<PriceSpeed> for scry_query::PriceSpeed {
    fn from(speed: PriceSpeed) -> Self {
        match speed {
            PriceSpeed::Standard => Self::Standard,
            PriceSpeed::Fast => Self::Fast,
            PriceSpeed::Ultrafast => Self::Ultrafast,
        }
    }
}

/// Which of a model's rates a price is: its base rate, or the rate a whole request takes once its
/// prompt passes the model's long-prompt size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PromptTier {
    /// The base rate.
    Base,
    /// The long-prompt rate.
    Long,
}

impl From<scry_query::PromptTier> for PromptTier {
    fn from(tier: scry_query::PromptTier) -> Self {
        match tier {
            scry_query::PromptTier::Base => Self::Base,
            scry_query::PromptTier::Long => Self::Long,
        }
    }
}

impl From<PromptTier> for scry_query::PromptTier {
    fn from(tier: PromptTier) -> Self {
        match tier {
            PromptTier::Base => Self::Base,
            PromptTier::Long => Self::Long,
        }
    }
}

/// The token bucket a price applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub(crate) enum PriceBucket {
    /// Uncached input tokens.
    #[serde(rename = "input_uncached")]
    InputUncached,
    /// Cache-read tokens.
    #[serde(rename = "cache_read")]
    CacheRead,
    /// Tokens written to a five-minute cache.
    #[serde(rename = "cache_write_5m")]
    CacheWrite5m,
    /// Tokens written to a one-hour cache.
    #[serde(rename = "cache_write_1h")]
    CacheWrite1h,
    /// Output tokens.
    #[serde(rename = "output")]
    Output,
}

impl From<TokenBucket> for PriceBucket {
    fn from(bucket: TokenBucket) -> Self {
        match bucket {
            TokenBucket::InputUncached => Self::InputUncached,
            TokenBucket::CacheRead => Self::CacheRead,
            TokenBucket::CacheWrite5m => Self::CacheWrite5m,
            TokenBucket::CacheWrite1h => Self::CacheWrite1h,
            TokenBucket::Output => Self::Output,
        }
    }
}

impl From<PriceBucket> for TokenBucket {
    fn from(bucket: PriceBucket) -> Self {
        match bucket {
            PriceBucket::InputUncached => Self::InputUncached,
            PriceBucket::CacheRead => Self::CacheRead,
            PriceBucket::CacheWrite5m => Self::CacheWrite5m,
            PriceBucket::CacheWrite1h => Self::CacheWrite1h,
            PriceBucket::Output => Self::Output,
        }
    }
}

/// Where a price or alias row came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Origin {
    /// The price catalog built into scry: its own supplement and the genai-prices snapshot.
    Seed,
    /// A person's custom price or mapping.
    User,
}

impl From<usage_cost::Origin> for Origin {
    fn from(origin: usage_cost::Origin) -> Self {
        match origin {
            usage_cost::Origin::Seed => Self::Seed,
            usage_cost::Origin::User => Self::User,
        }
    }
}

/// One row of the price history: one bucket's price for a model, speed, tier and region from a UTC
/// day on. Rows are only added, never edited: a later row of the same key replaces it from its
/// `effective_from` on, and a user row wins over a seeded one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct Price {
    /// The row's id, a `UUIDv7`.
    #[schema(value_type = String, format = Uuid)]
    pub(crate) id: usage_cost::PriceId,
    /// The model id it prices.
    pub(crate) model: String,
    /// The token bucket it prices.
    pub(crate) bucket: PriceBucket,
    /// The speed it prices.
    pub(crate) speed: PriceSpeed,
    /// The provider's service tier it prices; empty when it names none.
    pub(crate) service_tier: String,
    /// The provider's region it prices; empty when it names none.
    pub(crate) region: String,
    /// Which of the model's rates it is.
    pub(crate) prompt_tier: PromptTier,
    /// The first UTC day it applies to; 1970-01-01 for all past usage.
    pub(crate) effective_from: NaiveDate,
    /// The price, in billionths of a US dollar per million tokens.
    #[schema(maximum = 9_007_199_254_740_991_u64)]
    pub(crate) nano_usd_per_mtok: u64,
    /// Where the row came from.
    pub(crate) origin: Origin,
}

/// A page of price rows, newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct PricePage {
    /// The rows.
    pub(crate) items: Vec<Price>,
    /// The next page's token; null on the last page.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

/// A custom price for one bucket of a model, added as a user row; a model's full custom price is
/// one per bucket.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewPrice {
    /// The model id to price.
    pub(crate) model: String,
    /// The token bucket to price.
    pub(crate) bucket: PriceBucket,
    /// The speed to price.
    pub(crate) speed: PriceSpeed,
    /// The provider's service tier to price; empty for none.
    pub(crate) service_tier: String,
    /// The provider's region to price; empty for none.
    pub(crate) region: String,
    /// Which of the model's rates to price.
    pub(crate) prompt_tier: PromptTier,
    /// The first UTC day it applies to; absent for all past and future usage.
    pub(crate) effective_from: Option<NaiveDate>,
    /// The price, in billionths of a US dollar per million tokens.
    #[schema(maximum = 9_007_199_254_740_991_u64)]
    pub(crate) nano_usd_per_mtok: u64,
}

/// One row of the model mappings: from a UTC day on, usage of `alias` is priced as
/// `model`'s. Rows are only added, as prices are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ModelAlias {
    /// The row's id, a `UUIDv7`.
    #[schema(value_type = String, format = Uuid)]
    pub(crate) id: usage_cost::ModelAliasId,
    /// The model id or routing name it maps.
    pub(crate) alias: String,
    /// The model whose prices it takes.
    pub(crate) model: String,
    /// The first UTC day it applies to; 1970-01-01 for all past usage.
    pub(crate) effective_from: NaiveDate,
    /// Where the row came from.
    pub(crate) origin: Origin,
}

/// A page of model mappings, newest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ModelAliasPage {
    /// The rows.
    pub(crate) items: Vec<ModelAlias>,
    /// The next page's token; null on the last page.
    #[schema(required = true)]
    pub(crate) next_page_token: Option<String>,
}

/// A mapping of a model id to another model's prices, added as a user row.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewModelAlias {
    /// The model id to map.
    pub(crate) alias: String,
    /// The model whose prices it takes.
    pub(crate) model: String,
    /// The first UTC day it applies to; absent for all past and future usage.
    pub(crate) effective_from: Option<NaiveDate>,
}

/// A list page's position, newest first: the row id it starts at (inclusive), from the page
/// token, and its size. A token is a row id, the first row of the page it names.
struct UuidPage {
    from: Option<Uuid>,
    limit: u32,
}

impl UuidPage {
    /// The page `page` asks for; a token that isn't a row id is refused.
    fn parse(page: &PageParams) -> Result<Self, Problem> {
        let from = page
            .page_token
            .as_deref()
            .map(|token| {
                token.parse::<Uuid>().map_err(|_| {
                    Problem::detailed(
                        ProblemKind::InvalidRequest,
                        "`page_token` isn't a token this endpoint returned".to_owned(),
                    )
                })
            })
            .transpose()?;
        let limit = page.limit.map_or(DEFAULT_PAGE_LIMIT, |l| l.get().get());
        Ok(Self { from, limit })
    }

    /// The rows to fetch: the page's, and one more, the next page's first.
    const fn fetch_limit(&self) -> u32 {
        self.limit + 1
    }

    /// `rows`, fetched by [`Self::fetch_limit`], split into the page's rows and the next page's
    /// token.
    fn split<T, I: fmt::Display>(&self, mut rows: Vec<T>, id: impl Fn(&T) -> I) -> PageRows<T> {
        let limit = usize::try_from(self.limit).unwrap_or(usize::MAX);
        let next_page_token = rows.get(limit).map(|row| id(row).to_string());
        rows.truncate(limit);
        PageRows {
            rows,
            next_page_token,
        }
    }
}

/// One page of rows and where the next starts.
#[derive(Debug, PartialEq, Eq)]
struct PageRows<T> {
    /// The page's rows.
    rows: Vec<T>,
    /// The first row past the page, as a token; null on the last page.
    next_page_token: Option<String>,
}

impl From<PriceRow> for Price {
    fn from(row: PriceRow) -> Self {
        let PriceRow {
            price_id,
            model,
            bucket,
            service_tier,
            speed,
            region,
            prompt_tier,
            effective_from,
            nano_usd_per_mtok,
            origin,
        } = row;
        Self {
            id: price_id,
            model,
            bucket: bucket.into(),
            speed: speed.into(),
            service_tier,
            region,
            prompt_tier: prompt_tier.into(),
            effective_from,
            nano_usd_per_mtok,
            origin: origin.into(),
        }
    }
}

impl From<ModelAliasRow> for ModelAlias {
    fn from(row: ModelAliasRow) -> Self {
        let ModelAliasRow {
            alias_id,
            alias,
            model,
            effective_from,
            origin,
        } = row;
        Self {
            id: alias_id,
            alias,
            model,
            effective_from,
            origin: origin.into(),
        }
    }
}

/// The model id the request's `field` holds; a blank one names none.
fn parse_model_id(field: &str, value: &str) -> Result<ModelId, FieldError> {
    let blank = || FieldError {
        field: field.to_owned(),
        message: "must name a model".to_owned(),
    };
    if value.trim().is_empty() {
        return Err(blank());
    }
    value.parse().map_err(|_| blank())
}

/// The first day of all usage, for a row a person added without a day.
fn first_day(day: Option<NaiveDate>) -> NaiveDate {
    day.unwrap_or_else(epoch_day)
}

/// The answer to a create: `201`, the row, and a `Location` that reads it back, the first row
/// of the list page that starts at it.
fn created<T>(
    list: &str,
    id: impl fmt::Display,
    row: T,
) -> (StatusCode, [(header::HeaderName, String); 1], Json<T>) {
    let location = format!("{list}?page_token={id}&limit=1");
    (
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(row),
    )
}

/// Lists price rows, seeded and custom.
#[utoipa::path(
    get,
    path = "/api/v0/prices",
    tag = "usage-cost",
    params(PageParams),
    responses(
        (status = 200, description = "A page of price rows", body = PricePage),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_prices(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(page): Params<PageParams>,
) -> Result<Json<PricePage>, Problem> {
    let tenant = app.tenant(caller).await?;
    let page = UuidPage::parse(&page)?;
    let rows = app
        .stores
        .postgres
        .fetch(
            tenant,
            &usage_cost::list_prices(
                page.from.map(usage_cost::PriceId::from_uuid),
                page.fetch_limit(),
            ),
        )
        .await
        .map_err(Problem::internal)?;
    let PageRows {
        rows,
        next_page_token,
    } = page.split(rows, |row| row.price_id);
    Ok(Json(PricePage {
        items: rows.into_iter().map(Price::from).collect(),
        next_page_token,
    }))
}

/// Adds a custom price for one bucket of a model.
#[utoipa::path(
    post,
    path = "/api/v0/prices",
    tag = "usage-cost",
    request_body = NewPrice,
    responses(
        (status = 201, description = "The row, at the `Location` header's URL", body = Price,
            headers(("Location" = String, description = "The new row's URL"))),
        (status = 400, description = "The body isn't JSON of its shape", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "A field breaks its rules", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn create_price(
    State(app): State<Arc<App>>,
    caller: Caller,
    JsonBody(price): JsonBody<NewPrice>,
) -> Result<(StatusCode, [(header::HeaderName, String); 1], Json<Price>), Problem> {
    let NewPrice {
        model,
        bucket,
        speed,
        service_tier,
        region,
        prompt_tier,
        effective_from,
        nano_usd_per_mtok,
    } = price;
    let too_high = (nano_usd_per_mtok > MAX_NANO_USD_PER_MTOK).then(|| FieldError {
        field: "/nano_usd_per_mtok".to_owned(),
        message: format!("must be at most {MAX_NANO_USD_PER_MTOK}"),
    });
    let model = match (parse_model_id("/model", &model), too_high) {
        (Ok(model), None) => model,
        (model, too_high) => {
            let errors = model.err().into_iter().chain(too_high).collect();
            return Err(Problem::validation(errors));
        }
    };
    let tenant = app.tenant(caller).await?;
    let query = usage_cost::add_price(usage_cost::NewPrice {
        model,
        bucket: bucket.into(),
        service_tier,
        speed: speed.into(),
        region,
        prompt_tier: prompt_tier.into(),
        effective_from: first_day(effective_from),
        nano_usd_per_mtok,
    });
    let row = app
        .stores
        .postgres
        .fetch(tenant, &query)
        .await
        .map_err(Problem::internal)?
        .into_iter()
        .next()
        .ok_or_else(|| Problem::new(ProblemKind::Internal))?;
    app.pending_reprice.mark();
    let price = Price::from(row);
    Ok(created("/api/v0/prices", price.id, price))
}

/// The highest price a row may hold, so it stays exact as a JavaScript number.
const MAX_NANO_USD_PER_MTOK: u64 = 9_007_199_254_740_991;

/// Lists model mappings, seeded and custom.
#[utoipa::path(
    get,
    path = "/api/v0/model-aliases",
    tag = "usage-cost",
    params(PageParams),
    responses(
        (status = 200, description = "A page of mappings", body = ModelAliasPage),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_model_aliases(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(page): Params<PageParams>,
) -> Result<Json<ModelAliasPage>, Problem> {
    let tenant = app.tenant(caller).await?;
    let page = UuidPage::parse(&page)?;
    let rows = app
        .stores
        .postgres
        .fetch(
            tenant,
            &usage_cost::list_model_aliases(
                page.from.map(usage_cost::ModelAliasId::from_uuid),
                page.fetch_limit(),
            ),
        )
        .await
        .map_err(Problem::internal)?;
    let PageRows {
        rows,
        next_page_token,
    } = page.split(rows, |row| row.alias_id);
    Ok(Json(ModelAliasPage {
        items: rows.into_iter().map(ModelAlias::from).collect(),
        next_page_token,
    }))
}

/// Maps a model id to another model's prices.
#[utoipa::path(
    post,
    path = "/api/v0/model-aliases",
    tag = "usage-cost",
    request_body = NewModelAlias,
    responses(
        (status = 201, description = "The row, at the `Location` header's URL", body = ModelAlias,
            headers(("Location" = String, description = "The new row's URL"))),
        (status = 400, description = "The body isn't JSON of its shape", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "A field breaks its rules", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn create_model_alias(
    State(app): State<Arc<App>>,
    caller: Caller,
    JsonBody(mapping): JsonBody<NewModelAlias>,
) -> Result<
    (
        StatusCode,
        [(header::HeaderName, String); 1],
        Json<ModelAlias>,
    ),
    Problem,
> {
    let NewModelAlias {
        alias,
        model,
        effective_from,
    } = mapping;
    let same = (alias == model).then(|| FieldError {
        field: "/model".to_owned(),
        message: "must differ from the alias".to_owned(),
    });
    let parsed = (
        parse_model_id("/alias", &alias),
        parse_model_id("/model", &model),
    );
    let (alias, model) = match (parsed, same) {
        ((Ok(alias), Ok(model)), None) => (alias, model),
        ((alias, model), same) => {
            let errors = alias
                .err()
                .into_iter()
                .chain(model.err())
                .chain(same)
                .collect();
            return Err(Problem::validation(errors));
        }
    };
    let tenant = app.tenant(caller).await?;
    let row = app
        .stores
        .postgres
        .fetch(
            tenant,
            &usage_cost::add_model_alias(&alias, &model, first_day(effective_from)),
        )
        .await
        .map_err(Problem::internal)?
        .into_iter()
        .next()
        .ok_or_else(|| Problem::new(ProblemKind::Internal))?;
    app.pending_reprice.mark();
    let mapping = ModelAlias::from(row);
    Ok(created("/api/v0/model-aliases", mapping.id, mapping))
}

/// What an identity is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IdentityKind {
    /// An email a harness's OTel records carry (`user.email`).
    Email,
    /// A scry agent's host id.
    Host,
    /// An account id a harness's OTel records carry, or a harness install's id for a call on no
    /// login.
    Account,
    /// The `scry.person` a record's sender names, which `[agent] person` sets.
    ScryPerson,
}

impl From<scry_schema::IdentityKind> for IdentityKind {
    fn from(kind: scry_schema::IdentityKind) -> Self {
        match kind {
            scry_schema::IdentityKind::Email => Self::Email,
            scry_schema::IdentityKind::Host => Self::Host,
            scry_schema::IdentityKind::Account => Self::Account,
            scry_schema::IdentityKind::ScryPerson => Self::ScryPerson,
        }
    }
}

/// An identity that names a person.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    /// What it is.
    pub(crate) identity_kind: IdentityKind,
    /// The email, host id, account id or `scry.person`.
    pub(crate) identity: String,
}

/// A person: an id, a name and the identities that name them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct Person {
    /// Their id, which the usage metrics' `person_id` dimension names.
    #[schema(value_type = String, format = Uuid)]
    pub(crate) id: PersonId,
    /// Their name.
    pub(crate) name: String,
    /// Their identities, by kind then value.
    pub(crate) identities: Vec<Identity>,
}

/// Every person of the tenant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct PeopleList {
    /// The people, by name.
    pub(crate) items: Vec<Person>,
}

/// A person's name and identities, to add or replace. An identity another person holds moves
/// to this one, which is how two people merge.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewPerson {
    /// Their name.
    pub(crate) name: String,
    /// Their identities.
    pub(crate) identities: Vec<Identity>,
}

/// The accounts marked shared: each names no person, so its calls take their `scry.person`'s or
/// their host's person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SharedAccounts {
    /// The account ids, sorted.
    pub(crate) accounts: Vec<String>,
}

/// A new person's id: a `UUIDv7`, so ids sort in the order people were added.
#[expect(
    clippy::disallowed_methods,
    reason = "the server is the edge that draws a new person's id"
)]
fn new_person_id() -> PersonId {
    PersonId::from_uuid(Uuid::now_v7())
}

/// The person a path's `person_id` names; one that isn't a UUID names none.
fn parse_person_id(person_id: &str) -> Result<PersonId, Problem> {
    person_id
        .parse()
        .map_err(|_| Problem::new(ProblemKind::NotFound))
}

/// A person's name and identities as a request gives them, parsed.
struct ParsedPerson {
    name: PersonName,
    identities: Vec<usage_cost::Identity>,
}

/// `person`'s name and identities, parsed: the name and each identity's value trimmed and never
/// empty, a host a host id, and each identity once.
fn parse_person(person: NewPerson) -> Result<ParsedPerson, Problem> {
    let NewPerson { name, identities } = person;
    let mut errors = Vec::new();
    let name = name.parse::<PersonName>().map_err(|_| FieldError {
        field: "/name".to_owned(),
        message: "must name the person".to_owned(),
    });
    // Keyed by kind and stored text, so each identity is added once.
    let mut parsed = std::collections::BTreeMap::new();
    for (
        index,
        Identity {
            identity_kind,
            identity,
        },
    ) in identities.into_iter().enumerate()
    {
        let identity = match (identity_kind, identity.trim()) {
            (_, "") => Err("must not be empty"),
            (IdentityKind::Host, value) => value
                .parse::<HostId>()
                .map(usage_cost::Identity::Host)
                .map_err(|_| "must be a host id"),
            (IdentityKind::Email, value) => Ok(usage_cost::Identity::Email(value.to_owned())),
            (IdentityKind::Account, value) => Ok(usage_cost::Identity::Account(value.to_owned())),
            (IdentityKind::ScryPerson, value) => {
                Ok(usage_cost::Identity::ScryPerson(value.to_owned()))
            }
        };
        match identity {
            Ok(identity) => {
                parsed.insert((identity_kind, identity.to_string()), identity);
            }
            Err(message) => errors.push(FieldError {
                field: format!("/identities/{index}/identity"),
                message: message.to_owned(),
            }),
        }
    }
    match name {
        Ok(name) if errors.is_empty() => {
            let identities = parsed.into_values().collect();
            Ok(ParsedPerson { name, identities })
        }
        name => Err(Problem::validation(
            name.err().into_iter().chain(errors).collect(),
        )),
    }
}

impl From<usage_cost::Identity> for Identity {
    fn from(identity: usage_cost::Identity) -> Self {
        Self {
            identity_kind: identity.kind().into(),
            identity: identity.to_string(),
        }
    }
}

impl From<usage_cost::PersonRow> for Person {
    fn from(row: usage_cost::PersonRow) -> Self {
        let usage_cost::PersonRow {
            person_id,
            name,
            identities,
        } = row;
        Self {
            id: person_id,
            name: name.as_str().to_owned(),
            identities: identities.into_iter().map(Identity::from).collect(),
        }
    }
}

/// The person `person_id` of `tenant`, or not found.
async fn read_person(app: &App, tenant: TenantId, person_id: PersonId) -> Result<Person, Problem> {
    app.stores
        .postgres
        .fetch(tenant, &usage_cost::get_person(person_id))
        .await
        .map_err(Problem::internal)?
        .into_iter()
        .next()
        .map(Person::from)
        .ok_or_else(|| Problem::new(ProblemKind::NotFound))
}

/// Lists the tenant's people, each with the identities that name them.
#[utoipa::path(
    get,
    path = "/api/v0/people",
    tag = "usage-cost",
    responses(
        (status = 200, description = "The people", body = PeopleList),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_people(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<PeopleList>, Problem> {
    let tenant = app.tenant(caller).await?;
    let people = app
        .stores
        .postgres
        .fetch(tenant, &usage_cost::list_people())
        .await
        .map_err(Problem::internal)?;
    Ok(Json(PeopleList {
        items: people.into_iter().map(Person::from).collect(),
    }))
}

/// Adds a person with their identities.
#[utoipa::path(
    post,
    path = "/api/v0/people",
    tag = "usage-cost",
    request_body = NewPerson,
    responses(
        (status = 201, description = "The person, at the `Location` header's URL", body = Person,
            headers(("Location" = String, description = "The person's URL"))),
        (status = 400, description = "The body isn't JSON of its shape", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "A field breaks its rules", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn create_person(
    State(app): State<Arc<App>>,
    caller: Caller,
    JsonBody(person): JsonBody<NewPerson>,
) -> Result<(StatusCode, [(header::HeaderName, String); 1], Json<Person>), Problem> {
    let ParsedPerson { name, identities } = parse_person(person)?;
    let tenant = app.tenant(caller).await?;
    let person_id = new_person_id();
    app.stores
        .postgres
        .execute(
            tenant,
            &usage_cost::add_person(person_id, &name, &identities),
        )
        .await
        .map_err(Problem::internal)?;
    let person = read_person(&app, tenant, person_id).await?;
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, format!("/api/v0/people/{person_id}"))],
        Json(person),
    ))
}

/// Reads a person.
#[utoipa::path(
    get,
    path = "/api/v0/people/{person_id}",
    tag = "usage-cost",
    params(("person_id" = String, Path, format = Uuid, description = "The person's id")),
    responses(
        (status = 200, description = "The person", body = Person),
        (status = 404, description = "No person has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn get_person(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(person_id): PathParams<String>,
) -> Result<Json<Person>, Problem> {
    let person_id = parse_person_id(&person_id)?;
    let tenant = app.tenant(caller).await?;
    Ok(Json(read_person(&app, tenant, person_id).await?))
}

/// Renames a person and makes the given identities exactly theirs.
#[utoipa::path(
    put,
    path = "/api/v0/people/{person_id}",
    tag = "usage-cost",
    params(("person_id" = String, Path, format = Uuid, description = "The person's id")),
    request_body = NewPerson,
    responses(
        (status = 200, description = "The person", body = Person),
        (status = 400, description = "The body isn't JSON of its shape", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No person has this id", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "A field breaks its rules", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn put_person(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(person_id): PathParams<String>,
    JsonBody(person): JsonBody<NewPerson>,
) -> Result<Json<Person>, Problem> {
    let person_id = parse_person_id(&person_id)?;
    let ParsedPerson { name, identities } = parse_person(person)?;
    let tenant = app.tenant(caller).await?;
    let [found, _] = app
        .stores
        .postgres
        .execute_all(
            tenant,
            &usage_cost::put_person(person_id, &name, &identities),
        )
        .await
        .map_err(Problem::internal)?;
    if found == 0 {
        return Err(Problem::new(ProblemKind::NotFound));
    }
    Ok(Json(read_person(&app, tenant, person_id).await?))
}

/// Removes a person and every identity that names them.
#[utoipa::path(
    delete,
    path = "/api/v0/people/{person_id}",
    tag = "usage-cost",
    params(("person_id" = String, Path, format = Uuid, description = "The person's id")),
    responses(
        (status = 204, description = "The person is gone"),
        (status = 404, description = "No person has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn delete_person(
    State(app): State<Arc<App>>,
    caller: Caller,
    PathParams(person_id): PathParams<String>,
) -> Result<StatusCode, Problem> {
    let person_id = parse_person_id(&person_id)?;
    let tenant = app.tenant(caller).await?;
    let deleted = app
        .stores
        .postgres
        .execute(tenant, &usage_cost::delete_person(person_id))
        .await
        .map_err(Problem::internal)?;
    if deleted == 0 {
        return Err(Problem::new(ProblemKind::NotFound));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Lists the accounts marked shared.
#[utoipa::path(
    get,
    path = "/api/v0/shared-accounts",
    tag = "usage-cost",
    responses(
        (status = 200, description = "The shared accounts", body = SharedAccounts),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn get_shared_accounts(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<SharedAccounts>, Problem> {
    let tenant = app.tenant(caller).await?;
    let accounts = app
        .stores
        .postgres
        .fetch(tenant, &usage_cost::list_shared_accounts())
        .await
        .map_err(Problem::internal)?;
    Ok(Json(SharedAccounts {
        accounts: accounts.into_iter().map(|row| row.account).collect(),
    }))
}

/// Makes the given accounts exactly the shared ones; an account a person held moves out of
/// their identities.
#[utoipa::path(
    put,
    path = "/api/v0/shared-accounts",
    tag = "usage-cost",
    request_body = SharedAccounts,
    responses(
        (status = 200, description = "The shared accounts", body = SharedAccounts),
        (status = 400, description = "The body isn't JSON of its shape", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "An account is empty", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The write failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn put_shared_accounts(
    State(app): State<Arc<App>>,
    caller: Caller,
    JsonBody(shared): JsonBody<SharedAccounts>,
) -> Result<Json<SharedAccounts>, Problem> {
    let mut accounts = std::collections::BTreeSet::new();
    let mut errors = Vec::new();
    for (index, account) in shared.accounts.iter().enumerate() {
        match account.trim() {
            "" => errors.push(FieldError {
                field: format!("/accounts/{index}"),
                message: "must not be empty".to_owned(),
            }),
            account => {
                accounts.insert(account.to_owned());
            }
        }
    }
    if !errors.is_empty() {
        return Err(Problem::validation(errors));
    }
    let accounts: Vec<String> = accounts.into_iter().collect();
    let tenant = app.tenant(caller).await?;
    app.stores
        .postgres
        .execute(tenant, &usage_cost::put_shared_accounts(&accounts))
        .await
        .map_err(Problem::internal)?;
    Ok(Json(SharedAccounts { accounts }))
}

/// Which money a cost counts: `total` (the default), every call at API prices, every billing kind
/// added; `spent`, money spent, the `metered` and `overflow` estimates; or `plan_value`, the
/// `included` estimate at API prices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SpendBasis {
    /// Every call at API prices: every billing kind added.
    #[default]
    Total,
    /// Money spent: the `metered` and `overflow` estimates.
    Spent,
    /// Plan value: the `included` estimate, at API prices.
    PlanValue,
}

impl SpendBasis {
    /// The basis's name in `rank_by` and `basis`, which the app's `basis` search key shares.
    pub(crate) fn as_str(self) -> &'static str {
        scry_query::SpendBasis::from(self).as_str()
    }

    /// The `&basis=` parameter an app link adds for the basis, empty for the total.
    pub(crate) fn app_param(self) -> String {
        match self {
            // The app's money is the total unless its link names another basis.
            Self::Total => String::new(),
            Self::Spent | Self::PlanValue => format!("&basis={}", self.as_str()),
        }
    }
}

impl From<SpendBasis> for scry_query::SpendBasis {
    fn from(basis: SpendBasis) -> Self {
        match basis {
            SpendBasis::Total => Self::Total,
            SpendBasis::Spent => Self::Spent,
            SpendBasis::PlanValue => Self::PlanValue,
        }
    }
}

/// The most items a costliest list returns: 1 to 100.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "u32")]
pub(crate) struct CostliestLimit(u32);

impl CostliestLimit {
    /// The most a limit may be.
    const MAX: u32 = 100;

    /// The limit.
    pub(crate) const fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for CostliestLimit {
    type Error = InvalidCostliestLimitError;

    fn try_from(limit: u32) -> Result<Self, Self::Error> {
        (1..=Self::MAX)
            .contains(&limit)
            .then_some(Self(limit))
            .ok_or(InvalidCostliestLimitError { limit })
    }
}

/// A costliest list's limit outside 1 to 100.
#[derive(Debug, Error)]
#[error("`limit` must be from 1 to {max}, not {limit}", max = CostliestLimit::MAX)]
pub(crate) struct InvalidCostliestLimitError {
    limit: u32,
}

/// The size of the costliest-sessions list, what it ranks by, and whether it ranks trees.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct CostliestSessionsParams {
    /// The most sessions to return, 1 to 100; 8 when absent.
    #[param(value_type = Option<u32>, minimum = 1, maximum = 100)]
    pub(crate) limit: Option<CostliestLimit>,
    /// What ranks the sessions; `total` when absent. Sessions equal in it rank by money spent,
    /// plan value and billing unknown, in that order, past its own kinds.
    #[serde(default)]
    #[param(required = false, inline)]
    pub(crate) rank_by: SpendBasis,
    /// Rank root sessions by their whole tree's spend in the range, each row with `tree` set;
    /// false or absent ranks each session by its own.
    #[serde(default)]
    pub(crate) tree: bool,
}

/// An estimated cost per billing kind, in nano-dollars, each kind apart; their sum is the total at
/// API prices, not money spent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct CostByBillingKind {
    /// Plan usage, valued at API prices.
    pub(crate) included: u64,
    /// Past a plan's limit: Claude extra usage, Codex credits.
    pub(crate) overflow: u64,
    /// Billed per token.
    pub(crate) metered: u64,
    /// No evidence of how it bills.
    pub(crate) unknown: u64,
}

impl CostByBillingKind {
    fn new(included: u64, overflow: u64, metered: u64, unknown: u64) -> Self {
        Self {
            included,
            overflow,
            metered,
            unknown,
        }
    }

    /// The cost of the billing kind named `kind`; an unnamed one is unknown.
    fn kind_mut(&mut self, kind: &str) -> &mut u64 {
        match kind {
            "included" => &mut self.included,
            "overflow" => &mut self.overflow,
            "metered" => &mut self.metered,
            _ => &mut self.unknown,
        }
    }

    /// The cost at API prices, every kind added.
    pub(crate) const fn total(&self) -> u64 {
        self.included + self.overflow + self.metered + self.unknown
    }

    /// The money spent: what a plan doesn't include.
    pub(crate) const fn spent(&self) -> u64 {
        self.overflow + self.metered
    }
}

/// One session's usage over the range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct SessionCost {
    /// The session.
    pub(crate) session_id: String,
    /// The harness that ran it, such as `claude-code`.
    pub(crate) harness: String,
    /// Its latest title; null when nothing named it or before its facts are stored.
    #[schema(required = true)]
    pub(crate) title: Option<String>,
    /// The first line a person typed into it, for the web app to show in the title's place; null
    /// when it has a title or no readable prompt, for a subagent, and in every MCP answer.
    #[schema(required = true)]
    pub(crate) first_prompt: Option<String>,
    /// Its working folder; null when unknown or before its facts are stored.
    #[schema(required = true)]
    pub(crate) cwd: Option<String>,
    /// The model it spent the most on.
    pub(crate) model: String,
    /// Its turns, over its whole life; 0 before its facts are stored.
    pub(crate) turn_count: u64,
    /// Its model calls in the range.
    pub(crate) llm_call_count: u64,
    /// Its tokens in the range, every bucket.
    pub(crate) token_count: u64,
    /// Its new tokens in the range: output, uncached input and cache writes, without cache reads,
    /// as Usage's Tokens figure counts them.
    pub(crate) new_token_count: u64,
    /// Its estimated cost, per billing kind.
    pub(crate) cost_estimated_nano_usd: CostByBillingKind,
    /// Lines excluded from the estimate because all counts or a required rate are missing.
    pub(crate) unpriced_line_count: u64,
    /// With `tree=true`, the root's own share and its tree's facts, and every figure above but
    /// the root's title, folder and turns is its tree's in the range; null otherwise.
    #[schema(required = true)]
    pub(crate) tree: Option<SessionTreeCost>,
}

/// A root session's part in its tree's usage, and what drove the tree's cost.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct SessionTreeCost {
    /// The root's own estimated cost in the range, per billing kind.
    pub(crate) own_cost_estimated_nano_usd: CostByBillingKind,
    /// The sessions below the root that made a model call in the range.
    pub(crate) child_session_count: u64,
    /// The root's own compactions, over its whole life.
    pub(crate) compaction_count: u64,
    /// The largest input one of the root's own calls sent, in tokens; null without a call or
    /// before its facts are stored.
    #[schema(required = true)]
    pub(crate) context_peak_tokens: Option<u64>,
    /// That call's model's context window, in tokens; null when unknown.
    #[schema(required = true)]
    pub(crate) context_window_tokens: Option<u64>,
    /// An upper bound on what rebuilding the prompt cache cost the tree in the range: the whole
    /// cache-write cost of its Claude Code calls after an idle gap past the cache's lifetime
    /// (`usage.cache_rebuild_cost`), per billing kind.
    pub(crate) cache_rebuild_nano_usd: CostByBillingKind,
}

/// The costliest sessions of a range.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct CostliestSessions {
    /// The sessions, costliest first by `rank_by`.
    pub(crate) items: Vec<SessionCost>,
}

/// Lists the sessions with the highest estimated cost over `[from, to)` by `rank_by`, the total at
/// API prices, money spent or plan value, or with `tree=true` the root sessions whose trees cost the most in it, wherever
/// the root started.
#[utoipa::path(
    get,
    path = "/api/v0/usage/sessions",
    tag = "usage-cost",
    params(RangeParams, CostliestSessionsParams),
    responses(
        (status = 200, description = "The costliest sessions", body = CostliestSessions),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn costliest_sessions(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(params): Params<CostliestSessionsParams>,
    range: ListRange,
) -> Result<Json<CostliestSessions>, Problem> {
    let mut sessions = ranked_sessions(&app, caller, params, range).await?;
    let names = sessions
        .items
        .iter()
        .map(|session| (session.session_id.as_str(), session.title.as_deref()));
    let prompts = first_prompt_lines(&app, caller, ReaderPool::Shared, names).await?;
    for session in &mut sessions.items {
        session.first_prompt = prompts.get(&session.session_id).cloned();
    }
    Ok(Json(sessions))
}

/// Ranks the sessions `params` asks for over `range`, with no message text, so no first prompts.
pub(crate) async fn ranked_sessions(
    app: &App,
    caller: Caller,
    CostliestSessionsParams {
        limit,
        rank_by,
        tree,
    }: CostliestSessionsParams,
    ListRange(range): ListRange,
) -> Result<CostliestSessions, Problem> {
    let limit = limit.map_or(8, CostliestLimit::get);
    app.reader_tenant(caller).await?;
    let clickhouse = &app.stores.clickhouse;
    let items = if tree {
        clickhouse
            .fetch(&usage_cost::costliest_trees(range, limit, rank_by.into()))
            .await
            .map_err(Problem::internal)?
            .into_iter()
            .map(tree_cost)
            .collect()
    } else {
        clickhouse
            .fetch(&usage_cost::costliest_sessions(
                range,
                limit,
                rank_by.into(),
            ))
            .await
            .map_err(Problem::internal)?
            .into_iter()
            .map(SessionCost::from)
            .collect()
    };
    Ok(CostliestSessions { items })
}

/// A session's row, ranked on its own, with no tree.
impl From<SessionCostRow> for SessionCost {
    fn from(row: SessionCostRow) -> Self {
        let SessionCostRow {
            session_id,
            harness,
            title,
            cwd,
            model,
            turn_count,
            llm_call_count,
            token_count,
            new_token_count,
            included_nano_usd,
            overflow_nano_usd,
            metered_nano_usd,
            unknown_nano_usd,
            unpriced_line_count,
        } = row;
        Self {
            session_id,
            harness,
            title,
            first_prompt: None,
            cwd,
            model,
            turn_count,
            llm_call_count,
            token_count,
            new_token_count,
            cost_estimated_nano_usd: CostByBillingKind::new(
                included_nano_usd,
                overflow_nano_usd,
                metered_nano_usd,
                unknown_nano_usd,
            ),
            unpriced_line_count,
            tree: None,
        }
    }
}

/// A root session's row, its figures its tree's, with the root's part in the tree.
fn tree_cost(row: TreeCostRow) -> SessionCost {
    let TreeCostRow {
        session_id,
        harness,
        title,
        cwd,
        model,
        turn_count,
        llm_call_count,
        token_count,
        new_token_count,
        included_nano_usd,
        overflow_nano_usd,
        metered_nano_usd,
        unknown_nano_usd,
        unpriced_line_count,
        own_included_nano_usd,
        own_overflow_nano_usd,
        own_metered_nano_usd,
        own_unknown_nano_usd,
        child_session_count,
        compaction_count,
        context_peak_tokens,
        context_window_tokens,
        cache_rebuild_included_nano_usd,
        cache_rebuild_overflow_nano_usd,
        cache_rebuild_metered_nano_usd,
        cache_rebuild_unknown_nano_usd,
    } = row;
    let tree = SessionTreeCost {
        own_cost_estimated_nano_usd: CostByBillingKind::new(
            own_included_nano_usd,
            own_overflow_nano_usd,
            own_metered_nano_usd,
            own_unknown_nano_usd,
        ),
        child_session_count,
        compaction_count,
        context_peak_tokens,
        context_window_tokens,
        cache_rebuild_nano_usd: CostByBillingKind::new(
            cache_rebuild_included_nano_usd,
            cache_rebuild_overflow_nano_usd,
            cache_rebuild_metered_nano_usd,
            cache_rebuild_unknown_nano_usd,
        ),
    };
    let shared = SessionCostRow {
        session_id,
        harness,
        title,
        cwd,
        model,
        turn_count,
        llm_call_count,
        token_count,
        new_token_count,
        included_nano_usd,
        overflow_nano_usd,
        metered_nano_usd,
        unknown_nano_usd,
        unpriced_line_count,
    };
    SessionCost {
        tree: Some(tree),
        ..SessionCost::from(shared)
    }
}

/// What the work costs group calls by: their `repository`, their `branch` in its repository, or
/// the `pull_request` their branch led to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkGroupBy {
    /// The repository of the call's root session.
    Repository,
    /// The branch the root session was on at the call.
    Branch,
    /// The pull request that branch led to.
    PullRequest,
}

impl From<WorkGroupBy> for usage_cost::WorkGrouping {
    fn from(group_by: WorkGroupBy) -> Self {
        match group_by {
            WorkGroupBy::Repository => Self::Repository,
            WorkGroupBy::Branch => Self::Branch,
            WorkGroupBy::PullRequest => Self::PullRequest,
        }
    }
}

/// What the work costs group by, how many groups to return and what ranks them.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct WorkCostsParams {
    /// What each group holds the calls of.
    #[param(inline)]
    pub(crate) group_by: WorkGroupBy,
    /// Only the calls of this repository, a project identity such as a group's `repository`, in
    /// any case; every call when absent.
    pub(crate) repository: Option<String>,
    /// The most groups to return, 1 to 100; 10 when absent.
    #[param(value_type = Option<u32>, minimum = 1, maximum = 100)]
    pub(crate) limit: Option<CostliestLimit>,
    /// What ranks the groups; `total` when absent. Groups equal in it rank by money spent, plan
    /// value and billing unknown, in that order, past its own kinds.
    #[serde(default)]
    #[param(required = false, inline)]
    pub(crate) rank_by: SpendBasis,
}

/// A pull request, as the sessions that linked it name it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct WorkPullRequest {
    /// Its page, as its first link spelled it.
    pub(crate) url: String,
    /// Its number in its repository.
    pub(crate) number: u64,
    /// The newest title among the links it counts by, those from a root in its own repository;
    /// null when none named one.
    #[schema(required = true)]
    pub(crate) title: Option<String>,
}

/// What one group of work holds the calls of, by the request's `group_by`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum WorkGroup {
    /// A repository's calls, on every branch.
    Repository {
        /// The repository, as `host/owner/name` in lowercase; null for calls whose session names
        /// no network remote.
        #[schema(required = true)]
        repository: Option<String>,
    },
    /// One branch's calls, in its repository.
    Branch {
        /// The repository, as a repository group names it.
        #[schema(required = true)]
        repository: Option<String>,
        /// The branch; null for calls on no known branch.
        #[schema(required = true)]
        branch: Option<String>,
    },
    /// One pull request's calls: those on its branch that led to it.
    PullRequest {
        /// Its repository, as a repository group names it.
        repository: String,
        /// The branch it came from.
        branch: String,
        /// The pull request.
        pull_request: WorkPullRequest,
    },
    /// The calls that led to no pull request, when grouped by pull request.
    NoPullRequest,
}

/// The estimated cost of one group's calls over the range. The groups of one `group_by` don't
/// overlap: each call counts in one, and a null key, or `no_pull_request`, holds the calls that
/// have none.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct WorkCost {
    /// What the group holds the calls of.
    #[serde(flatten)]
    pub(crate) group: WorkGroup,
    /// The root sessions with a model call in the group in the range; a session that changed
    /// branch counts in each branch's group.
    pub(crate) session_count: u64,
    /// The group's estimated cost, per billing kind.
    pub(crate) cost_estimated_nano_usd: CostByBillingKind,
    /// Lines excluded from the estimate because all counts or a required rate are missing.
    pub(crate) unpriced_line_count: u64,
}

/// The costliest groups of a range's work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct WorkCosts {
    /// The groups, costliest first by `rank_by`.
    pub(crate) items: Vec<WorkCost>,
    /// Whether the range holds more groups than the list.
    pub(crate) is_truncated: bool,
}

/// Lists the repositories, branches or pull requests whose model calls over `[from, to)` cost the
/// most by `rank_by`. A subagent's calls count under its root session; a call counts under the
/// root's repository, the branch the root was on at the call, and the first pull request that
/// branch led to at or after the call, else the branch's newest.
#[utoipa::path(
    get,
    path = "/api/v0/usage/work",
    tag = "usage-cost",
    params(RangeParams, WorkCostsParams),
    responses(
        (status = 200, description = "The costliest groups", body = WorkCosts),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn work_costs(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(WorkCostsParams {
        group_by,
        repository,
        limit,
        rank_by,
    }): Params<WorkCostsParams>,
    ListRange(range): ListRange,
) -> Result<Json<WorkCosts>, Problem> {
    let limit = limit.map_or(10, CostliestLimit::get);
    app.reader_tenant(caller).await?;
    let grouping = group_by.into();
    // One past the limit, to tell whether the list was cut.
    let mut items = app
        .stores
        .clickhouse
        .fetch(&usage_cost::work_costs(
            range,
            grouping,
            repository.as_deref(),
            rank_by.into(),
            limit + 1,
        ))
        .await
        .map_err(Problem::internal)?
        .into_iter()
        .map(|row| WorkCost::new(grouping, row))
        .collect::<Result<Vec<_>, _>>()
        .map_err(Problem::internal)?;
    let is_truncated = next_page(&mut items, limit).is_some();
    Ok(Json(WorkCosts {
        items,
        is_truncated,
    }))
}

/// A pull request group of the work costs without the repository, branch or number that the
/// query reads with every pull request's URL.
#[derive(Debug, Error)]
#[error("the work costs' pull request {url} lacks its repository, branch or number")]
pub(crate) struct IncompletePullRequestError {
    url: String,
}

impl WorkCost {
    /// The group `row` reads, under `grouping`.
    fn new(grouping: WorkGrouping, row: WorkCostRow) -> Result<Self, IncompletePullRequestError> {
        let WorkCostRow {
            repository,
            branch,
            pull_request_url,
            pull_request_number,
            pull_request_title,
            session_count,
            included_nano_usd,
            overflow_nano_usd,
            metered_nano_usd,
            unknown_nano_usd,
            unpriced_line_count,
        } = row;
        let group = match (grouping, pull_request_url) {
            (WorkGrouping::Repository, _) => WorkGroup::Repository { repository },
            (WorkGrouping::Branch, _) => WorkGroup::Branch { repository, branch },
            (WorkGrouping::PullRequest, None) => WorkGroup::NoPullRequest,
            (WorkGrouping::PullRequest, Some(url)) => {
                let (Some(repository), Some(branch), Some(number)) =
                    (repository, branch, pull_request_number)
                else {
                    return Err(IncompletePullRequestError { url });
                };
                WorkGroup::PullRequest {
                    repository,
                    branch,
                    pull_request: WorkPullRequest {
                        url,
                        number,
                        title: pull_request_title,
                    },
                }
            }
        };
        Ok(Self {
            group,
            session_count,
            cost_estimated_nano_usd: CostByBillingKind::new(
                included_nano_usd,
                overflow_nano_usd,
                metered_nano_usd,
                unknown_nano_usd,
            ),
            unpriced_line_count,
        })
    }
}

/// The query of `GET /api/v0/usage/figures`, beside its range ([`RangeParams`]).
#[derive(Clone, Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct UsageFiguresParams {
    /// The compared range's start, RFC 3339 with an offset; included. Given with `compared_to`,
    /// or neither when the page compares nothing.
    compared_from: Option<DateTime<FixedOffset>>,
    /// The compared range's end, RFC 3339 with an offset; excluded.
    compared_to: Option<DateTime<FixedOffset>>,
    /// The span of each point, as `GET /api/v0/metrics/{metric_id}` takes it (`15m`, `1h`,
    /// `1d`, `1w`), cutting neither range into more than 2,000 buckets.
    #[param(pattern = "^[0-9]+[mhdw]$")]
    bucket: String,
    /// The IANA time zone whose calendar cuts the buckets: one of the install's, which
    /// `GET /api/v0/metrics` lists, and the list's first when absent.
    time_zone: Option<String>,
}

/// The Usage page's headline figures, each answered as `GET /api/v0/metrics/{metric_id}`
/// answers its metric with every dimension kept, every series on one page.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct UsageFigures {
    /// One per figure, in the page's order: `usage.cost_estimated`, `scry.tokens`,
    /// `usage.calls`, `usage.sessions` and `usage.cache_read_share`; then `usage.unpriced_tokens`,
    /// the tokens by model that the first leaves out, which has no series when it leaves out none.
    figures: Vec<UsageFigure>,
    /// When the tenant's earliest stored call line happened, so a figure with nothing in the
    /// compared range can say whether scry held anything then; null when neither range holds a
    /// call.
    #[schema(required = true)]
    first_line_at: Option<DateTime<Utc>>,
}

/// One headline figure's answers.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct UsageFigure {
    /// The id of the figure's metric.
    metric: String,
    /// Its answers over the range.
    current: UsageFigurePeriod,
    /// Its answers over the compared range; null when the page compares nothing.
    #[schema(required = true)]
    compared: Option<UsageFigurePeriod>,
}

/// One headline figure's answers over one range.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct UsageFigurePeriod {
    /// Its total per series over the range, as the metric route answers without `bucket`.
    total: MetricResponse,
    /// Its series over the range, by `bucket`.
    buckets: MetricResponse,
    /// Its totals over the range, as the metric route answers without `bucket` and with
    /// `group_by` naming only the metric's required dimensions, which `dimensions` lists: one
    /// series per value of those, and none over a range with no calls.
    headline: MetricResponse,
    /// For a figure whose value doesn't add (`usage.calls`, `usage.sessions` and
    /// `usage.cache_read_share`), its answers keeping fewer dimensions, which no sum of its
    /// every-dimension series gives; null for a figure whose value adds, whose `buckets` and
    /// `total` regroup into them.
    #[schema(required = true)]
    groupings: Option<UsageFigureGroupings>,
}

/// A figure's answers over one range keeping fewer dimensions, each as the metric route answers
/// with `group_by` naming them.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct UsageFigureGroupings {
    /// Its series keeping only the metric's required dimensions: its line over every call. Its
    /// totals over the range, keeping the same dimensions, are the period's `headline`.
    overall: MetricResponse,
    /// Its totals and series per harness, beside the required dimensions.
    harness: UsageFigureGrouping,
    /// Its totals and series per model, beside the required dimensions.
    model: UsageFigureGrouping,
}

/// A figure's totals and series over one range keeping the same dimensions.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct UsageFigureGrouping {
    /// Its total per series over the range.
    total: MetricResponse,
    /// Its series over the range, by `bucket`.
    buckets: MetricResponse,
}

impl UsageFigurePeriod {
    /// The metric route's answers of the metric `def` from `period`'s rows.
    fn new(def: &MetricDef, period: usage_cost::PeriodAnswer) -> Self {
        let response = |answer: usage_cost::QueryAnswer| {
            let page = MetricPage {
                rows: answer.rows,
                next: None,
            };
            MetricResponse::new(def, &answer.query, page)
        };
        let grouping = |usage_cost::GroupedAnswer { total, buckets }| UsageFigureGrouping {
            total: response(total),
            buckets: response(buckets),
        };
        let usage_cost::PeriodAnswer {
            total,
            buckets,
            headline,
            groupings,
        } = period;
        Self {
            total: response(total),
            buckets: response(buckets),
            headline: response(headline),
            groupings: groupings.map(
                |usage_cost::Groupings {
                     overall,
                     harness,
                     model,
                 }| UsageFigureGroupings {
                    overall: response(overall),
                    harness: grouping(harness),
                    model: grouping(model),
                },
            ),
        }
    }
}

/// The parameters that bound the compared range.
const COMPARED_RANGE: RangeNames = RangeNames {
    from: "compared_from",
    to: "compared_to",
};

/// The problem a figures query refused answers with, naming the parameters of the range at fault.
fn figures_problem(err: &usage_cost::CompileFiguresError) -> Problem {
    let usage_cost::CompileFiguresError {
        period,
        shape,
        source,
    } = err;
    let range = match period {
        usage_cost::Period::Current => RangeNames::RANGE,
        usage_cost::Period::Compared => COMPARED_RANGE,
    };
    metrics::compile_problem(source, shape, Interface::Api, range)
}

/// Reads the figures `query` asks for, in one statement.
async fn read_figures(
    app: &App,
    caller: Caller,
    query: &usage_cost::FiguresQuery,
) -> Result<usage_cost::FiguresAnswer, Problem> {
    let compiled = query.compile().map_err(|err| figures_problem(&err))?;
    app.reader_tenant(caller).await?;
    let rows = app
        .stores
        .clickhouse
        .fetch(&compiled.query)
        .await
        .map_err(Problem::internal)?;
    Ok(compiled.answer(rows))
}

/// What the calls of one day on one model through one harness used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DayUsage {
    /// The start of the day in the zone asked for.
    pub(crate) day: DateTime<Utc>,
    /// The harness, such as `claude-code`; empty when unknown.
    pub(crate) harness: String,
    /// The model; empty when unknown.
    pub(crate) model: String,
    /// Its calls; one whose iterations ran on two models counts under each.
    pub(crate) call_count: u64,
    /// Those with an estimated cost.
    priced_call_count: u64,
    /// Its tokens, by bucket.
    pub(crate) tokens: TokenCounts,
    /// Its estimated cost, per billing kind.
    pub(crate) cost_estimated_nano_usd: CostByBillingKind,
}

impl DayUsage {
    /// Its calls without an estimated cost, such as those on a model without a known price.
    pub(crate) const fn unpriced_call_count(&self) -> u64 {
        self.call_count.saturating_sub(self.priced_call_count)
    }
}

/// The usage of a range by day, harness and model, with the range's distinct counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DailyUsage {
    /// One row per day, harness and model with a call, in that order.
    pub(crate) rows: Vec<DayUsage>,
    /// The range's model calls, each once.
    pub(crate) call_count: u64,
    /// The sessions that made them.
    pub(crate) session_count: u64,
}

/// Reads `range`'s usage by harness, model and day of `time_zone` from the figures the Usage page
/// shows, so the two add up to the same totals.
pub(crate) async fn daily_usage(
    app: &App,
    caller: Caller,
    range: TimeRange,
    time_zone: &TimeZone,
) -> Result<DailyUsage, Problem> {
    let parts = day_ranges(app, caller, range).await?;
    let read = async |range, days: NonZeroU32| {
        let query = usage_cost::FiguresQuery {
            range,
            compared: None,
            bucket: CalendarBucket::new(days, BucketUnit::Day).map_err(Problem::internal)?,
            time_zone: time_zone.clone(),
        };
        Ok::<_, Problem>(read_figures(app, caller, &query).await?.figures)
    };
    let mut days = UsageByDay::new();
    let mut counts = DistinctCounts::default();
    for &part in &parts {
        let figures = read(part, NonZeroU32::MIN).await?;
        add_days(&mut days, &figures);
        counts = DistinctCounts::new(&figures);
    }
    // A session can call in two parts, so the counts of several are of the whole of them.
    if let [first, .., last] = parts.as_slice() {
        let whole = TimeRange::new(first.start(), last.end())?;
        let bucket = NonZeroU32::new(u32::try_from(parts.len()).unwrap_or(u32::MAX));
        counts = DistinctCounts::new(&read(whole, bucket.unwrap_or(NonZeroU32::MIN)).await?);
    }
    let DistinctCounts {
        call_count,
        session_count,
    } = counts;
    Ok(DailyUsage {
        rows: days.into_values().collect(),
        call_count,
        session_count,
    })
}

/// The ranges that cover the calls of `range`, in order, each of no more days than one series
/// answers: `range` itself unless it is longer, else the parts of it that the stored calls span.
async fn day_ranges(
    app: &App,
    caller: Caller,
    range: TimeRange,
) -> Result<Vec<TimeRange>, Problem> {
    // A series counts three buckets more than its range's days: partial ones at its ends, and one
    // for a daylight-saving change.
    let part = TimeDelta::days(i64::from(BUCKETS_MAX) - 3);
    if range.end() - range.start() <= part {
        return Ok(vec![range]);
    }
    app.reader_tenant(caller).await?;
    let span = app.stores.clickhouse.fetch(&usage_cost::call_span()).await;
    let span = span.map_err(Problem::internal)?;
    let Some(&CallSpanRow {
        first_at: Some(first),
        last_at: Some(last),
    }) = span.first()
    else {
        return Ok(Vec::new());
    };
    let end = range.end().min(last + TimeDelta::seconds(1));
    let mut start = range.start().max(first);
    let mut parts = Vec::new();
    while start < end {
        let part_end = end.min(start + part);
        parts.push(TimeRange::new(start, part_end)?);
        start = part_end;
    }
    Ok(parts)
}

/// Usage by the start of its day, its harness and its model.
type UsageByDay = BTreeMap<(DateTime<Utc>, String, String), DayUsage>;

/// The counts that no sum over days or models gives.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DistinctCounts {
    call_count: u64,
    session_count: u64,
}

impl DistinctCounts {
    fn new(figures: &[usage_cost::FigureAnswer]) -> Self {
        let count = |figure: Figure| {
            let answer = figures.iter().find(|answer| answer.figure == figure);
            let rows = answer.map_or(&[][..], |answer| &answer.current.headline.rows);
            rows.iter().map(first_value).sum()
        };
        Self {
            call_count: count(Figure::Calls),
            session_count: count(Figure::Sessions),
        }
    }
}

/// Adds the calls, tokens and cost of `figures`, series of days, to `days`.
fn add_days(days: &mut UsageByDay, figures: &[usage_cost::FigureAnswer]) {
    for usage_cost::FigureAnswer {
        figure, current, ..
    } in figures
    {
        if matches!(
            figure,
            Figure::Sessions | Figure::CacheHit | Figure::Unpriced
        ) {
            continue;
        }
        let def = figure.def();
        let position = |name: &str| def.dimensions.iter().position(|d| d.name.as_str() == name);
        let (harness, model) = (position("harness"), position("model"));
        let (billing, bucket) = (position("billing_kind"), position("kind"));
        for row in &current.buckets.rows {
            // A series answers every bucket, those without a call too.
            if row.samples == 0 {
                continue;
            }
            let value = first_value(row);
            let text = |at: Option<usize>| {
                at.and_then(|at| row.dimensions.get(at)?.clone())
                    .unwrap_or_default()
            };
            let key = (row.start, text(harness), text(model));
            let usage = days.entry(key.clone()).or_insert_with(|| DayUsage {
                day: key.0,
                harness: key.1,
                model: key.2,
                call_count: 0,
                priced_call_count: 0,
                tokens: TokenCounts::default(),
                cost_estimated_nano_usd: CostByBillingKind::new(0, 0, 0, 0),
            });
            match figure {
                Figure::Calls => usage.call_count += value,
                Figure::Spend => {
                    usage.priced_call_count += row.samples;
                    *usage
                        .cost_estimated_nano_usd
                        .kind_mut(text(billing).as_str()) += value;
                }
                Figure::Tokens => {
                    if let Some(count) = usage.tokens.bucket_mut(text(bucket).as_str()) {
                        *count += value;
                    }
                }
                Figure::Sessions | Figure::CacheHit | Figure::Unpriced => {}
            }
        }
    }
}

/// A figure row's value, a count or nano-dollars; 0 when it has none.
fn first_value(row: &MetricRow) -> u64 {
    let value = row.values.first().copied().flatten().unwrap_or_default();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "counts and sums of unsigned integers, exact below 2^53"
    )]
    let whole = value.round() as u64;
    whole
}

/// Answers the Usage page's headline figures over `[from, to)`, and over
/// `[compared_from, compared_to)` when given, in one read of their priced lines.
#[utoipa::path(
    get,
    path = "/api/v0/usage/figures",
    tag = "usage-cost",
    params(RangeParams, UsageFiguresParams),
    responses(
        (status = 200, description = "The figures", body = UsageFigures),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn usage_figures(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(params): Params<UsageFiguresParams>,
    ListRange(range): ListRange,
) -> Result<Json<UsageFigures>, Problem> {
    let UsageFiguresParams {
        compared_from,
        compared_to,
        bucket,
        time_zone,
    } = params;
    let compared = match (compared_from, compared_to) {
        (Some(from), Some(to)) => Some(
            TimeRange::new(from.to_utc(), to.to_utc())
                .map_err(|err| COMPARED_RANGE.invalid(&err))?,
        ),
        (None, None) => None,
        _ => {
            return Err(Problem::detailed(
                ProblemKind::InvalidRequest,
                "`compared_from` and `compared_to` come together".to_owned(),
            ));
        }
    };
    let bucket = metrics::parse_bucket(&bucket)?;
    let time_zone = metrics::time_zone_or_first(&app.time_zones, time_zone.as_deref())?;
    let query = usage_cost::FiguresQuery {
        range,
        compared,
        bucket,
        time_zone,
    };
    let usage_cost::FiguresAnswer {
        figures,
        first_line_at,
    } = read_figures(&app, caller, &query).await?;
    let figures = figures
        .into_iter()
        .map(|answer| {
            let usage_cost::FigureAnswer {
                figure,
                current,
                compared,
            } = answer;
            let def = figure.def();
            UsageFigure {
                metric: def.id.to_string(),
                current: UsageFigurePeriod::new(&def, current),
                compared: compared.map(|period| UsageFigurePeriod::new(&def, period)),
            }
        })
        .collect();
    Ok(Json(UsageFigures {
        figures,
        first_line_at,
    }))
}

#[cfg(test)]
mod tests {
    use scry_query::TokenBucket;

    use super::*;

    #[test]
    fn each_basis_name_is_the_one_rank_by_reads() {
        for rank_by in [SpendBasis::Total, SpendBasis::Spent, SpendBasis::PlanValue] {
            assert_eq!(
                serde_json::from_value::<SpendBasis>(serde_json::json!(rank_by.as_str()))
                    .expect("a rank_by"),
                rank_by
            );
        }
    }

    #[test]
    fn a_tree_row_sends_each_figure_in_its_own_place() {
        let row = TreeCostRow {
            session_id: "s".to_owned(),
            harness: "claude-code".to_owned(),
            title: Some("t".to_owned()),
            cwd: Some("/work".to_owned()),
            model: "m".to_owned(),
            turn_count: 1,
            llm_call_count: 2,
            token_count: 3,
            new_token_count: 4,
            included_nano_usd: 5,
            overflow_nano_usd: 6,
            metered_nano_usd: 7,
            unknown_nano_usd: 8,
            unpriced_line_count: 9,
            own_included_nano_usd: 10,
            own_overflow_nano_usd: 11,
            own_metered_nano_usd: 12,
            own_unknown_nano_usd: 13,
            child_session_count: 14,
            compaction_count: 15,
            context_peak_tokens: Some(16),
            context_window_tokens: Some(17),
            cache_rebuild_included_nano_usd: 18,
            cache_rebuild_overflow_nano_usd: 19,
            cache_rebuild_metered_nano_usd: 20,
            cache_rebuild_unknown_nano_usd: 21,
        };
        let kinds = |included| {
            serde_json::json!({
                "included": included,
                "overflow": included + 1,
                "metered": included + 2,
                "unknown": included + 3,
            })
        };
        assert_eq!(
            serde_json::to_value(tree_cost(row)).expect("serializes"),
            serde_json::json!({
                "session_id": "s",
                "harness": "claude-code",
                "title": "t",
                "first_prompt": null,
                "cwd": "/work",
                "model": "m",
                "turn_count": 1,
                "llm_call_count": 2,
                "token_count": 3,
                "new_token_count": 4,
                "cost_estimated_nano_usd": kinds(5),
                "unpriced_line_count": 9,
                "tree": {
                    "own_cost_estimated_nano_usd": kinds(10),
                    "child_session_count": 14,
                    "compaction_count": 15,
                    "context_peak_tokens": 16,
                    "context_window_tokens": 17,
                    "cache_rebuild_nano_usd": kinds(18),
                },
            })
        );
    }

    #[test]
    fn a_price_is_one_stored_row_with_an_exact_price() {
        let price = Price {
            id: usage_cost::PriceId::from_uuid(Uuid::from_u128(7)),
            model: "m".to_owned(),
            bucket: PriceBucket::CacheWrite5m,
            speed: PriceSpeed::Fast,
            service_tier: String::new(),
            region: String::new(),
            prompt_tier: PromptTier::Base,
            effective_from: NaiveDate::from_ymd_opt(2026, 1, 2).expect("a valid day"),
            nano_usd_per_mtok: 3_750_000_000,
            origin: Origin::Seed,
        };
        assert_eq!(
            serde_json::to_string(&price).expect("serializes"),
            r#"{"id":"00000000-0000-0000-0000-000000000007","model":"m","bucket":"cache_write_5m","speed":"fast","service_tier":"","region":"","prompt_tier":"base","effective_from":"2026-01-02","nano_usd_per_mtok":3750000000,"origin":"seed"}"#
        );
    }

    #[test]
    fn a_new_price_takes_one_buckets_whole_nano_dollars() {
        let parse = |json: &str| serde_json::from_str::<NewPrice>(json);
        let body = |price: &str| {
            format!(
                r#"{{"model":"m","bucket":"output","speed":"standard","service_tier":"","region":"","prompt_tier":"base","effective_from":null,"nano_usd_per_mtok":{price}}}"#
            )
        };
        assert_eq!(
            parse(&body("15000000000"))
                .expect("parses")
                .nano_usd_per_mtok,
            15_000_000_000
        );
        assert!(parse(&body("15.5")).is_err(), "a fraction of a nano-dollar");
        assert!(parse(&body("-1")).is_err(), "a negative price");
        assert!(
            parse(r#"{"model":"m","maps_to":"n"}"#).is_err(),
            "a mapping is a model alias"
        );
    }

    #[test]
    fn each_bucket_speed_tier_and_identity_kind_is_named_as_it_is_stored() {
        fn wire(value: impl Serialize) -> serde_json::Value {
            serde_json::to_value(value).expect("serializes")
        }
        for bucket in TokenBucket::ALL {
            assert_eq!(wire(PriceBucket::from(bucket)), bucket.as_str());
            assert_eq!(TokenBucket::from(PriceBucket::from(bucket)), bucket);
        }
        for speed in [
            scry_query::PriceSpeed::Standard,
            scry_query::PriceSpeed::Fast,
            scry_query::PriceSpeed::Ultrafast,
        ] {
            assert_eq!(wire(PriceSpeed::from(speed)), speed.as_str());
            assert_eq!(scry_query::PriceSpeed::from(PriceSpeed::from(speed)), speed);
        }
        for tier in [scry_query::PromptTier::Base, scry_query::PromptTier::Long] {
            assert_eq!(wire(PromptTier::from(tier)), tier.as_str());
            assert_eq!(scry_query::PromptTier::from(PromptTier::from(tier)), tier);
        }
        for &kind in scry_schema::IdentityKind::ALL {
            assert_eq!(wire(IdentityKind::from(kind)), kind.as_str());
        }
        assert_eq!(
            [usage_cost::Origin::Seed, usage_cost::Origin::User].map(|o| wire(Origin::from(o))),
            ["seed", "user"]
        );
    }

    #[test]
    fn a_page_past_its_limit_hands_on_the_next_rows_id_and_a_short_page_none() {
        let page = UuidPage {
            from: None,
            limit: 2,
        };
        let split = |ids: &[u128]| {
            let rows: Vec<Uuid> = ids.iter().copied().map(Uuid::from_u128).collect();
            page.split(rows, |id| *id)
        };
        assert_eq!(
            split(&[9, 7, 4]),
            PageRows {
                rows: vec![Uuid::from_u128(9), Uuid::from_u128(7)],
                next_page_token: Some(Uuid::from_u128(4).to_string()),
            }
        );
        assert_eq!(
            split(&[9, 7]),
            PageRows {
                rows: vec![Uuid::from_u128(9), Uuid::from_u128(7)],
                next_page_token: None,
            }
        );
        assert_eq!(page.fetch_limit(), 3);
    }

    #[test]
    fn a_page_token_is_a_row_id() {
        let page = |token: &str| PageParams {
            page_token: Some(token.to_owned()),
            limit: None,
        };
        let id = Uuid::from_u128(7);
        assert_eq!(
            UuidPage::parse(&page(&id.to_string()))
                .ok()
                .map(|page| page.from),
            Some(Some(id))
        );
        for refused in ["7", "-1", "x", ""] {
            assert!(UuidPage::parse(&page(refused)).is_err(), "{refused}");
        }
    }
}
