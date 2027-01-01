//! Reads and writes of the price history and the model mappings, as the server's handlers run
//! them.

use std::fmt;

use chrono::NaiveDate;
use scry_count::{PriceSpeed, PromptTier, TokenBucket};
use scry_query::{CompiledQuery, Param, ParamValue};
use scry_schema::ModelId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A `prices` row's id, a `UUIDv7`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PriceId(Uuid);

impl PriceId {
    /// Wraps a price row's UUID, such as the one a list page's token names.
    pub const fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }
}

impl fmt::Display for PriceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A `model_aliases` row's id, a `UUIDv7`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModelAliasId(Uuid);

impl ModelAliasId {
    /// Wraps a model mapping row's UUID, such as the one a list page's token names.
    pub const fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }
}

impl fmt::Display for ModelAliasId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Where a price or alias row came from, as `origin` stores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// The price catalog built into scry.
    Seed,
    /// A person's custom price or mapping.
    User,
}

/// One stored `prices` row.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriceRow {
    /// The row's id.
    pub price_id: PriceId,
    /// The model id it prices.
    pub model: String,
    /// The token bucket.
    pub bucket: TokenBucket,
    /// The provider's service tier; empty for none.
    pub service_tier: String,
    /// The speed.
    pub speed: PriceSpeed,
    /// The provider's region; empty for none.
    pub region: String,
    /// Which of the model's rates it is.
    pub prompt_tier: PromptTier,
    /// The first UTC day it applies to.
    pub effective_from: NaiveDate,
    /// Billionths of a US dollar per million tokens.
    pub nano_usd_per_mtok: u64,
    /// Where it came from.
    pub origin: Origin,
}

/// One stored `model_aliases` row.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelAliasRow {
    /// The row's id.
    pub alias_id: ModelAliasId,
    /// The model id it maps.
    pub alias: String,
    /// The model whose prices it takes.
    pub model: String,
    /// The first UTC day it applies to.
    pub effective_from: NaiveDate,
    /// Where it came from.
    pub origin: Origin,
}

/// A new price row's key and price, which a person adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPrice {
    /// The model id to price.
    pub model: ModelId,
    /// The token bucket.
    pub bucket: TokenBucket,
    /// The provider's service tier; empty for none.
    pub service_tier: String,
    /// The speed.
    pub speed: PriceSpeed,
    /// The provider's region; empty for none.
    pub region: String,
    /// Which of the model's rates it is.
    pub prompt_tier: PromptTier,
    /// The first UTC day it applies to.
    pub effective_from: NaiveDate,
    /// Billionths of a US dollar per million tokens.
    pub nano_usd_per_mtok: u64,
}

const PRICE_COLUMNS: &str = "price_id, model, bucket, service_tier, speed, region, prompt_tier, \
    effective_from, nano_usd_per_mtok, origin";

/// Up to `limit` price rows, newest first, from the row `from` on when given.
pub fn list_prices(from: Option<PriceId>, limit: u32) -> CompiledQuery<PriceRow> {
    CompiledQuery::new(
        format!(
            "SELECT {PRICE_COLUMNS} FROM prices WHERE {FROM_ID} ORDER BY price_id DESC LIMIT $2",
            FROM_ID = from_id_sql("price_id"),
        ),
        page_params(from, limit),
    )
}

/// The condition that a row's `id_column` is the page's first id, `$1`, or older; an empty `$1`
/// starts at the newest row.
fn from_id_sql(id_column: &str) -> String {
    format!("(NULLIF($1, '') IS NULL OR {id_column} <= NULLIF($1, '')::uuid)")
}

fn page_params(from: Option<impl fmt::Display>, limit: u32) -> Vec<Param> {
    vec![
        // An empty text binds null, which a parameter list can't hold.
        Param::new(
            "from",
            ParamValue::Text(from.map_or_default(|id| id.to_string())),
        ),
        Param::new("limit", ParamValue::UInt32(limit)),
    ]
}

/// Adds `price` as a person's row and returns it.
pub fn add_price(price: NewPrice) -> CompiledQuery<PriceRow> {
    let NewPrice {
        model,
        bucket,
        service_tier,
        speed,
        region,
        prompt_tier,
        effective_from,
        nano_usd_per_mtok,
    } = price;
    CompiledQuery::new(
        format!("SELECT {PRICE_COLUMNS} FROM add_user_price($1, $2, $3, $4, $5, $6, $7::date, $8)"),
        vec![
            Param::new("model", ParamValue::Text(model.as_str().to_owned())),
            Param::new("bucket", ParamValue::Text(bucket.as_str().to_owned())),
            Param::new("service_tier", ParamValue::Text(service_tier)),
            Param::new("speed", ParamValue::Text(speed.as_str().to_owned())),
            Param::new("region", ParamValue::Text(region)),
            Param::new(
                "prompt_tier",
                ParamValue::Text(prompt_tier.as_str().to_owned()),
            ),
            Param::new(
                "effective_from",
                ParamValue::Text(effective_from.to_string()),
            ),
            Param::new("nano_usd_per_mtok", ParamValue::UInt64(nano_usd_per_mtok)),
        ],
    )
}

const ALIAS_COLUMNS: &str = "alias_id, alias, model, effective_from, origin";

/// Up to `limit` model mappings, newest first, from the row `from` on when given.
pub fn list_model_aliases(from: Option<ModelAliasId>, limit: u32) -> CompiledQuery<ModelAliasRow> {
    CompiledQuery::new(
        format!(
            "SELECT {ALIAS_COLUMNS} FROM model_aliases WHERE {FROM_ID} \
             ORDER BY alias_id DESC LIMIT $2",
            FROM_ID = from_id_sql("alias_id"),
        ),
        page_params(from, limit),
    )
}

/// Maps `alias` to `model`'s prices from `effective_from` on, as a person's row, and returns it.
pub fn add_model_alias(
    alias: &ModelId,
    model: &ModelId,
    effective_from: NaiveDate,
) -> CompiledQuery<ModelAliasRow> {
    CompiledQuery::new(
        format!("SELECT {ALIAS_COLUMNS} FROM add_user_model_alias($1, $2, $3::date)"),
        vec![
            Param::new("alias", ParamValue::Text(alias.as_str().to_owned())),
            Param::new("model", ParamValue::Text(model.as_str().to_owned())),
            Param::new(
                "effective_from",
                ParamValue::Text(effective_from.to_string()),
            ),
        ],
    )
}
