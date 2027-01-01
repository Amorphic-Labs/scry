//! The price catalog scry seeds `prices` and `models` from, and the rules that name the
//! catalog model a call's model id is priced as.
//!
//! Two sources: scry's own supplement (`prices/supplement.toml`), which holds what the snapshot
//! lacks or prices wrongly, each row citing its pricing page and the day it was read, and a
//! vendored genai-prices snapshot, of which only the Anthropic and OpenAI providers are read.
//! The supplement supplies Gemini rates and its models are tried
//! first. A model id is priced as the model a rule names, whatever provider spells it and whatever
//! day follows it, and one no rule names stays unpriced.

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use chrono::NaiveDate;
use regex::Regex;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use thiserror::Error;

/// genai-prices' `prices/data.json` at tag v0.2.1 (tag object
/// 1964e1dcefb9b2900f9ebade5efe04ad252dbdf3), byte for byte; MIT License, Copyright (c) Pydantic
/// Services Inc.; see `LICENSE-genai-prices` next to it.
const GENAI_PRICES: &str = include_str!("../prices/genai-prices.json");

/// The SHA-256 of [`GENAI_PRICES`], which a test checks, so an edit to the vendored file fails.
#[cfg(test)]
const GENAI_PRICES_SHA256: &str =
    "f41075aab069a7dc378f83b7586523f72682a6c9860b23a89ad0b57c073aec41";

const SUPPLEMENT: &str = include_str!("../prices/supplement.toml");

/// The catalog built into this binary.
pub fn price_catalog() -> &'static PriceCatalog {
    static CATALOG: LazyLock<PriceCatalog> = LazyLock::new(|| {
        PriceCatalog::parse(SUPPLEMENT, GENAI_PRICES)
            .expect("the vendored price sources parse, which a test checks")
    });
    &CATALOG
}

/// The most tokens one count of a call to `model` can hold.
///
/// It is ten times the context window the catalog gives the model, or ten million for a model
/// without one. A count past it is damage, such as a number with another's digits behind it, and
/// never usage.
pub fn call_tokens_max(model: Option<&str>) -> u64 {
    model
        .and_then(|model| price_catalog().resolve(model)?.context_window_tokens)
        .map_or(10_000_000, |window| window.saturating_mul(10))
}

/// The first day, for a price or model with no date of its own: it applies to all past usage.
pub fn epoch_day() -> NaiveDate {
    NaiveDate::from_ymd_opt(1970, 1, 1).expect("a valid day")
}

/// A token bucket, as `prices.bucket` and a priced line's columns name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub enum TokenBucket {
    /// Input tokens read from no cache.
    InputUncached,
    /// Input tokens read from the prompt cache.
    CacheRead,
    /// Input tokens written to a five-minute cache.
    CacheWrite5m,
    /// Input tokens written to a one-hour cache.
    CacheWrite1h,
    /// Output tokens.
    Output,
}

/// A name that is no [`TokenBucket`]'s.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("unknown token bucket {name}")]
pub struct ParseTokenBucketError {
    name: String,
}

impl TokenBucket {
    /// Every priceable bucket, input side first.
    pub const ALL: [Self; 5] = [
        Self::InputUncached,
        Self::CacheRead,
        Self::CacheWrite5m,
        Self::CacheWrite1h,
        Self::Output,
    ];

    /// The counts a usage rollup must include. A cache write without a
    /// reported lifetime is a count but never a price key.
    pub fn usage_columns() -> impl Iterator<Item = &'static str> {
        Self::ALL
            .into_iter()
            .map(Self::as_str)
            .chain(["cache_write_unspecified"])
    }

    /// The bucket's name in `prices.bucket`, a line's column and the `kind` dimension.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InputUncached => "input_uncached",
            Self::CacheRead => "cache_read",
            Self::CacheWrite5m => "cache_write_5m",
            Self::CacheWrite1h => "cache_write_1h",
            Self::Output => "output",
        }
    }
}

impl TryFrom<String> for TokenBucket {
    type Error = ParseTokenBucketError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        Self::ALL
            .into_iter()
            .find(|bucket| bucket.as_str() == name)
            .ok_or(ParseTokenBucketError { name })
    }
}

/// A call's speed as prices tell them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceSpeed {
    /// Standard speed.
    Standard,
    /// Claude Code fast mode, Codex `priority`.
    Fast,
    /// Codex `ultrafast`.
    Ultrafast,
}

impl PriceSpeed {
    /// The speed's name in `prices.speed`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Fast => "fast",
            Self::Ultrafast => "ultrafast",
        }
    }
}

/// Which of a model's rates a price is: its base rate, or the rate a whole request takes once
/// its prompt passes the model's long-prompt size.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptTier {
    /// The base rate.
    Base,
    /// The long-prompt rate.
    Long,
}

impl PromptTier {
    /// The tier's name in `prices.prompt_tier`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Long => "long",
        }
    }
}

/// Every catalog model in the order its rules are tried.
#[derive(Debug, PartialEq, Eq)]
pub struct PriceCatalog {
    models: Box<[CatalogModel]>,
    /// The place in `models` of the first model each name is given to.
    by_name: HashMap<Box<str>, usize>,
}

/// One model the catalog prices.
#[derive(Debug, PartialEq, Eq)]
pub struct CatalogModel {
    id: Box<str>,
    rules: Box<[MatchRule]>,
    /// Its context window in tokens, where published.
    pub context_window_tokens: Option<u64>,
    /// The prompt size above which its `long` prices apply, where it has them.
    pub long_prompt_above_tokens: Option<u64>,
    /// The first UTC day its context window and long-prompt size apply to.
    pub effective_from: NaiveDate,
    /// Its prices.
    pub prices: Box<[CatalogPrice]>,
    /// Each region priced at a multiple of its region-less prices, with that multiple in
    /// billionths.
    region_multipliers: BTreeMap<String, u64>,
}

/// One bucket's price under one key, as a `prices` row stores it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogPrice {
    /// The token bucket.
    pub bucket: TokenBucket,
    /// The speed.
    pub speed: PriceSpeed,
    /// The provider's service tier; empty for none.
    pub service_tier: Box<str>,
    /// The provider's region; empty for none.
    pub region: Box<str>,
    /// Which of the model's rates it is.
    pub prompt_tier: PromptTier,
    /// The first UTC day it applies to.
    pub effective_from: NaiveDate,
    /// Billionths of a US dollar per million tokens.
    pub nano_usd_per_mtok: u64,
}

/// What a model's price is a price of; one key holds one price on each day.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PriceKey<'a> {
    bucket: TokenBucket,
    speed: PriceSpeed,
    service_tier: &'a str,
    region: &'a str,
    prompt_tier: PromptTier,
}

impl CatalogPrice {
    /// Its bucket, speed, service tier, region and prompt tier.
    fn key(&self) -> PriceKey<'_> {
        PriceKey {
            bucket: self.bucket,
            speed: self.speed,
            service_tier: &self.service_tier,
            region: &self.region,
            prompt_tier: self.prompt_tier,
        }
    }

    /// Whether `other` has this price's key.
    fn has_key_of(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

/// A model id as its provider spells it, around the model's own name, which is the one group that
/// takes part in a match. Amazon Bedrock puts a region and `anthropic.` before the name and a
/// version after it, in an ARN or not (`us.anthropic.claude-sonnet-4-5-20250929-v1:0`), Google's
/// Vertex AI puts the day after an `@` (`claude-sonnet-4-5@20250929`, `claude-opus-4-6@default`),
/// and Claude Code marks the variant with a 1M-token context (`claude-opus-4-6[1m]`). Of what else
/// can follow a name only a day is taken off, so a variant or a newer version keeps its own.
/// The catalog prices a few fine-tuned families separately. Keep their fine-tuning marker and
/// strip the snapshot and custom suffix only for those families.
///
/// ClickHouse and the `regex` crate both read it, each taking the first branch that matches.
pub(crate) const MODEL_SPELLING: &str = concat!(
    r"^(?:(?:arn:aws[a-z-]*:bedrock:[^/]*/)?(?:[a-z]+(?:-[a-z]+)*\.)?anthropic\.(claude-.+?)",
    r"(?:-20[0-9]{2}-?(?:0[1-9]|1[0-2])-?(?:0[1-9]|[12][0-9]|3[01]))?(?:-v[0-9]+(?::[0-9]+)?)?",
    r"|(claude-[^@]+?)(?:-v[0-9]+)?@(?:20[0-9]{2}-?(?:0[1-9]|1[0-2])-?(?:0[1-9]|[12][0-9]|3[01])|default|latest)",
    r"|(ft:gpt-4o(?:-mini)?)-2024-[0-9]{2}-[0-9]{2}(?::[^:]+:[^:]*:[^:]+)?",
    r"|(ft:gpt-3\.5-turbo-)[0-9]{4}(?::[^:]+:[^:]*:[^:]+)?",
    r"|(gpt-4o-mini-2024-07-18\.ft-)[a-zA-Z0-9_-]+",
    r"|(.+?)(?:-20[0-9]{2}-?(?:0[1-9]|1[0-2])-?(?:0[1-9]|[12][0-9]|3[01]))?",
    r")(?:\[1m\])?$",
);

/// The name of the model `model_id` spells, without its provider's marks and its day
/// ([`MODEL_SPELLING`]).
fn model_name(model_id: &str) -> Cow<'_, str> {
    static SPELLING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(MODEL_SPELLING).expect("a valid pattern, which a test reads"));
    SPELLING.replace(model_id, "$1$2$3$4$5$6")
}

/// A name of a catalog model, as its source writes the rule that holds it.
///
/// genai-prices lets a `starts_with` or `contains` rule take any id around its pattern, which
/// prices a model nobody has listed yet as an older one. So scry reads every kind the same way: the
/// pattern is a name, and an id matches it when it is that name, as written or once its
/// [`MODEL_SPELLING`] is taken off.
#[derive(Debug, PartialEq, Eq)]
pub enum MatchRule {
    /// A rule written as `equals`.
    Equals(Box<str>),
    /// A rule written as `starts_with`.
    StartsWith(Box<str>),
    /// A rule written as `contains`.
    Contains(Box<str>),
}

/// A price source that doesn't parse.
#[derive(Debug, Error)]
pub enum ParsePriceCatalogError {
    /// The supplement isn't valid TOML of its shape.
    #[error("cannot parse the price supplement")]
    Supplement(#[source] toml::de::Error),
    /// The genai-prices snapshot isn't a JSON list of providers.
    #[error("cannot parse the genai-prices snapshot")]
    GenaiPrices(#[source] serde_json::Error),
    /// One model of the genai-prices snapshot isn't of the shape the catalog reads.
    #[error("cannot parse genai-prices' model {model}")]
    GenaiModel {
        /// The model's id; empty when it names none.
        model: Box<str>,
        /// What failed.
        #[source]
        source: serde_json::Error,
    },
    /// A price isn't a whole number of nano-dollars per million tokens.
    #[error("model {model} has a price that isn't whole nano-dollars: {price}")]
    Price {
        /// The model.
        model: Box<str>,
        /// The price as written.
        price: Box<str>,
    },
    /// A price is negative, not finite, or too large for `prices.nano_usd_per_mtok`.
    #[error("model {model} has a price outside the stored range: {price} USD per million tokens")]
    PriceOutOfRange {
        /// The model.
        model: Box<str>,
        /// The price, US dollars per million tokens.
        price: f64,
    },
    /// A match pattern holds a character that model ids don't, so it can't be put in SQL text
    /// unquoted.
    #[error("model {model} has a match pattern with an unexpected character: {pattern}")]
    Pattern {
        /// The model.
        model: Box<str>,
        /// The pattern.
        pattern: Box<str>,
    },
    /// A model's tiers start at different prompt sizes, which one long-prompt size can't hold.
    #[error("model {model} has tiers at more than one prompt size")]
    Tiers {
        /// The model.
        model: Box<str>,
    },
    /// A region's multiplier takes a price past `prices.nano_usd_per_mtok`'s range.
    #[error("model {model} has a region {region} multiplier that takes a price out of range")]
    RegionPriceOutOfRange {
        /// The model.
        model: Box<str>,
        /// The region.
        region: Box<str>,
    },
}

impl PriceCatalog {
    /// The catalog from the supplement's TOML and the genai-prices snapshot's JSON.
    pub fn parse(supplement: &str, genai_prices: &str) -> Result<Self, ParsePriceCatalogError> {
        let supplement: Supplement =
            toml::from_str(supplement).map_err(ParsePriceCatalogError::Supplement)?;
        let providers: Vec<GenaiProvider> =
            serde_json::from_str(genai_prices).map_err(ParsePriceCatalogError::GenaiPrices)?;
        let mut models = supplement
            .model
            .into_iter()
            .map(SupplementModel::into_catalog)
            .collect::<Result<Vec<_>, _>>()?;
        for provider in providers {
            if provider.id == GenaiProviderId::Other {
                continue;
            }
            for model in provider.models {
                let id: Box<str> = model
                    .get("id")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .into();
                let genai = serde_json::from_value::<GenaiModel>(model)
                    .map_err(|source| ParsePriceCatalogError::GenaiModel { model: id, source })?
                    .into_catalog(provider.id)?;
                match models.iter_mut().find(|own| own.id == genai.id) {
                    Some(own) => own.amend_from(genai),
                    None => models.push(genai),
                }
            }
        }
        for model in &mut models {
            model.add_region_prices()?;
        }
        // A model's own price wins over a rule, as it does in the price dictionary.
        let mut by_name: HashMap<_, _> = models
            .iter()
            .enumerate()
            .map(|(place, model)| (model.id.clone(), place))
            .collect();
        for (place, model) in models.iter().enumerate() {
            for rule in &model.rules {
                by_name.entry(rule.name().into()).or_insert(place);
            }
        }
        Ok(Self {
            models: models.into(),
            by_name,
        })
    }

    /// Every model, in the order their rules are tried: the supplement's first.
    pub fn models(&self) -> &[CatalogModel] {
        &self.models
    }

    /// The catalog model `model_id` is priced as, as `llm_usage_lines` resolves it from the seeded
    /// rules: the first a rule names by the whole id, which a dated model with prices of its own
    /// is, else the first by the name the id spells.
    pub fn resolve(&self, model_id: &str) -> Option<&CatalogModel> {
        let place = self
            .by_name
            .get(model_id)
            .or_else(|| self.by_name.get(&*model_name(model_id)))?;
        self.models.get(*place)
    }
}

impl CatalogModel {
    /// The id its prices and model rows are stored under; it holds only model-id characters.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The rules that hold its names, in the order they are tried.
    pub fn rules(&self) -> &[MatchRule] {
        &self.rules
    }

    /// Fills what this supplement entry leaves out from `genai`, genai-prices' entry of the same
    /// id: genai's rows of every key this entry doesn't price, on their own days, and its
    /// context window and long-prompt size where this entry gives none. This entry's rules
    /// stand.
    fn amend_from(&mut self, genai: Self) {
        let mut prices = std::mem::take(&mut self.prices).into_vec();
        let kept: Vec<_> = genai
            .prices
            .into_iter()
            .filter(|theirs| !prices.iter().any(|own| own.has_key_of(theirs)))
            .collect();
        prices.extend(kept);
        self.prices = prices.into();
        self.context_window_tokens = self.context_window_tokens.or(genai.context_window_tokens);
        self.long_prompt_above_tokens = self
            .long_prompt_above_tokens
            .or(genai.long_prompt_above_tokens);
    }

    /// Adds, for each of its region multipliers, the region's row for each region-less row: its
    /// price times the multiplier, to the nearest nano-dollar. A row whose price repeats its
    /// key's on the day before adds nothing, so it gets no region row either.
    fn add_region_prices(&mut self) -> Result<(), ParsePriceCatalogError> {
        let mut regional = Vec::new();
        for (region, multiplier) in &self.region_multipliers {
            for price in self.prices.iter().filter(|p| p.region.is_empty()) {
                let previous = self
                    .prices
                    .iter()
                    .filter(|p| p.has_key_of(price) && p.effective_from < price.effective_from)
                    .max_by_key(|p| p.effective_from);
                if previous.is_some_and(|p| p.nano_usd_per_mtok == price.nano_usd_per_mtok) {
                    continue;
                }
                let nano = u128::from(price.nano_usd_per_mtok) * u128::from(*multiplier);
                let nano_usd_per_mtok = u64::try_from((nano + 500_000_000) / 1_000_000_000)
                    .map_err(|_| ParsePriceCatalogError::RegionPriceOutOfRange {
                        model: self.id.clone(),
                        region: region.as_str().into(),
                    })?;
                regional.push(CatalogPrice {
                    region: region.as_str().into(),
                    nano_usd_per_mtok,
                    ..price.clone()
                });
            }
        }
        self.prices = self.prices.iter().cloned().chain(regional).collect();
        Ok(())
    }
}

impl MatchRule {
    /// The name it gives its model: its pattern without the separator some end with.
    fn name(&self) -> &str {
        self.pattern().trim_end_matches(['-', '@'])
    }

    /// Its kind as `model_rules` stores it: `equals`, `starts_with` or `contains`.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Equals(_) => "equals",
            Self::StartsWith(_) => "starts_with",
            Self::Contains(_) => "contains",
        }
    }

    /// The rule's text, as its source writes it.
    pub fn pattern(&self) -> &str {
        match self {
            Self::Equals(pattern) | Self::StartsWith(pattern) | Self::Contains(pattern) => pattern,
        }
    }
}

/// `pattern` when it is non-empty and every character is one a model id holds.
fn check_pattern(model: &str, pattern: &str) -> Result<Box<str>, ParsePriceCatalogError> {
    if !pattern.is_empty()
        && pattern
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._@:/+-".contains(c))
    {
        Ok(pattern.into())
    } else {
        Err(ParsePriceCatalogError::Pattern {
            model: model.into(),
            pattern: pattern.into(),
        })
    }
}

/// `usd_per_mtok`, a decimal of at most nine places, in nano-dollars per million tokens.
fn nano_usd(model: &str, usd_per_mtok: &str) -> Result<u64, ParsePriceCatalogError> {
    let invalid = || ParsePriceCatalogError::Price {
        model: model.into(),
        price: usd_per_mtok.into(),
    };
    let (whole, fraction) = usd_per_mtok.split_once('.').unwrap_or((usd_per_mtok, ""));
    if whole.is_empty()
        || fraction.len() > 9
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let whole: u64 = whole.parse().map_err(|_| invalid())?;
    let fraction: u64 = format!("{fraction:0<9}").parse().map_err(|_| invalid())?;
    whole
        .checked_mul(1_000_000_000)
        .and_then(|nano| nano.checked_add(fraction))
        .ok_or_else(invalid)
}

/// `prices/supplement.toml`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Supplement {
    #[serde(default)]
    model: Vec<SupplementModel>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SupplementModel {
    id: String,
    #[serde(default)]
    equals: Vec<String>,
    #[serde(default)]
    starts_with: Vec<String>,
    context_window_tokens: Option<u64>,
    long_prompt_above_tokens: Option<u64>,
    /// Each region priced at a multiple of the model's region-less prices, by the decimal multiple.
    #[serde(default)]
    region_multipliers: BTreeMap<String, String>,
    // Read by people auditing the file; the seed doesn't store them.
    #[expect(dead_code, reason = "the citation is for the file's reader")]
    source: String,
    #[expect(dead_code, reason = "the citation is for the file's reader")]
    read_on: NaiveDate,
    effective_from: Option<NaiveDate>,
    #[serde(default)]
    price: Vec<SupplementPrice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SupplementPrice {
    speed: PriceSpeed,
    #[serde(default)]
    service_tier: String,
    #[serde(default)]
    region: String,
    prompt_tier: PromptTier,
    /// The first UTC day the row applies to; its model's day when absent.
    effective_from: Option<NaiveDate>,
    input_uncached: Option<String>,
    cache_read: Option<String>,
    cache_write_5m: Option<String>,
    cache_write_1h: Option<String>,
    output: Option<String>,
}

impl SupplementModel {
    fn into_catalog(self) -> Result<CatalogModel, ParsePriceCatalogError> {
        let Self {
            id,
            equals,
            starts_with,
            context_window_tokens,
            long_prompt_above_tokens,
            region_multipliers,
            source: _,
            read_on: _,
            effective_from,
            price,
        } = self;
        let rules = equals
            .iter()
            .map(|p| check_pattern(&id, p).map(MatchRule::Equals))
            .chain(
                starts_with
                    .iter()
                    .map(|p| check_pattern(&id, p).map(MatchRule::StartsWith)),
            )
            .collect::<Result<Box<[_]>, _>>()?;
        let effective_from = effective_from.unwrap_or_else(epoch_day);
        let mut prices = Vec::new();
        for row in price {
            let SupplementPrice {
                speed,
                service_tier,
                region,
                prompt_tier,
                effective_from: row_effective_from,
                input_uncached,
                cache_read,
                cache_write_5m,
                cache_write_1h,
                output,
            } = row;
            let row_effective_from = row_effective_from.unwrap_or(effective_from);
            let buckets = [
                (TokenBucket::InputUncached, input_uncached),
                (TokenBucket::CacheRead, cache_read),
                (TokenBucket::CacheWrite5m, cache_write_5m),
                (TokenBucket::CacheWrite1h, cache_write_1h),
                (TokenBucket::Output, output),
            ];
            for (bucket, usd) in buckets {
                let Some(usd) = usd else { continue };
                prices.push(CatalogPrice {
                    bucket,
                    speed,
                    service_tier: service_tier.as_str().into(),
                    region: region.as_str().into(),
                    prompt_tier,
                    effective_from: row_effective_from,
                    nano_usd_per_mtok: nano_usd(&id, &usd)?,
                });
            }
        }
        // A multiple parses as a price does, to billionths.
        let region_multipliers = region_multipliers
            .into_iter()
            .map(|(region, multiplier)| Ok((region, nano_usd(&id, &multiplier)?)))
            .collect::<Result<_, ParsePriceCatalogError>>()?;
        Ok(CatalogModel {
            id: check_pattern(&id, &id)?,
            rules,
            context_window_tokens,
            long_prompt_above_tokens,
            effective_from,
            prices: prices.into(),
            region_multipliers,
        })
    }
}

/// One provider of the genai-prices snapshot, with only the fields the catalog reads. Its models
/// stay unparsed until the provider is one the catalog reads, since other providers use shapes
/// it has no use for (time-of-day prices).
#[derive(Deserialize)]
struct GenaiProvider {
    id: GenaiProviderId,
    models: Vec<serde_json::Value>,
}

/// A genai-prices provider: the ones read, which the harnesses call by default, or another.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum GenaiProviderId {
    Anthropic,
    OpenAi,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct GenaiModel {
    id: String,
    #[serde(rename = "match")]
    rule: GenaiMatch,
    context_window: Option<u64>,
    prices: GenaiPrices,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum GenaiMatch {
    Or(Vec<GenaiMatch>),
    Equals(String),
    StartsWith(String),
    Contains(String),
}

/// A model's prices: a list of sets, each from its constraint's start day (the first with none
/// from the epoch), or one set for all days.
struct GenaiPrices(Vec<GenaiDatedPrices>);

impl<'de> Deserialize<'de> for GenaiPrices {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let sets = match serde_json::Value::deserialize(deserializer)? {
            value @ serde_json::Value::Array(_) => serde_json::from_value(value),
            value @ serde_json::Value::Object(_) => serde_json::from_value(value).map(|prices| {
                vec![GenaiDatedPrices {
                    constraint: None,
                    prices,
                }]
            }),
            _ => {
                return Err(D::Error::custom(
                    "`prices` must be a price set object or a list of dated price sets",
                ));
            }
        };
        sets.map(Self).map_err(D::Error::custom)
    }
}

#[derive(Deserialize)]
struct GenaiDatedPrices {
    constraint: Option<GenaiConstraint>,
    prices: GenaiPriceSet,
}

#[derive(Deserialize)]
struct GenaiConstraint {
    start_date: NaiveDate,
}

/// Prices in USD per million tokens. Audio buckets and others scry doesn't count are ignored.
#[derive(Deserialize)]
#[expect(clippy::struct_field_names, reason = "genai-prices' own keys")]
struct GenaiPriceSet {
    input_mtok: Option<GenaiPrice>,
    cache_read_mtok: Option<GenaiPrice>,
    cache_write_mtok: Option<GenaiPrice>,
    output_mtok: Option<GenaiPrice>,
}

/// One bucket's price: a number for every prompt size, or a base price and the tiers above it.
struct GenaiPrice {
    base: f64,
    tiers: Vec<GenaiTier>,
}

impl<'de> Deserialize<'de> for GenaiPrice {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Tiered {
            base: f64,
            tiers: Vec<GenaiTier>,
        }
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::Number(number) => Ok(Self {
                base: number
                    .as_f64()
                    .ok_or_else(|| D::Error::custom("a price must be a finite number"))?,
                tiers: Vec::new(),
            }),
            value @ serde_json::Value::Object(_) => serde_json::from_value::<Tiered>(value)
                .map(|Tiered { base, tiers }| Self { base, tiers })
                .map_err(D::Error::custom),
            _ => Err(D::Error::custom(
                "a price must be a number or an object of `base` and `tiers`",
            )),
        }
    }
}

#[derive(Deserialize)]
struct GenaiTier {
    start: u64,
    price: f64,
}

impl GenaiMatch {
    fn rules(&self, model: &str) -> Result<Vec<MatchRule>, ParsePriceCatalogError> {
        let mut rules = Vec::new();
        self.collect_rules(&mut rules, model)?;
        Ok(rules)
    }

    fn collect_rules(
        &self,
        into: &mut Vec<MatchRule>,
        model: &str,
    ) -> Result<(), ParsePriceCatalogError> {
        match self {
            Self::Or(rules) => {
                for rule in rules {
                    rule.collect_rules(into, model)?;
                }
            }
            Self::Equals(p) => into.push(MatchRule::Equals(check_pattern(model, p)?)),
            Self::StartsWith(p) => into.push(MatchRule::StartsWith(check_pattern(model, p)?)),
            Self::Contains(p) => into.push(MatchRule::Contains(check_pattern(model, p)?)),
        }
        Ok(())
    }
}

impl GenaiModel {
    fn into_catalog(
        self,
        provider: GenaiProviderId,
    ) -> Result<CatalogModel, ParsePriceCatalogError> {
        let Self {
            id,
            rule,
            context_window,
            prices: GenaiPrices(sets),
        } = self;
        let rules = rule.rules(&id)?;
        let tiers_error = || ParsePriceCatalogError::Tiers {
            model: id.as_str().into(),
        };

        // Each set's buckets as (bucket, base, long-prompt price), USD per million tokens.
        let mut long_prompt_above_tokens = None;
        let mut dated = Vec::with_capacity(sets.len());
        for GenaiDatedPrices { constraint, prices } in sets {
            let day = constraint.map_or_else(epoch_day, |c| c.start_date);
            // Anthropic bills a one-hour cache write at twice the input price ("Model pricing",
            // platform.claude.com/docs/en/about-claude/pricing), which genai-prices doesn't list.
            let one_hour = prices
                .input_mtok
                .as_ref()
                .filter(|_| provider == GenaiProviderId::Anthropic);
            let buckets = [
                (TokenBucket::InputUncached, prices.input_mtok.as_ref(), 1.0),
                (TokenBucket::CacheRead, prices.cache_read_mtok.as_ref(), 1.0),
                (
                    TokenBucket::CacheWrite5m,
                    prices.cache_write_mtok.as_ref(),
                    1.0,
                ),
                (TokenBucket::CacheWrite1h, one_hour, 2.0),
                (TokenBucket::Output, prices.output_mtok.as_ref(), 1.0),
            ];
            let mut rows = Vec::new();
            for (bucket, price, factor) in buckets {
                let Some(GenaiPrice { base, tiers }) = price else {
                    continue;
                };
                let long = match tiers.as_slice() {
                    [] => None,
                    [tier] => {
                        if long_prompt_above_tokens.is_some_and(|start| start != tier.start) {
                            return Err(tiers_error());
                        }
                        long_prompt_above_tokens = Some(tier.start);
                        Some(tier.price * factor)
                    }
                    _ => return Err(tiers_error()),
                };
                rows.push((bucket, base * factor, long));
            }
            dated.push((day, rows));
        }

        // A model with a long-prompt size prices every request above it at its `long` rows, so a
        // bucket priced the same at every size takes its base price there too; a later flat set
        // then ends an earlier set's long prices.
        let mut catalog_prices = Vec::new();
        for (effective_from, rows) in dated {
            for (bucket, base, long) in rows {
                let long = long_prompt_above_tokens.map(|_| long.unwrap_or(base));
                let tiers = [(PromptTier::Base, Some(base)), (PromptTier::Long, long)];
                for (prompt_tier, usd) in tiers {
                    let Some(usd) = usd else { continue };
                    catalog_prices.push(CatalogPrice {
                        bucket,
                        speed: PriceSpeed::Standard,
                        service_tier: "".into(),
                        region: "".into(),
                        prompt_tier,
                        effective_from,
                        nano_usd_per_mtok: genai_nano_usd(&id, usd)?,
                    });
                }
            }
        }
        Ok(CatalogModel {
            id: check_pattern(&id, &id)?,
            rules: rules.into(),
            context_window_tokens: context_window,
            long_prompt_above_tokens,
            effective_from: epoch_day(),
            prices: catalog_prices.into(),
            region_multipliers: BTreeMap::new(),
        })
    }
}

/// genai-prices' JSON number of US dollars per million tokens, in nano-dollars. Its prices carry
/// at most nine decimal places, so rounding the product removes only binary noise.
fn genai_nano_usd(model: &str, usd_per_mtok: f64) -> Result<u64, ParsePriceCatalogError> {
    let nano = (usd_per_mtok * 1e9).round();
    if nano.is_finite() && (0.0..9.0e15).contains(&nano) {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "checked finite, non-negative and below 2^53 just above"
        )]
        Ok(nano as u64)
    } else {
        Err(ParsePriceCatalogError::PriceOutOfRange {
            model: model.into(),
            price: usd_per_mtok,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use sha2::{Digest, Sha256};

    use super::*;

    fn day(text: &str) -> NaiveDate {
        text.parse().expect("a valid day")
    }

    #[test]
    fn the_vendored_snapshot_is_genai_prices_v0_2_1_byte_for_byte() {
        let digest =
            Sha256::digest(GENAI_PRICES.as_bytes())
                .iter()
                .fold(String::new(), |mut hex, byte| {
                    use std::fmt::Write as _;
                    write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
                    hex
                });
        assert_eq!(digest, GENAI_PRICES_SHA256);
    }

    #[test]
    fn each_token_bucket_reads_back_from_its_stored_name() {
        for bucket in TokenBucket::ALL {
            let stored = serde_json::Value::String(bucket.as_str().to_owned());
            assert_eq!(
                serde_json::from_value::<TokenBucket>(stored).ok(),
                Some(bucket)
            );
        }
        assert_eq!(
            TokenBucket::try_from("cache_write5m".to_owned()),
            Err(ParseTokenBucketError {
                name: "cache_write5m".to_owned()
            })
        );
    }

    #[test]
    fn the_vendored_sources_parse() {
        let catalog = PriceCatalog::parse(SUPPLEMENT, GENAI_PRICES).expect("parses");
        assert!(catalog.models.len() > 100, "{}", catalog.models.len());
    }

    #[test]
    fn a_supplement_speed_outside_the_price_speeds_is_refused() {
        let supplement = r#"[[model]]
id = "m"
equals = ["m"]
source = "https://example.com"
read_on = "2026-11-04"
[[model.price]]
speed = "priority"
prompt_tier = "base"
output = "1"
"#;
        assert!(matches!(
            PriceCatalog::parse(supplement, "[]"),
            Err(ParsePriceCatalogError::Supplement(_))
        ));
    }

    #[test]
    fn no_two_catalog_models_share_an_id_and_no_model_prices_a_key_twice_on_one_day() {
        let catalog = price_catalog();
        let mut ids = HashSet::new();
        for model in catalog.models() {
            assert!(ids.insert(model.id()), "{} twice", model.id());
            let mut keys = HashSet::new();
            for p in &model.prices {
                let key = (p.key(), p.effective_from);
                assert!(keys.insert(key), "{}: {key:?} twice", model.id());
            }
        }
    }

    #[test]
    fn claude_opus_5_5_is_priced_as_itself_never_as_opus_5() {
        let model = price_catalog()
            .resolve("claude-opus-5-5")
            .expect("the supplement prices Opus 5.5");
        assert_eq!(&*model.id, "claude-opus-5-5");
        // genai-prices' `starts_with` rule for Opus 5 holds it too, and doesn't name it.
        let genai_only = PriceCatalog::parse("", GENAI_PRICES).expect("parses");
        assert_eq!(genai_only.resolve("claude-opus-5-5").map(|m| &*m.id), None);
    }

    fn assert_launch_prices(
        model: &CatalogModel,
        speed: PriceSpeed,
        tier: PromptTier,
        region: &str,
        cents_per_mtok: [u64; 5],
    ) {
        for (bucket, price_cents) in TokenBucket::ALL.into_iter().zip(cents_per_mtok) {
            let row = model.prices.iter().find(|p| {
                p.bucket == bucket
                    && p.speed == speed
                    && p.prompt_tier == tier
                    && &*p.region == region
                    && p.service_tier.is_empty()
                    && p.effective_from == model.effective_from
            });
            assert_eq!(
                row.map(|p| p.nano_usd_per_mtok),
                Some(price_cents * 10_000_000),
                "{bucket:?} {speed:?} {tier:?} {region:?}"
            );
        }
    }

    #[test]
    fn claude_opus_5_6_prices_standard_and_fast_calls_from_launch() {
        let model = price_catalog()
            .resolve("claude-opus-5-6")
            .expect("the supplement prices Opus 5.6");
        assert_eq!(model.id(), "claude-opus-5-6");
        assert_eq!(model.context_window_tokens, Some(1_000_000));
        assert_eq!(model.effective_from, day("2026-12-21"));
        for (speed, region, cents) in [
            (PriceSpeed::Standard, "", [400, 20, 500, 800, 2000]),
            (PriceSpeed::Standard, "us", [440, 22, 550, 880, 2200]),
            (PriceSpeed::Fast, "", [800, 40, 1000, 1600, 4000]),
            (PriceSpeed::Fast, "us", [880, 44, 1100, 1760, 4400]),
        ] {
            assert_launch_prices(model, speed, PromptTier::Base, region, cents);
        }
    }

    #[test]
    fn claude_sonnet_5_6_is_priced_from_launch() {
        let catalog = price_catalog();
        let model = catalog
            .resolve("claude-sonnet-5-6")
            .expect("the supplement prices Sonnet 5.6");
        assert_eq!(model.id(), "claude-sonnet-5-6");
        assert_eq!(catalog.resolve("claude-sonnet-5-6-20261221"), Some(model));
        assert_eq!(model.context_window_tokens, Some(1_000_000));
        assert_eq!(model.effective_from, day("2026-12-21"));
        for (region, cents) in [
            ("", [200, 10, 250, 400, 1000]),
            ("us", [220, 11, 275, 440, 1100]),
        ] {
            assert_launch_prices(model, PriceSpeed::Standard, PromptTier::Base, region, cents);
        }
    }

    #[test]
    fn gpt_6_3_astra_prices_standard_and_fast_at_both_prompt_lengths() {
        use PriceSpeed::{Fast, Standard};
        use PromptTier::{Base, Long};

        let catalog = price_catalog();
        let model = catalog.resolve("gpt-6.3-astra").expect("priced");
        assert_eq!(model.context_window_tokens, Some(1_050_000));
        assert_eq!(model.long_prompt_above_tokens, Some(272_000));
        assert_eq!(model.effective_from, day("2026-12-11"));
        assert_ne!(catalog.resolve("gpt-6.3-astra-healthcare"), Some(model));

        for (speed, tier, cents) in [
            (Standard, Base, [800, 40, 1000, 2000, 4000]),
            (Standard, Long, [1600, 80, 2000, 4000, 6000]),
            (Fast, Base, [1600, 80, 2000, 4000, 8000]),
            (Fast, Long, [3200, 160, 4000, 8000, 12000]),
        ] {
            assert_launch_prices(model, speed, tier, "", cents);
        }
    }

    #[test]
    fn prices_follow_their_makers_price_changes_by_day() {
        let catalog = price_catalog();
        // Cents per million tokens, at standard speed and a short prompt.
        let at = |model: &str, on: &str, bucket: TokenBucket| {
            let prices = &catalog.resolve(model).expect("priced").prices;
            prices
                .iter()
                .filter(|p| {
                    p.bucket == bucket
                        && p.speed == PriceSpeed::Standard
                        && p.prompt_tier == PromptTier::Base
                        && p.service_tier.is_empty()
                        && p.region.is_empty()
                        && p.effective_from <= day(on)
                })
                .max_by_key(|p| p.effective_from)
                .map(|p| p.nano_usd_per_mtok / 10_000_000)
        };
        for (model, on, cents) in [
            ("gpt-5.6-luna", "2026-07-29", [100, 600]),
            ("gpt-5.6-luna", "2026-07-30", [20, 120]),
            ("gpt-5.6-terra", "2026-07-29", [250, 1500]),
            ("gpt-5.6-terra", "2026-07-30", [200, 1200]),
            ("gpt-5.6-sol", "2026-08-20", [500, 3000]),
            ("gpt-5.6-sol", "2026-08-21", [400, 2000]),
            ("gpt-5.6-sol", "2026-11-30", [400, 2000]),
            ("gpt-5.6", "2026-12-01", [500, 3000]),
            ("gpt-6-rosalind", "2026-11-16", [1500, 7500]),
            ("gpt-6-rosalind", "2026-11-17", [1000, 5000]),
            ("gemini-4-carbon-high", "2026-11-30", [200, 1000]),
            ("gemini-4-carbon-high", "2026-12-01", [400, 2000]),
            ("gemini-3.6-flash", "2026-08-12", [150, 750]),
            ("gemini-3.6-flash", "2026-08-13", [75, 375]),
            ("gemini-3.8-flash", "2026-12-31", [75, 375]),
            ("gemini-3.8-flash", "2027-01-01", [150, 750]),
        ] {
            let priced = [TokenBucket::InputUncached, TokenBucket::Output]
                .map(|bucket| at(model, on, bucket));
            assert_eq!(priced, cents.map(Some), "{model} on {on}");
        }
        let cache_read = |on| at("claude-sonnet-5-5", on, TokenBucket::CacheRead);
        assert_eq!(
            [cache_read("2026-10-06"), cache_read("2026-10-07")],
            [Some(20), Some(10)]
        );
    }

    #[test]
    fn antigravity_selections_and_responses_resolve_to_the_same_rates() {
        for (selected, response, model) in [
            ("gemini-helium-high", "gemini-4-helium", "gemini-helium"),
            (
                "gemini-4-hydrogen-high",
                "gemini-4-hydrogen",
                "gemini-4-hydrogen",
            ),
            ("gemini-4-neon-xhigh", "gemini-4-neon", "gemini-4-neon"),
            (
                "gemini-3.1-pro-high",
                "gemini-3.1-pro-preview",
                "gemini-3.1-pro-preview",
            ),
        ] {
            for name in [selected, response] {
                assert_eq!(
                    price_catalog().resolve(name).map(CatalogModel::id),
                    Some(model)
                );
            }
        }
        assert!(
            price_catalog()
                .resolve("gemini-4-hydrogen-preview")
                .is_none()
        );
    }

    #[test]
    fn every_supplement_model_is_priced_as_itself() {
        // An earlier supplement model's rules must never take a later model's id.
        let catalog = price_catalog();
        let supplement = PriceCatalog::parse(SUPPLEMENT, "[]").expect("parses");
        for model in supplement.models() {
            assert_eq!(
                catalog.resolve(model.id()).map(CatalogModel::id),
                Some(model.id())
            );
        }
    }

    #[test]
    fn a_supplement_model_genai_prices_also_names_takes_genai_prices_id() {
        let supplement = PriceCatalog::parse(SUPPLEMENT, "[]").expect("parses");
        let genai_only = PriceCatalog::parse("", GENAI_PRICES).expect("parses");
        let genai_ids: HashSet<&str> = genai_only.models().iter().map(CatalogModel::id).collect();
        for model in supplement.models() {
            for rule in &model.rules {
                if let MatchRule::Equals(pattern) = rule {
                    assert!(
                        !genai_ids.contains(&**pattern) || **pattern == *model.id,
                        "{} equals genai-prices' {pattern}, so it must take that id",
                        model.id
                    );
                }
            }
        }
        // A dated id and its undated id resolve to one model, whose window is the supplement's.
        let catalog = price_catalog();
        for (dated, undated) in [
            ("claude-sonnet-4-5-20250929", "claude-sonnet-4-5"),
            ("claude-opus-4-5-20251101", "claude-opus-4-5"),
            ("claude-haiku-4-5-20251001", "claude-haiku-4-5"),
        ] {
            let model = catalog.resolve(dated).expect("priced");
            assert_eq!(model.id(), undated);
            assert_eq!(
                catalog.resolve(undated).map(CatalogModel::id),
                Some(undated)
            );
        }
        let sonnet = catalog.resolve("claude-sonnet-4-5").expect("priced");
        assert_eq!(sonnet.context_window_tokens, Some(200_000));
    }

    #[test]
    fn a_supplement_entry_amends_genai_prices_entry_keeping_its_dated_long_prices() {
        let opus = price_catalog()
            .resolve("claude-opus-4-6")
            .expect("the catalog prices Opus 4.6");
        let input = |prompt_tier: PromptTier, region: &str| {
            opus.prices
                .iter()
                .filter(|p| {
                    p.bucket == TokenBucket::InputUncached
                        && p.speed == PriceSpeed::Standard
                        && p.prompt_tier == prompt_tier
                        && &*p.region == region
                })
                .map(|p| (p.effective_from, p.nano_usd_per_mtok))
                .collect::<Vec<_>>()
        };
        // genai-prices' long-context price above 200,000 prompt tokens until 2026-03-13, then its
        // flat price at every size; the supplement's US-region row and context window beside it.
        assert_eq!(opus.long_prompt_above_tokens, Some(200_000));
        assert_eq!(opus.context_window_tokens, Some(1_000_000));
        assert_eq!(
            input(PromptTier::Base, ""),
            [
                (epoch_day(), 5_000_000_000),
                (day("2026-03-13"), 5_000_000_000)
            ]
        );
        assert_eq!(
            input(PromptTier::Long, ""),
            [
                (epoch_day(), 10_000_000_000),
                (day("2026-03-13"), 5_000_000_000)
            ]
        );
        assert_eq!(
            input(PromptTier::Base, "us"),
            [(epoch_day(), 5_500_000_000)]
        );
        // The US region's 1.1x on each of those long prices, so a long US prompt never falls
        // back to the region-less row.
        assert_eq!(
            input(PromptTier::Long, "us"),
            [
                (epoch_day(), 11_000_000_000),
                (day("2026-03-13"), 5_500_000_000)
            ]
        );
    }

    #[test]
    fn every_supplement_model_with_a_long_tier_and_a_region_prices_that_region_long() {
        // A region's base row without its long row prices a long prompt at the region-less
        // long row, losing the region's multiplier.
        for model in price_catalog().models() {
            if model.long_prompt_above_tokens.is_none() {
                continue;
            }
            for base in model
                .prices
                .iter()
                .filter(|p| p.prompt_tier == PromptTier::Base && !p.region.is_empty())
            {
                assert!(
                    model.prices.iter().any(|p| p.has_key_of(&CatalogPrice {
                        prompt_tier: PromptTier::Long,
                        ..base.clone()
                    })),
                    "{}: {base:?} has no long row",
                    model.id()
                );
            }
        }
    }

    #[test]
    fn a_supplement_row_replaces_genai_prices_rows_of_its_key_on_every_day() {
        let sonnet = price_catalog()
            .resolve("claude-sonnet-5")
            .expect("the catalog prices Sonnet 5");
        let output: Vec<_> = sonnet
            .prices
            .iter()
            .filter(|p| p.bucket == TokenBucket::Output && p.region.is_empty())
            .map(|p| (p.effective_from, p.nano_usd_per_mtok))
            .collect();
        // genai-prices raises it to $15 from 2026-09-01; the pricing page keeps $10.
        assert_eq!(output, [(epoch_day(), 10_000_000_000)]);
    }

    #[test]
    fn the_catalog_knows_every_models_own_id() {
        for model in price_catalog().models() {
            assert_eq!(
                price_catalog().resolve(model.id()),
                Some(model),
                "{}",
                model.id()
            );
        }
    }

    #[test]
    fn only_a_listed_fine_tune_gets_its_fine_tuning_rate() {
        for (id, expected) in [
            ("ft:gpt-4o-2024-08-06:org:task:id", Some("ft:gpt-4o")),
            ("ft:gpt-4o-mini-2024-07-18:org::id", Some("ft:gpt-4o-mini")),
            (
                "ft:gpt-3.5-turbo-0125:org:task:id",
                Some("ft:gpt-3.5-turbo-"),
            ),
            (
                "gpt-4o-mini-2024-07-18.ft-example",
                Some("gpt-4o-mini-2024-07-18.ft-"),
            ),
            ("ft:gpt-4o-other-2024-08-06:org:task:id", None),
            ("anthropic.gpt-4o", None),
            ("gpt-4o@latest", None),
        ] {
            assert_eq!(
                price_catalog().resolve(id).map(CatalogModel::id),
                expected,
                "{id}"
            );
        }
    }

    #[test]
    fn only_a_day_after_a_known_name_keeps_its_price() {
        for (model_id, model) in [
            ("claude-sonnet-4-5-20250929", "claude-sonnet-4-5"),
            ("claude-opus-5-6-20270104", "claude-opus-5-6"),
            ("gpt-6.2-astra-2026-12-11", "gpt-6.2-astra"),
            // Another name genai-prices gives the model, with a day after it.
            ("claude-4.5-haiku-20251001", "claude-haiku-4-5"),
        ] {
            assert_eq!(
                price_catalog().resolve(model_id).map(CatalogModel::id),
                Some(model),
                "{model_id}"
            );
        }
        for unknown in [
            "claude-opus-5-7",
            "claude-opus-5-6-mini",
            "claude-opus-5-6-20271301",
            "claude-opus-5-6-20270104-mini",
            "claude-sonnet-5-60",
            "claude-opus-50",
            "gpt-6.2-astra-mini",
            "gpt-6.2-astra-2026-12-41",
            "gpt-5-nano-2",
            "my-moderation-model",
            "@20250929",
            "",
        ] {
            assert_eq!(price_catalog().resolve(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn a_dated_model_with_prices_of_its_own_keeps_them() {
        let genai = r#"[{"id": "openai", "models": [
            {"id": "m", "match": {"equals": "m"}, "prices": {"input_mtok": 2}},
            {"id": "m-first", "match": {"equals": "m-2024-05-13"}, "prices": {"input_mtok": 5}}]}]"#;
        let catalog = PriceCatalog::parse("", genai).expect("parses");
        let resolved = |model_id| catalog.resolve(model_id).map(CatalogModel::id);
        assert_eq!(resolved("m-2024-05-13"), Some("m-first"));
        assert_eq!(resolved("m-2024-08-06"), Some("m"));
    }

    #[test]
    fn a_providers_spelling_of_a_model_is_priced_as_the_model() {
        for (model_id, model) in [
            (
                "anthropic.claude-sonnet-4-5-20250929-v1:0",
                "claude-sonnet-4-5",
            ),
            (
                "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
                "claude-sonnet-4-5",
            ),
            (
                "global.anthropic.claude-sonnet-4-5-20250929-v1:0[1m]",
                "claude-sonnet-4-5",
            ),
            ("us-gov.anthropic.claude-opus-4-6-v1", "claude-opus-4-6"),
            (
                "arn:aws:bedrock:us-east-2:000000000000:inference-profile/eu.anthropic.claude-opus-5-5",
                "claude-opus-5-5",
            ),
            ("claude-sonnet-4-5@20250929", "claude-sonnet-4-5"),
            ("claude-opus-4-6@default", "claude-opus-4-6"),
            ("claude-3-5-sonnet-v2@20241022", "claude-3-5-sonnet"),
            ("claude-opus-4-6[1m]", "claude-opus-4-6"),
            ("claude-sonnet-4-5-20250929[1m]", "claude-sonnet-4-5"),
        ] {
            assert_eq!(
                price_catalog().resolve(model_id).map(CatalogModel::id),
                Some(model),
                "{model_id}"
            );
        }
        for unknown in [
            // A version only follows the name in Bedrock's and Vertex AI's spellings.
            "claude-opus-5-6-v2",
            "us.anthropic.claude-opus-7-v1:0",
            "claude-opus-7@default",
            "claude-opus-5-6[2m]",
            "arn:aws:bedrock:us-east-2:000000000000:application-inference-profile/a1b2c3",
        ] {
            assert_eq!(price_catalog().resolve(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn a_call_takes_at_most_ten_times_its_models_window() {
        assert_eq!(call_tokens_max(Some("claude-opus-5-5")), 10_000_000);
        assert_eq!(
            call_tokens_max(Some("us.anthropic.claude-sonnet-4-5-20250929-v1:0")),
            2_000_000
        );
        assert_eq!(call_tokens_max(Some("not-a-model")), 10_000_000);
        assert_eq!(call_tokens_max(None), 10_000_000);
    }

    #[test]
    fn a_model_no_rule_matches_stays_unpriced() {
        assert_eq!(price_catalog().resolve("not-a-model").map(|m| &*m.id), None);
    }

    #[test]
    fn a_tiered_genai_price_becomes_base_and_long_rows_with_its_threshold() {
        // A bucket priced the same at every size takes its base price as its long price, so a
        // long request prices every bucket.
        let genai = r#"[{"id": "openai", "models": [{"id": "m", "match": {"equals": "m"},
            "context_window": 1000, "prices": {"input_mtok": {"base": 2.5,
            "tiers": [{"start": 272000, "price": 5}]}, "output_mtok": 15}}]}]"#;
        let catalog = PriceCatalog::parse("", genai).expect("parses");
        let [model] = &*catalog.models else {
            panic!("one model: {catalog:?}")
        };
        assert_eq!(model.long_prompt_above_tokens, Some(272_000));
        assert_eq!(model.context_window_tokens, Some(1000));
        let rows: Vec<_> = model
            .prices
            .iter()
            .map(|p| (p.bucket, p.prompt_tier, p.nano_usd_per_mtok))
            .collect();
        assert_eq!(
            rows,
            [
                (TokenBucket::InputUncached, PromptTier::Base, 2_500_000_000),
                (TokenBucket::InputUncached, PromptTier::Long, 5_000_000_000),
                (TokenBucket::Output, PromptTier::Base, 15_000_000_000),
                (TokenBucket::Output, PromptTier::Long, 15_000_000_000),
            ]
        );
    }

    #[test]
    fn a_later_flat_genai_price_ends_an_earlier_tier() {
        let genai = r#"[{"id": "openai", "models": [{"id": "t", "match": {"equals": "t"},
            "prices": [{"prices": {"input_mtok": {"base": 1, "tiers": [{"start": 100, "price": 2}]}}},
                       {"constraint": {"start_date": "2026-03-13"}, "prices": {"input_mtok": 1}}]}]}]"#;
        let catalog = PriceCatalog::parse("", genai).expect("parses");
        let long: Vec<_> = catalog.models[0]
            .prices
            .iter()
            .filter(|p| p.prompt_tier == PromptTier::Long)
            .map(|p| (p.effective_from, p.nano_usd_per_mtok))
            .collect();
        assert_eq!(
            long,
            [
                (epoch_day(), 2_000_000_000),
                (day("2026-03-13"), 1_000_000_000)
            ]
        );
    }

    #[test]
    fn an_anthropic_genai_model_gets_its_one_hour_write_at_twice_input() {
        let genai = r#"[{"id": "anthropic", "models": [{"id": "c", "match": {"equals": "c"},
            "prices": {"input_mtok": 3, "cache_write_mtok": 3.75}}]}]"#;
        let catalog = PriceCatalog::parse("", genai).expect("parses");
        let one_hour = catalog.models[0]
            .prices
            .iter()
            .find(|p| p.bucket == TokenBucket::CacheWrite1h)
            .map(|p| p.nano_usd_per_mtok);
        assert_eq!(one_hour, Some(6_000_000_000));
    }

    #[test]
    fn a_dated_genai_price_starts_on_its_day() {
        let genai = r#"[{"id": "openai", "models": [{"id": "o", "match": {"equals": "o"},
            "prices": [{"prices": {"input_mtok": 10}},
                       {"constraint": {"start_date": "2025-06-10"}, "prices": {"input_mtok": 2}}]}]}]"#;
        let catalog = PriceCatalog::parse("", genai).expect("parses");
        let days: Vec<_> = catalog.models[0]
            .prices
            .iter()
            .map(|p| (p.effective_from.to_string(), p.nano_usd_per_mtok))
            .collect();
        assert_eq!(
            days,
            [
                ("1970-01-01".to_owned(), 10_000_000_000),
                ("2025-06-10".to_owned(), 2_000_000_000)
            ]
        );
    }

    #[test]
    fn a_genai_model_of_an_unknown_shape_is_named_in_the_error() {
        let shapes = [
            r#"{"input_mtok": "3"}"#,
            r#"{"input_mtok": {"tiers": []}}"#,
            r#""free""#,
        ];
        for prices in shapes {
            let genai = format!(
                r#"[{{"id": "openai", "models": [{{"id": "odd", "match": {{"equals": "odd"}},
                "prices": {prices}}}]}}]"#
            );
            match PriceCatalog::parse("", &genai) {
                Err(ParsePriceCatalogError::GenaiModel { model, .. }) => {
                    assert_eq!(&*model, "odd", "{prices}");
                }
                other => panic!("{prices}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_genai_price_outside_the_stored_range_is_refused_as_out_of_range() {
        let genai = r#"[{"id": "openai", "models": [{"id": "x", "match": {"equals": "x"},
            "prices": {"input_mtok": 1e7}}]}]"#;
        assert!(matches!(
            PriceCatalog::parse("", genai),
            Err(ParsePriceCatalogError::PriceOutOfRange { .. })
        ));
    }

    #[test]
    fn supplement_prices_are_exact_decimals() {
        assert_eq!(nano_usd("m", "0.125").ok(), Some(125_000_000));
        assert_eq!(nano_usd("m", "20").ok(), Some(20_000_000_000));
        assert_eq!(nano_usd("m", "0.000000001").ok(), Some(1));
        for refused in ["", ".5", "1.0000000001", "-1", "1e3", "1,5"] {
            assert!(nano_usd("m", refused).is_err(), "{refused}");
        }
    }

    // `model_rules` stores each rule as the kind and pattern these name, in the order tried.
    #[test]
    fn a_models_rules_read_back_as_their_kind_and_pattern_in_order() {
        let genai = r#"[{"id": "openai", "models": [{"id": "m", "match": {"or": [
            {"equals": "m"}, {"starts_with": "m-"}, {"contains": "-m-"}]},
            "prices": {"input_mtok": 1}}]}]"#;
        let catalog = PriceCatalog::parse("", genai).expect("parses");
        let [model] = &*catalog.models else {
            panic!("one model: {catalog:?}")
        };
        let rules: Vec<_> = model
            .rules()
            .iter()
            .map(|rule| (rule.kind(), rule.pattern()))
            .collect();
        assert_eq!(
            rules,
            [("equals", "m"), ("starts_with", "m-"), ("contains", "-m-")]
        );
    }

    #[test]
    fn a_pattern_outside_a_model_ids_characters_is_refused() {
        let genai = r#"[{"id": "openai", "models": [{"id": "x", "match": {"equals": "x'; DROP"},
            "prices": {"input_mtok": 1}}]}]"#;
        assert!(matches!(
            PriceCatalog::parse("", genai),
            Err(ParsePriceCatalogError::Pattern { .. })
        ));
    }
}
