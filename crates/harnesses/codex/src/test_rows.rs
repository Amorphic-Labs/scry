//! Ids, raw records and row headers the capture, normalize and link tests build.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use scry_pipeline::{RawRecord, RawSignal, envelope};
use scry_schema::{EventId, NativeId, RawRef, RawTable, RowHeader, TenantId};

use crate::ROLLOUT;

/// The thread the tests' rollouts and events belong to.
pub(crate) const THREAD: &str = "019a0000-0000-7000-8000-000000000001";

/// `pairs` as an attribute map.
pub(crate) fn pairs(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

pub(crate) fn native(text: &str) -> NativeId {
    text.parse().expect("a valid native id")
}

/// The one tenant every test record and row belongs to.
fn tenant() -> TenantId {
    "0b1d6f5e-3c2a-4f7b-9e8d-1a2b3c4d5e6f"
        .parse()
        .expect("a valid tenant")
}

/// A record of `signal` on `stream`, at `block`, with the file context's `resource` and the
/// harness version it names.
pub(crate) fn record(
    stream: &str,
    block: u64,
    resource: BTreeMap<String, String>,
    signal: RawSignal,
) -> RawRecord {
    RawRecord {
        block,
        offset: 0,
        tenant_id: tenant(),
        stream: stream.parse().expect("a valid stream"),
        harness_version: resource
            .get(envelope::HARNESS_VERSION)
            .and_then(|version| version.parse().ok()),
        resource,
        host: None,
        signal,
    }
}

/// The header of a row `event_id` at `ts`, as the rollout normalizer writes it for one tenant.
pub(crate) fn header(event_id: EventId, ts: DateTime<Utc>) -> RowHeader {
    RowHeader {
        tenant_id: tenant(),
        event_id,
        ts,
        host: None,
        stream: ROLLOUT.parse().expect("a valid stream"),
        harness_version: None,
        normalizer_version: 1,
        raw_ref: RawRef {
            table: RawTable::Logs,
            block: 1,
            offset: 0,
        },
        attributes: BTreeMap::new(),
    }
}
