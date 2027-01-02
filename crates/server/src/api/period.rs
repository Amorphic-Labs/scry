//! A time range as a person or an agent writes one: each end a day, an age or an instant, and
//! either end left out. The tools and the exports take it; the API's lists take
//! [`RangeParams`](super::RangeParams).

use std::collections::BTreeMap;
use std::str::FromStr;

use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use scry_query::{CompiledQuery, Param, ParamValue, TimeRange, TimeZone};
use serde::Deserialize;
use thiserror::Error;
use utoipa::IntoParams;

use crate::metrics::invalid;
use crate::{App, Problem};

/// A range whose ends may be left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct Period {
    /// The start: an age such as `30d`, `12h` or `15m`, a day such as `2026-12-31` in the
    /// install's first time zone, or an RFC 3339 time with an offset; 30 days ago when absent.
    pub(crate) from: Option<String>,
    /// The end, in the same forms: a day counts in full, a time is excluded; now when absent.
    pub(crate) to: Option<String>,
}

/// One end of a [`Period`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bound {
    /// This long before now.
    Ago(TimeDelta),
    /// A calendar day.
    Day(NaiveDate),
    /// An instant.
    At(DateTime<Utc>),
}

/// Text that names no [`Bound`].
#[derive(Debug, Error, PartialEq, Eq)]
enum ParseBoundError {
    #[error(
        "not an age such as `7d`, a day such as `2026-12-31` or an RFC 3339 time with an offset"
    )]
    Form,
    #[error("a day outside {FIRST_DAY} to {LAST_DAY}, the ones that can be read")]
    Day,
}

/// The first and the last day a [`Bound`] names. ClickHouse's calendar holds them, and the day
/// after the last, whole in every time zone; it moves a day further out to its own first or last.
const FIRST_DAY: NaiveDate = NaiveDate::from_ymd_opt(1970, 1, 1).expect("a day");
const LAST_DAY: NaiveDate = NaiveDate::from_ymd_opt(2105, 12, 31).expect("a day");

impl FromStr for Bound {
    type Err = ParseBoundError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if let Ok(at) = DateTime::parse_from_rfc3339(text) {
            return Ok(Self::At(at.to_utc()));
        }
        if let Ok(day) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
            return if (FIRST_DAY..=LAST_DAY).contains(&day) {
                Ok(Self::Day(day))
            } else {
                Err(ParseBoundError::Day)
            };
        }
        let unit = match text.chars().last() {
            Some('m') => TimeDelta::minutes(1),
            Some('h') => TimeDelta::hours(1),
            Some('d') => TimeDelta::days(1),
            Some('w') => TimeDelta::weeks(1),
            _ => return Err(ParseBoundError::Form),
        };
        let count: u16 = text[..text.len() - 1]
            .parse()
            .map_err(|_| ParseBoundError::Form)?;
        Ok(Self::Ago(unit * i32::from(count)))
    }
}

impl Period {
    /// The range from `from`, else the start of `default`, to `to`, else its end, its days those
    /// of `time_zone` and its ages before `now`; refused when an end doesn't parse or the range is
    /// empty.
    pub(crate) async fn range(
        &self,
        app: &App,
        time_zone: &TimeZone,
        now: DateTime<Utc>,
        (default_from, default_to): (DateTime<Utc>, DateTime<Utc>),
    ) -> Result<TimeRange, Problem> {
        let bound = |name: &str, text: &Option<String>| -> Result<Option<Bound>, Problem> {
            text.as_deref()
                .map(|text| {
                    text.trim()
                        .parse()
                        .map_err(|err| invalid(format!("`{name}` is `{text}`, {err}")))
                })
                .transpose()
        };
        let from = bound("from", &self.from)?.unwrap_or(Bound::At(default_from));
        let to = bound("to", &self.to)?.unwrap_or(Bound::At(default_to));
        // The end of a day is the start of the next.
        let to = match to {
            Bound::Day(day) => Bound::Day(day.succ_opt().unwrap_or(day)),
            Bound::Ago(_) | Bound::At(_) => to,
        };
        let days: Vec<NaiveDate> = [from, to]
            .into_iter()
            .filter_map(|bound| match bound {
                Bound::Day(day) => Some(day),
                Bound::Ago(_) | Bound::At(_) => None,
            })
            .collect();
        let starts = day_starts(app, time_zone, &days).await?;
        let instant = |bound| match bound {
            Bound::Ago(age) => now.checked_sub_signed(age).unwrap_or(DateTime::UNIX_EPOCH),
            Bound::At(at) => at,
            Bound::Day(day) => starts.get(&day).copied().unwrap_or(DateTime::UNIX_EPOCH),
        };
        Ok(TimeRange::new(instant(from), instant(to))?)
    }
}

/// When one calendar day starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct DayStartRow {
    day: NaiveDate,
    start: DateTime<Utc>,
}

/// When each of `days` starts in `time_zone`. ClickHouse holds the zones' rules, so the days match
/// the buckets its queries cut.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
async fn day_starts(
    app: &App,
    time_zone: &TimeZone,
    days: &[NaiveDate],
) -> Result<BTreeMap<NaiveDate, DateTime<Utc>>, Problem> {
    if days.is_empty() {
        return Ok(BTreeMap::new());
    }
    let days = days.iter().map(ToString::to_string).collect();
    fetch_days(
        app,
        time_zone,
        "SELECT day, toDateTime64(toStartOfDay(toDateTime(concat(day, ' 12:00:00'), \
            {time_zone:String}), {time_zone:String}), 9, 'UTC') AS start \
         FROM (SELECT arrayJoin({days:Array(String)}) AS day) ORDER BY day",
        days,
    )
    .await
}

/// The calendar day each of `starts`, the starts of day buckets, begins in `time_zone`.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse placeholders, not format arguments"
)]
pub(crate) async fn days_of(
    app: &App,
    time_zone: &TimeZone,
    starts: impl Iterator<Item = DateTime<Utc>>,
) -> Result<BTreeMap<DateTime<Utc>, NaiveDate>, Problem> {
    let seconds: Box<[String]> = starts.map(|start| start.timestamp().to_string()).collect();
    if seconds.is_empty() {
        return Ok(BTreeMap::new());
    }
    let days = fetch_days(
        app,
        time_zone,
        "SELECT toString(toDate(start, {time_zone:String})) AS day, start \
         FROM (SELECT toDateTime64(toInt64(arrayJoin({days:Array(String)})), 9, 'UTC') AS start) \
         ORDER BY start",
        seconds,
    )
    .await?;
    Ok(days.into_iter().map(|(day, start)| (start, day)).collect())
}

/// The rows of `sql`, which reads `{days:Array(String)}` and `{time_zone:String}`.
async fn fetch_days(
    app: &App,
    time_zone: &TimeZone,
    sql: &str,
    days: Box<[String]>,
) -> Result<BTreeMap<NaiveDate, DateTime<Utc>>, Problem> {
    let query: CompiledQuery<DayStartRow> = CompiledQuery::new(
        sql.to_owned(),
        vec![
            Param::new("time_zone", ParamValue::Text(time_zone.as_str().to_owned())),
            Param::new("days", ParamValue::TextList(days)),
        ],
    );
    let rows = app
        .stores
        .clickhouse
        .fetch(&query)
        .await
        .map_err(Problem::internal)?;
    Ok(rows.into_iter().map(|row| (row.day, row.start)).collect())
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn a_bound_never_panics(text in any::<String>()) {
            let _ = text.parse::<Bound>();
        }
    }

    #[test]
    fn a_bound_is_an_age_a_day_or_an_instant() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 31).expect("a day");
        let at = "2026-12-31T08:00:00Z".parse().expect("a time");
        for (text, bound) in [
            ("15m", Some(Bound::Ago(TimeDelta::minutes(15)))),
            ("12h", Some(Bound::Ago(TimeDelta::hours(12)))),
            ("30d", Some(Bound::Ago(TimeDelta::days(30)))),
            ("2w", Some(Bound::Ago(TimeDelta::weeks(2)))),
            ("2026-12-31", Some(Bound::Day(day))),
            ("2026-12-31T00:00:00-08:00", Some(Bound::At(at))),
            ("2026-12-31T00:00:00", None),
            ("-1d", None),
            ("99999999d", None),
            ("7", None),
            ("é", None),
            ("", None),
        ] {
            assert_eq!(text.parse::<Bound>().ok(), bound, "{text}");
        }
    }

    #[test]
    fn a_day_the_calendar_doesnt_hold_is_refused_and_named() {
        for day in ["1970-01-01", "2105-12-31"] {
            assert!(day.parse::<Bound>().is_ok(), "{day}");
        }
        for day in ["9999-12-31", "2106-01-01", "1969-12-31", "0001-01-01"] {
            let refused = day.parse::<Bound>();
            assert_eq!(refused, Err(ParseBoundError::Day), "{day}");
        }
        assert_eq!(
            ParseBoundError::Day.to_string(),
            "a day outside 1970-01-01 to 2105-12-31, the ones that can be read"
        );
    }
}
