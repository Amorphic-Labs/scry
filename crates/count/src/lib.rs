//! Count a tenant's model and tool calls once, even when sessions copy history.
//!
//! Join each session's records into a [`CallList`]. Keep copies, parent links and
//! fork directives, including those that arrive after the calls. Apply billing
//! data with [`CallList::set_facts`] when it changes. Pass all lists to [`count`]
//! before filtering by project, time or session.
//!
//! A request matches by message and model. With no request, a shared line or
//! evidence from the parent history must connect the messages. A tool id alone
//! cannot join unrelated histories.
//!
//! The unmarked holder owns the call. Ties go to an ancestor, then a named
//! source, then the oldest own line. A final tie goes to the smaller session id
//! and sets [`Marks::owner_uncertain`]. A missing original leaves its copies
//! eligible. The fullest reply supplies usage, but the owner supplies the time.
//!
//! [`CallTable::sum_by`] groups whole UTC quarters and reads individual calls at
//! the edges. Prices apply on the UTC day of the call. Add [`Cost`] exactly
//! before rounding for display.

#[cfg(test)]
mod tests;

mod belongs;
mod calls;
mod list;
mod shown;
mod table;
pub use calls::{CallKey, CallLine, Held, LineOrigin, ModelCallLine};
pub use list::{CallFacts, CallList, ClassId, JoinError};
pub use shown::rounding;
pub use table::{
    CallTable, CellView, CountedCall, LinkedModel, Marks, Sum, UsageVersion, count,
    count_with_links,
};

mod catalog;
#[cfg(test)]
mod names;
mod price;

pub use price::{Cost, PriceBook, PriceEntry, PriceKind, PriceRow, PricedCallKey, Rates, Tokens};

pub use catalog::{
    CatalogModel, CatalogPrice, LAST_PRICE_CHECK, MODEL_SPELLING, MatchRule,
    ParsePriceCatalogError, ParseTokenBucketError, PriceCatalog, PriceSpeed, PromptTier,
    TokenBucket, call_tokens_max, epoch_day, price_catalog,
};
