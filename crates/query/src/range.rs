//! Half-open time ranges, calendar buckets and time zones.

use std::collections::HashSet;
use std::num::NonZeroU32;
use std::str::FromStr;

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// `[start, end)`: every list, search and metric over telemetry takes one. The API names
/// the bounds `from` and `to`. Both fit `Int64` nanoseconds since the epoch, as the store binds
/// them ([`ParamValue::Instant`](crate::ParamValue::Instant)).
///
/// It serialises as its `start` and `end`, and reading one back checks them as
/// [`TimeRange::new`] does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "RangeBounds", into = "RangeBounds")]
pub struct TimeRange {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

/// A [`TimeRange`]'s bounds as serialised, before [`TimeRange::new`] checks them.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RangeBounds {
    start: DateTime<Utc>,
    end: DateTime<Utc>,
}

impl TryFrom<RangeBounds> for TimeRange {
    type Error = InvalidTimeRangeError;

    fn try_from(bounds: RangeBounds) -> Result<Self, Self::Error> {
        Self::new(bounds.start, bounds.end)
    }
}

impl From<TimeRange> for RangeBounds {
    fn from(range: TimeRange) -> Self {
        Self {
            start: range.start,
            end: range.end,
        }
    }
}

/// A time range a query can't use.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidTimeRangeError {
    /// The end isn't after the start.
    #[error("empty time range: `to` ({to}) must be after `from` ({from})")]
    Empty {
        /// The start.
        from: DateTime<Utc>,
        /// The end.
        to: DateTime<Utc>,
    },
    /// A bound that `Int64` nanoseconds since the epoch can't hold: before
    /// 1677-09-21T00:12:43.145224192Z or after 2262-04-11T23:47:16.854775807Z.
    #[error("time {instant} is outside what Int64 nanoseconds since the epoch hold")]
    OutOfRange {
        /// The bound.
        instant: DateTime<Utc>,
    },
}

impl TimeRange {
    /// The range from `start` up to, not including, `end`.
    pub fn new(start: DateTime<Utc>, end: DateTime<Utc>) -> Result<Self, InvalidTimeRangeError> {
        for instant in [start, end] {
            if instant.timestamp_nanos_opt().is_none() {
                return Err(InvalidTimeRangeError::OutOfRange { instant });
            }
        }
        if start < end {
            Ok(Self { start, end })
        } else {
            Err(InvalidTimeRangeError::Empty {
                from: start,
                to: end,
            })
        }
    }

    /// The first instant in the range.
    pub const fn start(&self) -> DateTime<Utc> {
        self.start
    }

    /// The first instant after the range.
    pub const fn end(&self) -> DateTime<Utc> {
        self.end
    }

    /// [`start`](Self::start) as nanoseconds since the epoch.
    pub fn start_ns(&self) -> i64 {
        nanoseconds(self.start)
    }

    /// [`end`](Self::end) as nanoseconds since the epoch.
    pub fn end_ns(&self) -> i64 {
        nanoseconds(self.end)
    }
}

/// `instant`, a bound [`TimeRange::new`] checked, as nanoseconds since the epoch.
fn nanoseconds(instant: DateTime<Utc>) -> i64 {
    instant
        .timestamp_nanos_opt()
        .expect("a range's bounds fit Int64 nanoseconds")
}

/// One point's span in a bucketed series: `count` calendar units in the query's time zone.
///
/// Parses from a count and a unit letter, such as `15m`, `1h`, `1d` or `2w`. A count of minutes
/// divides an hour and a count of hours divides a day ([`BucketUnit::counts`]); days and weeks
/// take any count. Buckets start where ClickHouse's `toStartOfInterval` puts them: minutes in
/// steps from the epoch, hours from each local midnight, a day at local midnight, so it lasts 23
/// to 25 hours across a daylight-saving change, and a week on a Monday. Several weeks are
/// counted in steps of that many weeks from Monday 1970-01-05, so each still starts on a Monday.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CalendarBucket {
    /// How many units one bucket spans.
    count: NonZeroU32,
    /// The calendar unit.
    unit: BucketUnit,
}

/// The calendar unit of a [`CalendarBucket`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BucketUnit {
    /// A minute.
    Minute,
    /// An hour.
    Hour,
    /// A day, from local midnight.
    Day,
    /// A week, from Monday's local midnight.
    Week,
}

impl BucketUnit {
    const ALL: [Self; 4] = [Self::Minute, Self::Hour, Self::Day, Self::Week];

    /// The ClickHouse interval keyword.
    pub(crate) const fn as_sql(self) -> &'static str {
        match self {
            Self::Minute => "MINUTE",
            Self::Hour => "HOUR",
            Self::Day => "DAY",
            Self::Week => "WEEK",
        }
    }

    /// The letter that names the unit in a bucket's text form.
    const fn letter(self) -> char {
        match self {
            Self::Minute => 'm',
            Self::Hour => 'h',
            Self::Day => 'd',
            Self::Week => 'w',
        }
    }

    /// The unit's plural name.
    const fn plural(self) -> &'static str {
        match self {
            Self::Minute => "minutes",
            Self::Hour => "hours",
            Self::Day => "days",
            Self::Week => "weeks",
        }
    }

    /// The counts a bucket of this unit may take, those that divide the next unit, so every
    /// bucket of a day or an hour has the same length outside a daylight-saving change; `None`
    /// for days and weeks, which take any count.
    pub const fn counts(self) -> Option<&'static [u32]> {
        match self {
            Self::Minute => Some(&[1, 2, 3, 4, 5, 6, 10, 12, 15, 20, 30]),
            Self::Hour => Some(&[1, 2, 3, 4, 6, 8, 12]),
            Self::Day | Self::Week => None,
        }
    }

    /// One unit's length outside a daylight-saving change.
    const fn nominal(self) -> TimeDelta {
        match self {
            Self::Minute => TimeDelta::minutes(1),
            Self::Hour => TimeDelta::hours(1),
            Self::Day => TimeDelta::days(1),
            Self::Week => TimeDelta::weeks(1),
        }
    }

    /// The longest one unit lasts in any time zone: a day across a daylight-saving change is 25
    /// hours.
    const fn longest(self) -> TimeDelta {
        match self {
            Self::Minute => TimeDelta::minutes(1),
            Self::Hour => TimeDelta::hours(1),
            Self::Day => TimeDelta::hours(25),
            Self::Week => TimeDelta::hours(7 * 24 + 1),
        }
    }
}

impl CalendarBucket {
    /// `count` buckets of `unit`; fails when `unit` doesn't take `count` ([`BucketUnit::counts`]).
    pub fn new(count: NonZeroU32, unit: BucketUnit) -> Result<Self, InvalidCalendarBucketError> {
        match unit.counts() {
            Some(counts) if !counts.contains(&count.get()) => {
                Err(InvalidCalendarBucketError::UnevenCount {
                    count: count.get(),
                    unit,
                })
            }
            _ => Ok(Self { count, unit }),
        }
    }

    /// How many units one bucket spans.
    pub const fn count(self) -> NonZeroU32 {
        self.count
    }

    /// The calendar unit.
    pub const fn unit(self) -> BucketUnit {
        self.unit
    }

    /// `count` times `span`, or `None` when that overflows.
    fn times(self, span: TimeDelta) -> Option<TimeDelta> {
        span.checked_mul(i32::try_from(self.count.get()).ok()?)
    }

    /// The longest one bucket lasts in any time zone, or `None` when that overflows.
    pub(crate) fn longest(self) -> Option<TimeDelta> {
        self.times(self.unit.longest())
    }

    /// One bucket's length outside a daylight-saving change, or `None` when that overflows.
    pub(crate) fn nominal(self) -> Option<TimeDelta> {
        self.times(self.unit.nominal())
    }
}

/// Text that isn't a calendar bucket.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidCalendarBucketError {
    /// Not a whole number of at least 1, then `m`, `h`, `d` or `w`.
    #[error("`{text}` is not a calendar bucket such as `15m`, `1h`, `1d` or `1w`")]
    Malformed {
        /// The text.
        text: Box<str>,
    },
    /// A count of minutes that doesn't divide an hour, or of hours that doesn't divide a day.
    #[error(
        "a bucket of {} counts {}, not {count}",
        unit.plural(),
        listed(unit.counts().unwrap_or_default())
    )]
    UnevenCount {
        /// The count.
        count: u32,
        /// The unit.
        unit: BucketUnit,
    },
}

/// `counts` as prose: `1, 2 or 3`.
fn listed(counts: &[u32]) -> String {
    let text: Vec<String> = counts.iter().map(u32::to_string).collect();
    match text.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    }
}

impl FromStr for CalendarBucket {
    type Err = InvalidCalendarBucketError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidCalendarBucketError::Malformed { text: s.into() };
        let (count, letter) = s
            .split_at_checked(s.len().saturating_sub(1))
            .ok_or_else(invalid)?;
        let unit = BucketUnit::ALL
            .into_iter()
            .find(|unit| letter.starts_with(unit.letter()))
            .ok_or_else(invalid)?;
        // `u32::from_str` takes a leading `+`, which a bucket doesn't.
        if !count.bytes().all(|b| b.is_ascii_digit()) {
            return Err(invalid());
        }
        let count = count.parse().map_err(|_| invalid())?;
        Self::new(count, unit)
    }
}

/// An IANA time zone the install configures and ClickHouse knows, such as `America/Los_Angeles`.
/// Only [`TimeZones`] names one, and the name reaches the SQL as a bound parameter.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TimeZone(Box<str>);

impl TimeZone {
    /// The zone's name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The time zones a metric query may cut its buckets in: the install's configured list, in its
/// order, each one ClickHouse knows, never empty. A query that names none takes the first.
///
/// Each zone ClickHouse reads holds its memory for the life of the server, so a query names only
/// these, never any zone ClickHouse knows.
#[derive(Debug)]
pub struct TimeZones(Box<[TimeZone]>);

/// A configured list of time zones that [`TimeZones`] can't hold.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidTimeZonesError {
    /// The list names no zone.
    #[error("the list of time zones names none")]
    Empty,
    /// The list names a zone twice.
    #[error("the list of time zones names `{name}` twice")]
    Duplicate {
        /// The zone's name.
        name: Box<str>,
    },
    /// The list names a zone ClickHouse doesn't know.
    #[error("`{name}` is not a time zone ClickHouse knows")]
    Unknown {
        /// The name.
        name: Box<str>,
    },
}

impl TimeZones {
    /// The zones `configured` names, in its order, once each is one of `known`, the zones
    /// ClickHouse knows (`system.time_zones`).
    pub fn new(configured: &[Box<str>], known: &[String]) -> Result<Self, InvalidTimeZonesError> {
        if configured.is_empty() {
            return Err(InvalidTimeZonesError::Empty);
        }
        let known: HashSet<&str> = known.iter().map(String::as_str).collect();
        let mut seen = HashSet::new();
        for name in configured {
            if !known.contains(&**name) {
                return Err(InvalidTimeZonesError::Unknown { name: name.clone() });
            }
            if !seen.insert(name) {
                return Err(InvalidTimeZonesError::Duplicate { name: name.clone() });
            }
        }
        Ok(Self(configured.iter().cloned().map(TimeZone).collect()))
    }

    /// The configured zone named `name`, if any.
    pub fn get(&self, name: &str) -> Option<TimeZone> {
        self.0.iter().find(|zone| zone.as_str() == name).cloned()
    }

    /// The zone a query takes when it names none: the list's first.
    pub fn first(&self) -> &TimeZone {
        self.0.first().expect("the list is never empty")
    }

    /// Every configured zone, in the list's order.
    pub fn iter(&self) -> impl Iterator<Item = &TimeZone> {
        self.0.iter()
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone as _;

    use super::*;

    #[test]
    fn range_is_half_open_and_not_empty() {
        let at = |h| {
            Utc.with_ymd_and_hms(2026, 1, 1, h, 0, 0)
                .single()
                .expect("a valid time")
        };
        assert!(TimeRange::new(at(1), at(2)).is_ok());
        assert!(TimeRange::new(at(2), at(2)).is_err());
        assert!(TimeRange::new(at(3), at(2)).is_err());
    }

    #[test]
    fn a_serialised_range_reads_back_only_if_it_is_valid() {
        let at = |h| {
            Utc.with_ymd_and_hms(2026, 1, 1, h, 0, 0)
                .single()
                .expect("a valid time")
        };
        let range = TimeRange::new(at(1), at(2)).expect("a range");
        let text = serde_json::to_string(&range).expect("serialises");
        assert_eq!(
            serde_json::from_str::<TimeRange>(&text).expect("reads back"),
            range
        );
        let empty = serde_json::json!({ "start": at(2), "end": at(1) });
        assert!(serde_json::from_value::<TimeRange>(empty).is_err());
    }

    #[test]
    fn range_bounds_fit_int64_nanoseconds() {
        let year = |y| {
            Utc.with_ymd_and_hms(y, 1, 1, 0, 0, 0)
                .single()
                .expect("a valid time")
        };
        assert!(TimeRange::new(year(1678), year(2262)).is_ok());
        assert_eq!(
            TimeRange::new(year(2026), year(2300)),
            Err(InvalidTimeRangeError::OutOfRange {
                instant: year(2300)
            })
        );
        assert_eq!(
            TimeRange::new(year(1000), year(2026)),
            Err(InvalidTimeRangeError::OutOfRange {
                instant: year(1000)
            })
        );
        assert!(
            TimeRange::new(
                DateTime::from_timestamp_nanos(i64::MIN),
                DateTime::from_timestamp_nanos(i64::MAX)
            )
            .is_ok()
        );
        assert!(TimeRange::new(DateTime::<Utc>::MIN_UTC, DateTime::<Utc>::MAX_UTC).is_err());
    }

    #[test]
    fn a_calendar_bucket_parses_from_a_count_and_a_unit_letter() {
        let bucket =
            |count, unit| CalendarBucket::new(NonZeroU32::new(count).expect("not zero"), unit);
        assert_eq!("15m".parse(), bucket(15, BucketUnit::Minute));
        assert_eq!("1h".parse(), bucket(1, BucketUnit::Hour));
        assert_eq!("1d".parse(), bucket(1, BucketUnit::Day));
        assert_eq!("2w".parse(), bucket(2, BucketUnit::Week));
        for text in [
            "",
            "h",
            "0h",
            "+1h",
            "-1h",
            "1 h",
            "1y",
            "4294967296m",
            "1hh",
            "1é",
        ] {
            assert!(text.parse::<CalendarBucket>().is_err(), "{text}");
        }
    }

    // Each count of a minute or hour bucket divides the next unit, so every bucket of an hour or
    // a day has one length; days and weeks take any count.
    #[test]
    fn a_minute_or_hour_buckets_count_divides_the_next_unit() {
        let parses = |text: &str| text.parse::<CalendarBucket>().is_ok();
        for minutes in 1..=60 {
            assert_eq!(
                parses(&format!("{minutes}m")),
                60 % minutes == 0 && minutes < 60,
                "{minutes}m"
            );
        }
        for hours in 1..=48 {
            assert_eq!(
                parses(&format!("{hours}h")),
                24 % hours == 0 && hours < 24,
                "{hours}h"
            );
        }
        for text in ["7d", "30d", "1000d", "3w", "52w"] {
            assert!(parses(text), "{text}");
        }
        assert_eq!(
            "7h".parse::<CalendarBucket>().map_err(|e| e.to_string()),
            Err("a bucket of hours counts 1, 2, 3, 4, 6, 8 or 12, not 7".to_owned())
        );
        assert_eq!(
            "45m".parse::<CalendarBucket>().map_err(|e| e.to_string()),
            Err(
                "a bucket of minutes counts 1, 2, 3, 4, 5, 6, 10, 12, 15, 20 or 30, not 45"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_time_zones_are_the_configured_ones_clickhouse_knows_in_their_order() {
        let known = ["UTC", "America/Los_Angeles", "Asia/Kathmandu"].map(str::to_owned);
        let names = |names: &[&str]| names.iter().map(|&n| n.into()).collect::<Vec<Box<str>>>();
        let zones = TimeZones::new(&names(&["America/Los_Angeles", "UTC"]), &known)
            .expect("both are known");
        let listed: Vec<&str> = zones.iter().map(TimeZone::as_str).collect();
        assert_eq!(listed, ["America/Los_Angeles", "UTC"]);
        assert_eq!(zones.first().as_str(), "America/Los_Angeles");
        assert_eq!(
            zones.get("UTC").map(|zone| zone.as_str().to_owned()),
            Some("UTC".to_owned())
        );
        // ClickHouse knows Kathmandu, but the install doesn't offer it.
        for name in ["Asia/Kathmandu", "Mars/Olympus", "", "utc", "{tz:String}"] {
            assert_eq!(zones.get(name), None, "{name}");
        }

        assert_eq!(
            TimeZones::new(&names(&["UTC", "Mars/Olympus"]), &known).map(|_| ()),
            Err(InvalidTimeZonesError::Unknown {
                name: "Mars/Olympus".into()
            })
        );
        assert_eq!(
            TimeZones::new(&names(&["UTC", "UTC"]), &known).map(|_| ()),
            Err(InvalidTimeZonesError::Duplicate { name: "UTC".into() })
        );
        assert_eq!(
            TimeZones::new(&[], &known).map(|_| ()),
            Err(InvalidTimeZonesError::Empty)
        );
    }

    proptest::proptest! {
        // It parses API input: a value or an error, never a panic.
        #[test]
        fn the_bucket_parser_never_panics(text in proptest::prelude::any::<String>()) {
            let _ = text.parse::<CalendarBucket>();
        }
    }
}
