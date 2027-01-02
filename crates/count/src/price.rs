//! A rate is a whole number of nano-dollars per million tokens. Multiplying it by
//! a token count gives an exact amount, even when a single token costs less than a nano-dollar.

use std::collections::HashMap;
use std::fmt;
use std::ops::AddAssign;
use std::sync::LazyLock;

use chrono::NaiveDate;
use scry_schema::{Speed, UsageSource};
use serde::{Deserialize, Serialize, Serializer};

use crate::catalog::{model_name, rule_name};
use crate::{CatalogPrice, PriceCatalog, PriceSpeed, PromptTier, TokenBucket, price_catalog};

/// An exact dollar amount in units of 10⁻¹⁵ dollars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cost(pub u128);

impl Cost {
    /// Rounded once, for comparison with a stored amount in billionths of a dollar.
    pub const fn nano_usd(self) -> u128 {
        self.0 / 1_000_000 + (self.0 % 1_000_000 + 500_000) / 1_000_000
    }
}

impl AddAssign for Cost {
    fn add_assign(&mut self, other: Self) {
        self.0 += other.0;
    }
}

impl fmt::Display for Cost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const SCALE: u128 = 1_000_000_000_000_000;
        write!(f, "{}.{:015}", self.0 / SCALE, self.0 % SCALE)
    }
}

impl Serialize for Cost {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Counts in [`TokenBucket::ALL`] order, then writes whose lifetime is unknown.
/// A missing reading is distinct from a reading of six zeros.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Tokens(pub [u32; 6], pub(crate) [bool; 6]);

impl From<[u32; 6]> for Tokens {
    fn from(counts: [u32; 6]) -> Self {
        Self(counts, [true; 6])
    }
}

impl Tokens {
    /// Retain the difference between an absent bucket and a reported zero. Only
    /// the latter contributes a sample when grouping tokens by kind.
    pub fn from_readings(
        counts: [Option<u64>; 6],
    ) -> Result<Option<Self>, std::num::TryFromIntError> {
        if counts.iter().all(Option::is_none) {
            return Ok(None);
        }
        let mut tokens = Self::default();
        for (bucket, n) in tokens.0.iter_mut().zip(counts) {
            *bucket = n.unwrap_or_default().try_into()?;
        }
        tokens.1 = counts.map(|n| n.is_some());
        Ok(Some(tokens))
    }

    /// The reported counts, with unknown buckets left empty.
    pub fn readings(self) -> [Option<u64>; 6] {
        std::array::from_fn(|i| self.1[i].then_some(u64::from(self.0[i])))
    }

    /// All input, including cache hits and writes.
    pub fn prompt(self) -> u64 {
        let [input, read, short, long, _, other] = self.0;
        [input, read, short, long, other]
            .into_iter()
            .map(u64::from)
            .sum()
    }
}

/// Why a row took effect. Both kinds apply from the row's date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PriceKind {
    /// A new price from this day forward.
    Change,
    /// A replacement for an incorrect or missing price.
    Correction,
}

/// A dated addition to a price book.
#[derive(Debug)]
pub struct PriceEntry {
    /// The reason for the entry.
    pub kind: PriceKind,
    /// The model, or the routing name for an alias.
    pub model: Box<str>,
    /// What changes.
    pub row: PriceRow,
}

/// The three kinds of dated rows behind the price dictionaries.
#[derive(Debug)]
pub enum PriceRow {
    /// One bucket at one speed, region and tier.
    Rate(CatalogPrice),
    /// The model a routing name selects.
    Alias {
        /// First UTC day.
        from: NaiveDate,
        /// The target name, resolved once.
        target: Box<str>,
    },
    /// The model's limits, either of which can be withdrawn.
    Size {
        /// First UTC day.
        from: NaiveDate,
        /// Published context window.
        window: Option<u64>,
        /// Prompts larger than this take the long rate.
        long_above: Option<u64>,
    },
}

/// The attributes a price depends on. Empty tier or region means unspecified.
#[derive(Clone, Copy, Debug)]
pub struct PricedCallKey<'a> {
    /// The served model, falling back to the requested one.
    pub model: &'a str,
    /// Served speed, falling back to requested speed.
    pub speed: Option<Speed>,
    /// Provider's service tier.
    pub service_tier: &'a str,
    /// Inference region.
    pub region: &'a str,
    /// A sum of calls has no single prompt size.
    pub source: UsageSource,
    /// The input side of this line.
    pub prompt_tokens: u64,
}

/// The selected prices, in [`TokenBucket::ALL`] order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rates<'a> {
    /// Name after mapping, provider spelling and catalog rules.
    pub model: &'a str,
    /// Rate for the whole request.
    pub tier: PromptTier,
    /// Context window in force on the same day.
    pub window: Option<u64>,
    /// Billionths of a dollar per million tokens. A missing rate affects only nonempty buckets.
    pub prices: [Option<u64>; 5],
}

impl Rates<'_> {
    /// No cost when a nonempty bucket has no rate or a cache write has no lifetime.
    pub fn cost(self, tokens: Tokens) -> Option<Cost> {
        tokens.cost(self.prices)
    }
}

impl Tokens {
    pub(crate) fn cost(self, prices: [Option<u64>; 5]) -> Option<Cost> {
        if self.0[5] != 0 {
            return None;
        }
        let mut cost = Cost(0);
        for (count, price) in self.0.into_iter().zip(prices) {
            if count != 0 {
                cost.0 += u128::from(count) * u128::from(price?);
            }
        }
        Some(cost)
    }
}

#[derive(Clone, Debug, Default)]
struct Model {
    prices: Vec<(bool, CatalogPrice)>,
    sizes: Vec<Size>,
}

#[derive(Clone, Copy, Debug, Default)]
struct Size {
    own: bool,
    from: NaiveDate,
    window: Option<u64>,
    long_above: Option<u64>,
}

/// An immutable catalog with dated overrides. A person's price stays in force
/// even when the bundled catalog has a newer rate for the same key.
#[derive(Clone, Debug, Default)]
pub struct PriceBook {
    models: HashMap<Box<str>, Model>,
    names: HashMap<Box<str>, Box<str>>,
    aliases: HashMap<Box<str>, Vec<(NaiveDate, Box<str>)>>,
}

impl From<&PriceCatalog> for PriceBook {
    fn from(catalog: &PriceCatalog) -> Self {
        let mut book = Self::from_rules(catalog.models().iter().flat_map(|model| {
            model
                .rules()
                .iter()
                .map(|rule| (rule.pattern(), model.id()))
        }));
        for model in catalog.models() {
            book.models.insert(
                model.id().into(),
                Model {
                    prices: model.prices.iter().cloned().map(|p| (false, p)).collect(),
                    sizes: vec![Size {
                        own: false,
                        from: model.effective_from,
                        window: model.context_window_tokens,
                        long_above: model.long_prompt_above_tokens,
                    }],
                },
            );
        }
        book
    }
}

impl PriceBook {
    /// An unpriced book with the (pattern, model) pairs of a stored catalog,
    /// in rule order. Add the rates and model sizes from the same snapshot with [`Self::with`].
    pub fn from_rules<'a>(rules: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut book = Self::default();
        for (pattern, model) in rules {
            book.names
                .entry(rule_name(pattern).into())
                .or_insert_with(|| model.into());
            book.models.entry(model.into()).or_default();
        }
        book
    }

    /// The one book shared by readers without overrides.
    pub fn built_in() -> &'static Self {
        static BOOK: LazyLock<PriceBook> = LazyLock::new(|| price_catalog().into());
        &BOOK
    }

    /// Apply a person's rows, oldest write first for ties on effective day.
    #[must_use]
    pub fn with(&self, entries: impl IntoIterator<Item = PriceEntry>) -> Self {
        let mut book = self.clone();
        for PriceEntry { model, row, .. } in entries {
            match row {
                PriceRow::Rate(price) => book
                    .models
                    .entry(model)
                    .or_default()
                    .prices
                    .push((true, price)),
                PriceRow::Alias { from, target } => {
                    book.aliases.entry(model).or_default().push((from, target));
                }
                PriceRow::Size {
                    from,
                    window,
                    long_above,
                } => book.models.entry(model).or_default().sizes.push(Size {
                    own: true,
                    from,
                    window,
                    long_above,
                }),
            }
        }
        book
    }

    fn named(&self, name: &str, day: NaiveDate) -> Option<(&str, &Model)> {
        // As in the dictionary, the standard input price establishes an id of its own.
        if let Some((id, model)) = self.models.get_key_value(name)
            && model.prices.iter().any(|(_, p)| {
                p.bucket == TokenBucket::InputUncached
                    && p.speed == PriceSpeed::Standard
                    && p.prompt_tier == PromptTier::Base
                    && p.service_tier.is_empty()
                    && p.region.is_empty()
                    && p.effective_from <= day
            })
        {
            return Some((id, model));
        }
        let id = self.names.get(name)?;
        Some((id, self.models.get(id)?))
    }

    /// Rates on a UTC day. An unknown model has no rates. A known model can lack
    /// some or all prices for this day, speed and prompt size.
    pub fn rates(&self, key: PricedCallKey<'_>, day: NaiveDate) -> Option<Rates<'_>> {
        self.selection(key, day).map(|(rates, _)| rates)
    }

    pub(crate) fn selection(
        &self,
        key: PricedCallKey<'_>,
        day: NaiveDate,
    ) -> Option<(Rates<'_>, Option<u64>)> {
        let target = self
            .aliases
            .get(key.model)
            .and_then(|entries| {
                entries
                    .iter()
                    .filter(|(from, _)| *from <= day)
                    .max_by_key(|(from, _)| *from)
            })
            .map(|(_, target)| target.as_ref());
        let name = target.unwrap_or(key.model);
        // A mapping can name a model with no prices. Only the alias sees that name.
        let unpriced = Model::default();
        let (id, model) = self
            .named(name, day)
            .or_else(|| self.named(&model_name(name), day))
            .or_else(|| {
                self.models
                    .get_key_value(name)
                    .map(|(id, model)| (id.as_ref(), model))
            })
            .or_else(|| target.map(|name| (name, &unpriced)))?;
        let Size {
            window, long_above, ..
        } = model
            .sizes
            .iter()
            .copied()
            .filter(|size| size.from <= day)
            .max_by_key(|size| (size.own, size.from))
            .unwrap_or_default();
        let tier =
            if key.source.is_call() && long_above.is_some_and(|limit| key.prompt_tokens > limit) {
                PromptTier::Long
            } else {
                PromptTier::Base
            };
        let mut best = [None; 5];
        for (own, price) in &model.prices {
            if price.prompt_tier != tier
                || price.effective_from > day
                || price.speed.as_str() != key.speed.unwrap_or(Speed::Standard).as_str()
                || !(price.region.is_empty() || *price.region == *key.region)
                || !(price.service_tier.is_empty() || *price.service_tier == *key.service_tier)
            {
                continue;
            }
            // A region-only match precedes a tier-only match. Each bucket falls back separately.
            let rank = (
                !price.region.is_empty(),
                !price.service_tier.is_empty(),
                *own,
                price.effective_from,
            );
            let slot = &mut best[price.bucket as usize];
            if slot.is_none_or(|(old, _)| rank >= old) {
                *slot = Some((rank, price.nano_usd_per_mtok));
            }
        }
        Some((
            Rates {
                model: id,
                tier,
                window,
                prices: best.map(|p| p.map(|(_, price)| price)),
            },
            long_above,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(model: &str) -> PricedCallKey<'_> {
        PricedCallKey {
            model,
            speed: None,
            region: "",
            service_tier: "",
            source: UsageSource::Recorded,
            prompt_tokens: 0,
        }
    }

    #[test]
    fn every_spelling_selects_only_the_listed_model() {
        let book = PriceBook::built_in();
        let day = "2027-01-01".parse().expect("a day");
        for (id, name) in crate::names::cases() {
            assert_eq!(book.rates(key(id), day).map(|r| r.model), name, "{id}");
        }
        for model in price_catalog().models() {
            assert_eq!(
                book.rates(key(model.id()), day).map(|r| r.model),
                Some(model.id())
            );
        }
    }

    #[test]
    fn a_future_alias_does_not_register_its_target_today() {
        let from = "2027-01-01".parse::<NaiveDate>().expect("day");
        let book = PriceBook::default().with([PriceEntry {
            model: "route".into(),
            kind: PriceKind::Change,
            row: PriceRow::Alias {
                from,
                target: "unknown".into(),
            },
        }]);
        assert_eq!(
            book.rates(key("unknown"), from.pred_opt().expect("day")),
            None
        );
        let mapped = book.rates(key("route"), from).expect("named by the alias");
        assert_eq!(mapped.model, "unknown");
        assert_eq!(mapped.prices, [None; 5]);
    }

    #[test]
    fn a_later_alias_and_a_correction_leave_earlier_days_alone() {
        let day = "2026-11-01".parse().expect("a day");
        let model = "claude-opus-5-5";
        let book = PriceBook::built_in().with([
            PriceEntry {
                model: "route".into(),
                kind: PriceKind::Change,
                row: PriceRow::Alias {
                    from: day,
                    target: model.into(),
                },
            },
            PriceEntry {
                model: model.into(),
                kind: PriceKind::Correction,
                row: PriceRow::Rate(CatalogPrice {
                    effective_from: day,
                    nano_usd_per_mtok: 1,
                    bucket: TokenBucket::InputUncached,
                    speed: PriceSpeed::Standard,
                    region: "".into(),
                    service_tier: "".into(),
                    prompt_tier: PromptTier::Base,
                }),
            },
        ]);
        let before = day.pred_opt().expect("yesterday");
        assert!(book.rates(key("route"), before).is_none());
        assert_eq!(
            book.rates(key(model), before).expect("opus").prices[0],
            Some(4_000_000_000)
        );
        let rates = book.rates(key("route"), day).expect("mapped");
        let cost = rates
            .cost(Tokens::from([1, 0, 0, 0, 0, 0]))
            .expect("priced");
        assert_eq!(cost, Cost(1));
        assert_eq!(
            serde_json::to_string(&cost).expect("json"),
            r#""0.000000000000001""#
        );
        assert_eq!(rates.cost(Tokens::from([0, 0, 0, 0, 0, 1])), None);
    }

    #[test]
    fn a_newer_catalog_size_preserves_a_user_override() {
        let model = "claude-opus-5-6";
        let book = PriceBook::built_in().with([PriceEntry {
            kind: PriceKind::Change,
            model: model.into(),
            row: PriceRow::Size {
                from: "2026-10-01".parse().expect("a day"),
                window: Some(200),
                long_above: None,
            },
        }]);
        let day = "2026-12-22".parse().expect("a day");
        assert_eq!(
            PriceBook::built_in()
                .rates(key(model), day)
                .expect("model")
                .window,
            Some(1_000_000)
        );
        assert_eq!(
            book.rates(key(model), day).expect("model").window,
            Some(200)
        );
    }

    #[test]
    fn all_input_selects_the_tier_for_the_whole_request_but_never_for_a_remainder() {
        let book = PriceBook::built_in();
        let day = "2026-12-18".parse().expect("a day");
        let mut call = PricedCallKey {
            service_tier: "flex",
            prompt_tokens: 272_000,
            ..key("gpt-6-luna")
        };
        assert_eq!(
            book.rates(call, day).expect("priced").tier,
            PromptTier::Base
        );
        let tokens = Tokens::from([272_000, 1, 0, 0, 1, 0]);
        call.prompt_tokens = tokens.prompt();
        let rates = book.rates(call, day).expect("priced");
        assert_eq!(rates.tier, PromptTier::Long);
        assert_eq!(rates.prices[0], Some(100_000_000));
        call.source = UsageSource::Unlisted;
        assert_eq!(
            book.rates(call, day).expect("priced").prices[0],
            Some(50_000_000)
        );
    }
}
