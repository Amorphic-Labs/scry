//! Read evidence for ownership independently of the conversation's rows.

use crate::RawRecord;
use scry_count::{CallLine, Tokens};
use scry_schema::{TokenBuckets, UncountedReason};

/// One record's contributions, empty for a record with nothing to count.
pub type CallReading = Result<Vec<CallLine>, UncountedReason>;

/// A log stream that can supply calls, including copies of other sessions' calls.
#[derive(Clone, Copy, Debug)]
pub struct CallStream {
    /// Name of the stream in the harness declaration.
    pub stream: &'static str,
    /// Replay all the harness's call streams when this changes.
    pub version: u32,
    /// Read one record with the context stamped on it in file order.
    pub read: fn(&RawRecord) -> CallReading,
}

/// Convert exclusive buckets and writes with no known lifetime, retaining a missing reading.
pub fn call_tokens(
    buckets: TokenBuckets,
    unspecified: Option<u64>,
) -> Result<Option<Tokens>, UncountedReason> {
    let counts = [
        buckets.input_uncached,
        buckets.cache_read,
        buckets.cache_write_5m,
        buckets.cache_write_1h,
        buckets.output,
        unspecified,
    ];
    if counts.iter().all(Option::is_none) {
        return Ok(None);
    }
    let mut tokens = Tokens::default();
    for (bucket, n) in tokens.0.iter_mut().zip(counts) {
        *bucket =
            u32::try_from(n.unwrap_or_default()).map_err(|_| UncountedReason::ImplausibleTokens)?;
    }
    Ok(Some(tokens))
}
