//! Keyset paging: where a page of a list starts.

use chrono::{DateTime, Utc};
use scry_query::TimeRange;
use scry_schema::EventId;
use serde::{Deserialize, Serialize};

use crate::list::RootSortKey;

/// Where a page of a list starts: after the item at `at` with id `id`, the previous page's last
/// in the list's order, so an item added before it doesn't shift the next page.
///
/// It is not a snapshot: an item whose sort facts change between two page reads, such as a session that
/// starts or stops running under running-first order, can cross it and be skipped or read twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Cursor {
    /// The previous page's last item's instant: a root's start, a message's time.
    pub at: DateTime<Utc>,
    /// The previous page's last item.
    pub id: EventId,
}

/// A list position, including the evaluated sort fact and the first page's range and clock, so
/// every page of one list reads that range at that clock.
///
/// Each page reads the current stored facts, so, as with [`Cursor`], a root whose sort facts
/// change between two reads can cross it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RootCursor {
    /// The root's start and id, which break every sort tie.
    pub position: Cursor,
    /// The first page's range, which every later page reads.
    pub range: TimeRange,
    /// The first page's clock, reused for running classification.
    pub as_of: DateTime<Utc>,
    /// Whether this root was running at that clock.
    pub is_running: bool,
    /// The fact evaluated by the list query, before fetching the displayed tree.
    pub key: RootSortKey,
    /// A digest of the request whose page returned this position: its tenant, range, origin,
    /// filter, order and clock.
    pub request_digest: u64,
}
