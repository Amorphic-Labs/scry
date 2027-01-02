//! Every Usage figure uses the same grouping and aggregation as its metric.
//! Read the lines once per period and reuse them for all the groupings.

use crate::{
    Usage, UsageDimension, cache_read_share, calls, cost_estimated, sessions, tokens,
    unpriced_tokens,
};
use chrono::{DateTime, Utc};
use scry_query::{
    CalendarBucket, ColumnName, CompileError, MetricDef, MetricPage, MetricQuery, MetricRow,
    PAGE_SIZE_MAX, Page, PageSize, QueryShape, TimeRange, TimeZone,
};
use std::fmt;
use thiserror::Error;

/// One of the Usage page's headline figures, in the order the page shows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Figure {
    /// `usage.cost_estimated`.
    Spend,
    /// `scry.tokens`.
    Tokens,
    /// `usage.calls`.
    Calls,
    /// `usage.sessions`.
    Sessions,
    /// `usage.cache_read_share`.
    CacheHit,
    /// `usage.unpriced_tokens`, which [`Self::Spend`] leaves out.
    Unpriced,
}

impl Figure {
    /// Every figure, in the order the page shows them.
    pub const ALL: [Self; 6] = [
        Self::Spend,
        Self::Tokens,
        Self::Calls,
        Self::Sessions,
        Self::CacheHit,
        Self::Unpriced,
    ];

    /// The metric the figure shows, as the registry defines it.
    pub fn def(self) -> MetricDef {
        match self {
            Self::Spend => cost_estimated(),
            Self::Tokens => tokens(),
            Self::Calls => calls(),
            Self::Sessions => sessions(),
            Self::CacheHit => cache_read_share(),
            Self::Unpriced => unpriced_tokens(),
        }
    }

    /// Whether the figure's value adds across series, so its every-dimension answers regroup
    /// into any coarser one; a distinct count or a rate doesn't.
    fn is_additive(self) -> bool {
        self.def().values[0].is_additive
    }

    /// The dimensions the figure's `part` keeps, in its metric's order: every one, those every
    /// query must keep, or those and the one the part groups by.
    fn kept(self, part: Part) -> Box<[ColumnName]> {
        self.def()
            .dimensions
            .iter()
            .filter(|dimension| match part.kept_dimensions() {
                KeptDimensions::Every => true,
                KeptDimensions::Required => dimension.is_required,
                KeptDimensions::RequiredAnd(by) => {
                    dimension.is_required || dimension.name.as_str() == by.name()
                }
            })
            .map(|dimension| dimension.name.clone())
            .collect()
    }
}

/// One of a figure's answers over a period.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    /// Its series, keeping every dimension.
    Buckets,
    /// Its totals, keeping every dimension.
    Total,
    /// Its totals keeping only the dimensions its metric requires.
    Headline,
    /// Its series keeping only the dimensions its metric requires.
    Overall,
    /// Its series keeping the required dimensions and the harness.
    HarnessBuckets,
    /// Its totals keeping the required dimensions and the harness.
    HarnessTotal,
    /// Its series keeping the required dimensions and the model.
    ModelBuckets,
    /// Its totals keeping the required dimensions and the model.
    ModelTotal,
}

/// The dimensions a part keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeptDimensions {
    /// Every one its metric has.
    Every,
    /// Those its metric requires.
    Required,
    /// Those its metric requires, and this one.
    RequiredAnd(UsageDimension),
}

impl Part {
    /// Whether the part is a series, by the query's bucket, rather than totals over its range.
    fn is_series(self) -> bool {
        match self {
            Self::Buckets | Self::Overall | Self::HarnessBuckets | Self::ModelBuckets => true,
            Self::Total | Self::Headline | Self::HarnessTotal | Self::ModelTotal => false,
        }
    }

    /// The dimensions the part keeps.
    fn kept_dimensions(self) -> KeptDimensions {
        match self {
            Self::Buckets | Self::Total => KeptDimensions::Every,
            Self::Headline | Self::Overall => KeptDimensions::Required,
            Self::HarnessBuckets | Self::HarnessTotal => {
                KeptDimensions::RequiredAnd(UsageDimension::Harness)
            }
            Self::ModelBuckets | Self::ModelTotal => {
                KeptDimensions::RequiredAnd(UsageDimension::Model)
            }
        }
    }
}

/// The range a figure's answer covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    /// The page's range.
    Current,
    /// The range the page compares it with.
    Compared,
}

impl Period {
    /// Every period, the current one first.
    pub const ALL: [Self; 2] = [Self::Current, Self::Compared];
}

impl fmt::Display for Period {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Current => "current",
            Self::Compared => "compared",
        })
    }
}

/// The question the Usage page asks of its figures: each one's total and its series of `bucket`
/// cut in `time_zone`, over `range` and, when the page compares, over `compared` too.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FiguresQuery {
    /// The page's range.
    pub range: TimeRange,
    /// The range the page compares it with, if it compares.
    pub compared: Option<TimeRange>,
    /// The span of each series point.
    pub bucket: CalendarBucket,
    /// The zone whose calendar cuts the buckets.
    pub time_zone: TimeZone,
}

/// A figures query outside the calendar or bucket bounds.
///
/// A figure's metric refuses one of the period's queries ([`MetricDef::series_limit`]): a range
/// outside the calendar, a bucket wider than it, or a series of more buckets than it answers.
#[derive(Debug, PartialEq, Eq, Error)]
#[error("a figure's metric refuses its query over the {period} period")]
pub struct CompileFiguresError {
    /// The period whose range the query covers.
    pub period: Period,
    /// The query's shape. Each figure's series is checked before its totals, so a range outside
    /// the calendar names the series' tighter bounds.
    pub shape: QueryShape,
    /// Why the metric refuses it.
    #[source]
    pub source: CompileError,
}

/// The page's figures and the time of the first owned line.
#[derive(Clone, Debug, PartialEq)]
pub struct FiguresAnswer {
    /// Every figure's answers, in [`Figure::ALL`]'s order.
    pub figures: Vec<FigureAnswer>,
    /// When the tenant's earliest stored call line happened, whatever its batch, so a figure
    /// with nothing in the compared period can say whether scry held anything then; `None` when
    /// neither period holds a call.
    pub first_line_at: Option<DateTime<Utc>>,
}

/// One figure's answers.
#[derive(Clone, Debug, PartialEq)]
pub struct FigureAnswer {
    /// The figure.
    pub figure: Figure,
    /// Its answers over the page's range.
    pub current: PeriodAnswer,
    /// Its answers over the compared range; `None` when the page compares nothing.
    pub compared: Option<PeriodAnswer>,
}

/// A figure's answers over one period.
#[derive(Clone, Debug, PartialEq)]
pub struct PeriodAnswer {
    /// Its total per series over the period's range.
    pub total: QueryAnswer,
    /// Its series over the period's range, by the query's bucket.
    pub buckets: QueryAnswer,
    /// Its totals over the period's range, keeping only the dimensions its metric requires: one
    /// series per value of those, however many series `total` has, and none over a range with
    /// no calls.
    pub headline: QueryAnswer,
    /// For a figure whose value doesn't add, a distinct count or a rate, its answers keeping
    /// fewer dimensions, which no sum of its every-dimension series gives; `None` for one whose
    /// value adds, whose every-dimension series regroup into any of them.
    pub groupings: Option<Groupings>,
}

/// A figure's answers over one period keeping fewer dimensions than every one.
#[derive(Clone, Debug, PartialEq)]
pub struct Groupings {
    /// Its series keeping only the dimensions its metric requires: its line over every call,
    /// whose buckets, when it keeps no dimension, answer even over a range with no calls.
    pub overall: QueryAnswer,
    /// Its totals and series per harness, beside the required dimensions.
    pub harness: GroupedAnswer,
    /// Its totals and series per model, beside the required dimensions.
    pub model: GroupedAnswer,
}

/// A figure's totals and series keeping the same dimensions.
#[derive(Clone, Debug, PartialEq)]
pub struct GroupedAnswer {
    /// Its total per series over the period's range.
    pub total: QueryAnswer,
    /// Its series over the period's range, by the query's bucket.
    pub buckets: QueryAnswer,
}

/// A query to a figure's metric and every row of its answer.
#[derive(Clone, Debug, PartialEq)]
pub struct QueryAnswer {
    /// The query: totals or a series over the period's range, keeping the dimensions its part keeps
    /// (every one, the required ones, or those and the harness or the model), on the largest page.
    /// The rows hold every series of its answer, however many pages they take.
    pub query: MetricQuery,
    /// The rows, ordered as the metric's compiled query orders them, every page's in turn.
    pub rows: Vec<MetricRow>,
    /// Balances included in the range but absent from its dated points.
    pub undated: Vec<MetricRow>,
}

impl FiguresQuery {
    fn periods(&self) -> Vec<(Period, TimeRange)> {
        Period::ALL
            .into_iter()
            .filter_map(|period| match period {
                Period::Current => Some((period, self.range)),
                Period::Compared => self.compared.map(|range| (period, range)),
            })
            .collect()
    }

    /// The query to `figure`'s metric over `range` that its `part` answers, on the largest page.
    fn query(&self, figure: Figure, part: Part, range: TimeRange) -> MetricQuery {
        let group_by = (part.kept_dimensions() != KeptDimensions::Every).then(|| figure.kept(part));
        MetricQuery {
            range,
            shape: if part.is_series() {
                self.series()
            } else {
                QueryShape::Totals
            },
            filters: Box::new([]),
            group_by,
            page: Page {
                offset: 0,
                size: PageSize::new(PAGE_SIZE_MAX).expect("the largest page is a page"),
            },
        }
    }

    /// The series shape of every figure's series.
    fn series(&self) -> QueryShape {
        QueryShape::Series {
            bucket: self.bucket,
            time_zone: self.time_zone.clone(),
        }
    }

    /// The calendar and range shared by every figure in a period.
    pub fn series_query(&self, range: TimeRange) -> MetricQuery {
        self.query(Figure::Tokens, Part::Buckets, range)
    }

    /// All six metrics have the same calendar and point bounds.
    pub fn compile(&self) -> Result<(), CompileFiguresError> {
        for (period, range) in self.periods() {
            tokens()
                .series_limit(&self.series_query(range))
                .map_err(|source| CompileFiguresError {
                    period,
                    shape: self.series(),
                    source,
                })?;
        }
        Ok(())
    }

    /// Return all the series, including those beyond the first metric page.
    pub fn answer(
        &self,
        current: &Usage<'_>,
        compared: Option<&Usage<'_>>,
        first: Option<DateTime<Utc>>,
    ) -> FiguresAnswer {
        self.assemble(first, |figure, _, query| {
            let usage = if query.range == self.range {
                current
            } else {
                compared.expect("compared range")
            };
            usage.answer(&figure.def(), query, None)
        })
    }

    fn assemble(
        &self,
        first: Option<DateTime<Utc>>,
        read: impl Fn(Figure, Part, &MetricQuery) -> MetricPage,
    ) -> FiguresAnswer {
        let period_answer = |figure: Figure, range| {
            let answer = |part| {
                let query = self.query(figure, part, range);
                let MetricPage { rows, undated, .. } = read(figure, part, &query);
                QueryAnswer {
                    query,
                    rows,
                    undated,
                }
            };
            PeriodAnswer {
                total: answer(Part::Total),
                buckets: answer(Part::Buckets),
                headline: answer(Part::Headline),
                groupings: (!figure.is_additive()).then(|| Groupings {
                    overall: answer(Part::Overall),
                    harness: GroupedAnswer {
                        total: answer(Part::HarnessTotal),
                        buckets: answer(Part::HarnessBuckets),
                    },
                    model: GroupedAnswer {
                        total: answer(Part::ModelTotal),
                        buckets: answer(Part::ModelBuckets),
                    },
                }),
            }
        };
        let answers: Vec<FigureAnswer> = Figure::ALL
            .map(|figure| FigureAnswer {
                figure,
                current: period_answer(figure, self.range),
                compared: self.compared.map(|range| period_answer(figure, range)),
            })
            .into();

        let has_samples = answers.iter().any(|figure| {
            std::iter::once(&figure.current)
                .chain(&figure.compared)
                .any(|period| !period.total.rows.is_empty())
        });
        FiguresAnswer {
            figures: answers,
            first_line_at: first.filter(|_| has_samples),
        }
    }
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeDelta, Utc};
    use scry_query::test_util::time_zone;
    use scry_query::{CompileError, QueryShape, TimeRange};

    use super::{CompileFiguresError, Figure, FiguresAnswer, FiguresQuery, Part, Period};

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().expect("an RFC 3339 instant")
    }

    /// `hours` from `start`.
    fn hours_from(start: &str, hours: i64) -> TimeRange {
        TimeRange::new(at(start), at(start) + TimeDelta::hours(hours)).expect("a range")
    }

    fn hourly(range: TimeRange, compared: Option<TimeRange>) -> FiguresQuery {
        FiguresQuery {
            range,
            compared,
            bucket: "1h".parse().expect("a bucket"),
            time_zone: time_zone("UTC"),
        }
    }

    /// The figures by `bucket` over `range` in UTC, compared with `compared`.
    fn by(bucket: &str, range: TimeRange, compared: Option<TimeRange>) -> FiguresQuery {
        FiguresQuery {
            bucket: bucket.parse().expect("a bucket"),
            ..hourly(range, compared)
        }
    }

    // The page falls back to its widest bucket, a week, for a range of any length, and keeps a
    // `since` range's bucket as the range grows; the figures answer whatever bucket count each
    // figure's metric answers. A series counts its whole buckets and three more for the edges and
    // a daylight-saving change, so 1,997 hours by the hour is the most a period holds.
    #[test]
    fn a_period_compiles_up_to_the_metrics_bucket_bound_and_is_refused_past_it_by_name() {
        let start = "2026-11-01T00:00:00Z";
        let earlier = "2026-01-01T00:00:00Z";
        let weeks = |count: i64| hours_from("2024-12-01T00:00:00Z", 24 * 7 * count);
        let minutes = TimeRange::new(at("2026-11-07T09:00:00Z"), at("2026-11-07T10:38:00Z"))
            .expect("a range");
        for (query, refused) in [
            (by("1w", weeks(100), None), None),
            (by("1m", minutes, None), None),
            (
                by(
                    "1h",
                    hours_from(start, 1997),
                    Some(hours_from(earlier, 1997)),
                ),
                None,
            ),
            (
                by("1h", hours_from(start, 1998), None),
                Some(Period::Current),
            ),
            (
                by("1h", hours_from(start, 2), Some(hours_from(earlier, 1998))),
                Some(Period::Compared),
            ),
        ] {
            let compiled = query.compile();
            match refused {
                None => assert!(compiled.is_ok(), "{query:?}: {compiled:?}"),
                Some(period) => assert_eq!(
                    compiled.err(),
                    Some(CompileFiguresError {
                        period,
                        shape: query.series(),
                        source: CompileError::TooManyBuckets,
                    }),
                    "{query:?}"
                ),
            }
        }
    }

    #[test]
    fn a_compared_range_outside_the_calendar_names_its_period_and_the_series_bound() {
        let query = hourly(
            hours_from("2026-01-01T00:00:00Z", 24),
            Some(
                TimeRange::new(at("1969-12-31T00:00:00Z"), at("1970-01-01T12:00:00Z"))
                    .expect("a range"),
            ),
        );
        let Err(CompileFiguresError {
            period,
            shape,
            source,
        }) = query.compile()
        else {
            panic!("the compared range is refused");
        };
        assert_eq!(period, Period::Compared);
        assert!(matches!(shape, QueryShape::Series { .. }), "{shape:?}");
        // Five days' margin and one hour past 1970, the series' bound, not the totals'.
        assert_eq!(
            source,
            CompileError::RangeOutsideCalendar {
                earliest: at("1970-01-06T01:00:00Z"),
                latest: at("2106-02-07T06:28:15Z"),
            }
        );
    }

    #[test]
    fn calls_and_sessions_are_the_distinct_counts_their_figures_answer() {
        use scry_query::{CountedMetric, MetricSource};
        for (figure, measure) in [
            (Figure::Calls, CountedMetric::Calls),
            (Figure::Sessions, CountedMetric::Sessions),
        ] {
            assert_eq!(figure.def().source, MetricSource::Counted(measure));
        }
    }

    #[test]
    fn each_row_lands_in_the_answer_its_figure_period_and_part_name() {
        let query = hourly(
            hours_from("2026-11-01T00:00:00Z", 2),
            Some(hours_from("2026-10-31T22:00:00Z", 2)),
        );
        query.compile().expect("compiles");
        let FiguresAnswer {
            figures,
            first_line_at,
        } = query.assemble(Some(at("2026-10-13T00:00:00Z")), |figure, part, metric| {
            let position = Figure::ALL
                .iter()
                .position(|&f| f == figure)
                .expect("figure");
            let period = if metric.range == query.range { 1 } else { 2 };
            scry_query::MetricPage {
                rows: vec![scry_query::MetricRow {
                    start: metric.range.start(),
                    dimensions: Box::new([Some(format!("{position}-{period}-{part:?}"))]),
                    samples: 1,
                    values: Box::new([Some(1.0)]),
                }],
                undated: Vec::new(),
                next: None,
            }
        });
        assert_eq!(first_line_at, Some(at("2026-10-13T00:00:00Z")));
        assert_eq!(figures.len(), Figure::ALL.len());
        for (position, (figure, answer)) in Figure::ALL.iter().zip(&figures).enumerate() {
            assert_eq!(answer.figure, *figure);
            let compared = answer.compared.as_ref().expect("compared");
            let mut answers = Vec::new();
            for (period, period_answer) in [(1, &answer.current), (2, compared)] {
                answers.extend([
                    (period, Part::Total, &period_answer.total),
                    (period, Part::Buckets, &period_answer.buckets),
                    (period, Part::Headline, &period_answer.headline),
                ]);
                // Only a figure whose value doesn't add has the answers that keep fewer dimensions.
                assert_eq!(
                    period_answer.groupings.is_some(),
                    matches!(figure, Figure::Calls | Figure::Sessions | Figure::CacheHit),
                    "{figure:?}"
                );
                if let Some(groupings) = &period_answer.groupings {
                    answers.extend([
                        (period, Part::Overall, &groupings.overall),
                        (period, Part::HarnessBuckets, &groupings.harness.buckets),
                        (period, Part::HarnessTotal, &groupings.harness.total),
                        (period, Part::ModelBuckets, &groupings.model.buckets),
                        (period, Part::ModelTotal, &groupings.model.total),
                    ]);
                }
            }
            for (period, part, query_answer) in answers {
                let dimension = format!("{position}-{period}-{part:?}");
                assert_eq!(
                    query_answer
                        .rows
                        .iter()
                        .map(|row| row.dimensions[0].as_deref())
                        .collect::<Vec<_>>(),
                    [Some(dimension.as_str())]
                );
                assert_eq!(
                    matches!(query_answer.query.shape, QueryShape::Series { .. }),
                    matches!(
                        part,
                        Part::Buckets | Part::Overall | Part::HarnessBuckets | Part::ModelBuckets
                    ),
                    "{part:?}"
                );
                assert_eq!(
                    query_answer.query.group_by.is_some(),
                    !matches!(part, Part::Buckets | Part::Total),
                    "{part:?}"
                );
            }
        }
    }
}
