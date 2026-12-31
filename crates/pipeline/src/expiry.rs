//! After how many days without activity a session expires.

use std::time::{Duration, SystemTime};

use serde::Deserialize;
use thiserror::Error;

/// How long a session is kept after its last activity: 1 to 36,500 whole days.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "i64")]
pub struct SessionExpiry(u16);

impl SessionExpiry {
    /// A hundred years: a longer wait is a mistyped number, and never deletes anything.
    const DAYS_MAX: u16 = 36_500;

    /// The days.
    pub const fn days(self) -> u16 {
        self.0
    }

    /// The oldest last activity still kept at `now`: anything before it has expired.
    pub fn cutoff(self, now: SystemTime) -> SystemTime {
        now - Duration::from_hours(24) * u32::from(self.0)
    }
}

impl TryFrom<i64> for SessionExpiry {
    type Error = InvalidSessionExpiryError;

    fn try_from(days: i64) -> Result<Self, Self::Error> {
        u16::try_from(days)
            .ok()
            .filter(|days| (1..=Self::DAYS_MAX).contains(days))
            .map(Self)
            .ok_or(InvalidSessionExpiryError(days))
    }
}

/// A number of days no session can expire after.
#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "sessions can't be deleted after {0} days: set 1 to {max}, or remove the key to keep every session",
    max = SessionExpiry::DAYS_MAX
)]
pub struct InvalidSessionExpiryError(i64);
