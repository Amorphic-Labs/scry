//! The Usage page's headline figures in one read.
//!
//! The metric route answers one metric per request, so the page's twenty figure reads (each
//! figure's total and buckets over its range and the compared one) each read and priced the same
//! lines. [`FiguresQuery::compile`] reads them once over both ranges, and its answers equal what
//! each figure's metric answers for each of those queries; every other metric read stays on the
//! metric route. The statement reads `llm_usage_lines` as it is, with no table, projection or
//! materialized view of its own, and the tenant's earliest line from `core_llm_call_line`.

use std::fmt::{self, Write as _};

use chrono::{DateTime, Utc};
use scry_query::{
    CalendarBucket, CompileError, CompiledQuery, EmptyBucket, MetricDef, MetricQuery, MetricRow,
    PAGE_SIZE_MAX, Page, PageSize, Param, ParamValue, QueryShape, TENANT_SQL, TimeRange, TimeZone,
    TokenBucket, is_call_sql,
};
use serde::Deserialize;
use thiserror::Error;

use crate::{
    CALL_DIMENSIONS, COST_ESTIMATED_SQL, IS_PRICED_SQL, UsageDimension, bucket_tokens_sql,
    cache_read_share, cache_read_share_sql, calls, cost_estimated, has_tokens_sql, line_records,
    sessions, sum_sql, tokens, unpriced_tokens,
};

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
    /// Every figure, in the order the page shows them. A statement row names its figure by its
    /// position here.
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

    /// The parts the statement answers for the figure: every one for a figure whose value doesn't
    /// add, which can't be regrouped from its every-dimension answers, else those of
    /// [`Part::EVERY_FIGURE`].
    fn parts(self) -> impl Iterator<Item = Part> {
        let is_additive = self.is_additive();
        Part::ALL
            .into_iter()
            .filter(move |part| !is_additive || Part::EVERY_FIGURE.contains(part))
    }

    /// The dimensions the figure's `part` keeps, in its metric's order: every one, those every
    /// query must keep, or those and the one the part groups by.
    fn kept(self, part: Part) -> Vec<UsageDimension> {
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
            .map(|dimension| {
                CALL_DIMENSIONS
                    .into_iter()
                    .chain([UsageDimension::Kind])
                    .find(|known| known.name() == dimension.name.as_str())
                    .expect("a figure's metric carries only call dimensions and kind")
            })
            .collect()
    }

    /// The statement's answers for the figure's `part`, the figure at `position` in [`Self::ALL`],
    /// from one row of the grouping set the part keeps: each a tuple of `position`, the part's
    /// position in [`Part::ALL`], its dimension values padded to the call dimensions' count and
    /// `kind`, its samples and its value, kept when it has samples.
    fn answers_sql(self, position: usize, part: Part) -> Vec<String> {
        let kept = self.kept(part);
        let dimensions = |kind: Option<&str>| {
            let values: Vec<String> = kept
                .iter()
                .map(|&dimension| match kind {
                    Some(kind) if dimension == UsageDimension::Kind => {
                        format!("'{kind}'")
                    }
                    _ => format!("`{}`", dimension.name()),
                })
                .chain(std::iter::repeat_n("NULL".to_owned(), ROW_DIMENSIONS_MAX))
                .take(ROW_DIMENSIONS_MAX)
                .map(|value| format!("CAST({value} AS Nullable(String))"))
                .collect();
            format!("({})", values.join(", "))
        };
        let answer = |kind, calls: &str, value: &str| {
            // A call's lines share a timestamp. With every call dimension kept,
            // each call contributes at most one row per group in call_rows_sql.
            let samples = match kind {
                Some(_)
                    if CALL_DIMENSIONS
                        .iter()
                        .all(|dimension| kept.contains(dimension)) =>
                {
                    format!("sum({calls})")
                }
                _ => calls_sql(calls),
            };
            format!(
                "({position}, {}, {}, toUInt64({samples}), CAST({value} AS Nullable(Float64)))",
                part.position(),
                dimensions(kind)
            )
        };
        // Spend's and Cache hit's values are built with their metrics' own functions over the
        // sums `call_rows_sql` took of the line expressions those metrics sum; samples count the
        // records' calls.
        match self {
            Self::Spend => vec![answer(None, "priced_calls", &sum_sql("cost"))],
            // `scry.tokens` sums a record per bucket a line knows; a call row sums each bucket as
            // `bucket_tokens_sql` reads it, 0 where unknown, so the totals agree, and counts the
            // calls that know it, or for every bucket merged the calls that know any.
            Self::Tokens if kept.contains(&UsageDimension::Kind) => TokenBucket::usage_columns()
                .map(|kind| {
                    answer(
                        Some(kind),
                        &format!("`calls.{kind}`"),
                        &sum_sql(&format!("`tokens.{kind}`")),
                    )
                })
                .collect(),
            Self::Tokens => vec![answer(
                None,
                "`calls.tokens`",
                &sum_sql(
                    &TokenBucket::usage_columns()
                        .map(|kind| format!("`tokens.{kind}`"))
                        .collect::<Vec<_>>()
                        .join(" + "),
                ),
            )],
            // The metric's `toFloat64(uniqExact(llm_call_id))` over the lines that are calls' own.
            Self::Calls => vec![answer(
                None,
                "counted_calls",
                &format!("toFloat64({})", calls_sql("counted_calls")),
            )],
            // The metric's `toFloat64(uniqExact(session_id))` over the lines: the merge of the
            // call rows' exact session sets.
            Self::Sessions => vec![answer(None, "calls", "toFloat64(uniqExactMerge(sessions))")],
            Self::CacheHit => vec![answer(
                None,
                "calls",
                &cache_read_share_sql(
                    &format!("`tokens.{}`", TokenBucket::CacheRead.as_str()),
                    "prompt_token_count",
                ),
            )],
            Self::Unpriced => vec![answer(None, "unpriced_calls", &sum_sql("unpriced_tokens"))],
        }
    }

    /// The call dimensions the figure's `part` groups by: those it keeps, but `kind`, which its
    /// answers spell.
    fn grouping(self, part: Part) -> Vec<UsageDimension> {
        let kept = self.kept(part);
        CALL_DIMENSIONS
            .into_iter()
            .filter(|dimension| kept.contains(dimension))
            .collect()
    }
}

/// The most dimensions a figure keeps: the call dimensions and `kind`.
const ROW_DIMENSIONS_MAX: usize = CALL_DIMENSIONS.len() + 1;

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
    /// Every part, the series first, whose calendar bounds are the tightest. A statement row
    /// names its part by its position here.
    const ALL: [Self; 8] = [
        Self::Buckets,
        Self::Overall,
        Self::HarnessBuckets,
        Self::ModelBuckets,
        Self::Total,
        Self::Headline,
        Self::HarnessTotal,
        Self::ModelTotal,
    ];

    /// The parts every figure answers; the others only a figure whose value doesn't add has.
    const EVERY_FIGURE: [Self; 3] = [Self::Buckets, Self::Total, Self::Headline];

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

    /// The part's position in [`Self::ALL`].
    fn position(self) -> usize {
        Self::ALL
            .iter()
            .position(|&part| part == self)
            .expect("every part is in ALL")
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

/// When the reading tenant's stored calls begin and end.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallSpanRow {
    /// The earliest call line's time; null without a call.
    pub first_at: Option<DateTime<Utc>>,
    /// The latest one's; null without a call.
    pub last_at: Option<DateTime<Utc>>,
}

/// The span of the reading tenant's stored calls, one row, which narrows a range longer than a
/// series of days can answer to the part that holds any.
pub fn call_span() -> CompiledQuery<CallSpanRow> {
    CompiledQuery::new(
        format!(
            "SELECT minOrNull(ts) AS first_at, maxOrNull(ts) AS last_at \
             FROM core_llm_call_line WHERE {TENANT_SQL}"
        ),
        Vec::new(),
    )
}

/// A figures query the one statement can't answer.
///
/// A figure's metric refuses one of the period's queries ([`MetricDef::compile`]): a range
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

/// The figures' statement, and the query whose answers it reads.
#[must_use = "a compiled query does nothing until the store runs it"]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledFigures {
    /// The statement: one row per series of every answer, read whole.
    pub query: CompiledQuery<FigureRow>,
    question: FiguresQuery,
}

/// The statement's answers: every figure's, and when the tenant's first call line happened.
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
}

/// One row of the figures' statement: one series of one answer, every point filled.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FigureRow {
    /// The figure's position in [`Figure::ALL`].
    figure: u8,
    /// The period's position, from 1, in [`FiguresQuery::periods`].
    period: u8,
    /// The answer's position in [`Part::ALL`].
    part: u8,
    dimensions: Box<[Option<String>]>,
    starts: Box<[DateTime<Utc>]>,
    samples: Box<[u64]>,
    values: Box<[Option<f64>]>,
    /// When the tenant's earliest stored call line happened, the same on every row.
    first_line_at: DateTime<Utc>,
}

impl FiguresQuery {
    /// Each period the page reads, with its range, in [`Period::ALL`]'s order: the statement's
    /// arrays of ranges and grids hold them at these positions.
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
        let group_by = (part.kept_dimensions() != KeptDimensions::Every).then(|| {
            figure
                .kept(part)
                .into_iter()
                .map(|dimension| dimension.name().parse().expect("a plain identifier"))
                .collect()
        });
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

    /// The one statement that answers every figure's queries, over the span from the earliest
    /// period's start to the latest one's end.
    pub fn compile(&self) -> Result<CompiledFigures, CompileFiguresError> {
        let periods = self.periods();

        // Each figure's metric checks its own queries, the series' tighter calendar bounds first;
        // their statements aren't run.
        for &(period, range) in &periods {
            for figure in Figure::ALL {
                for part in figure.parts() {
                    let query = self.query(figure, part, range);
                    if let Err(source) = figure.def().compile(&query) {
                        return Err(CompileFiguresError {
                            period,
                            shape: query.shape,
                            source,
                        });
                    }
                }
            }
        }
        let span = periods
            .iter()
            .map(|&(_, range)| range)
            .reduce(|a, b| {
                TimeRange::new(a.start().min(b.start()), a.end().max(b.end()))
                    .expect("the hull of two ranges is a range")
            })
            .expect("the current period");

        // Each period's range and series grid, at its position.
        let mut params = self.bucket.sql_params(&self.time_zone).to_vec();
        let mut ranges = Vec::new();
        let mut grids = Vec::new();
        let mut in_periods = Vec::new();
        for (position, (_, range)) in (1..).zip(&periods) {
            let (start, end) = (
                format!("{{start_{position}:Int64}}"),
                format!("{{end_{position}:Int64}}"),
            );
            let (start_ts, end_ts) = (
                format!("fromUnixTimestamp64Nano({start}, 'UTC')"),
                format!("fromUnixTimestamp64Nano({end}, 'UTC')"),
            );
            ranges.push(format!("({start_ts}, {end_ts})"));
            in_periods.push(format!("(ts >= {start_ts} AND ts < {end_ts})"));
            grids.push(self.bucket.grid_sql(&start, &end));
            params.extend([
                Param::new(
                    &format!("start_{position}"),
                    ParamValue::Int64(range.start_ns()),
                ),
                Param::new(
                    &format!("end_{position}"),
                    ParamValue::Int64(range.end_ns()),
                ),
            ]);
        }
        let sql = format!(
            "WITH [{ranges}] AS `figures.ranges`, [{grids}] AS `figures.grids` {}",
            figures_sql(self.bucket, &in_periods.join(" OR ")),
            ranges = ranges.join(", "),
            grids = grids.join(", "),
        );
        Ok(CompiledFigures {
            query: CompiledQuery::over(span, sql, params),
            question: self.clone(),
        })
    }
}

impl CompiledFigures {
    /// The statement's answer from `rows`: every figure's answers, in [`Figure::ALL`]'s order, and
    /// the tenant's first line.
    pub fn answer(&self, rows: Vec<FigureRow>) -> FiguresAnswer {
        let question = &self.question;
        let period_answer = |figure: Figure, range| {
            let empty = |part| QueryAnswer {
                query: question.query(figure, part, range),
                rows: Vec::new(),
            };
            PeriodAnswer {
                total: empty(Part::Total),
                buckets: empty(Part::Buckets),
                headline: empty(Part::Headline),
                groupings: (!figure.is_additive()).then(|| Groupings {
                    overall: empty(Part::Overall),
                    harness: GroupedAnswer {
                        total: empty(Part::HarnessTotal),
                        buckets: empty(Part::HarnessBuckets),
                    },
                    model: GroupedAnswer {
                        total: empty(Part::ModelTotal),
                        buckets: empty(Part::ModelBuckets),
                    },
                }),
            }
        };
        let mut answers: Vec<FigureAnswer> = Figure::ALL
            .map(|figure| FigureAnswer {
                figure,
                current: period_answer(figure, question.range),
                compared: question.compared.map(|range| period_answer(figure, range)),
            })
            .into();
        let periods = question.periods();
        // Every row carries the same first line, but a series that keeps no dimension has a row
        // over a period with no calls, so only a row with a call names it.
        let first_line_at = rows
            .iter()
            .find(|row| row.samples.iter().any(|&samples| samples > 0))
            .map(|row| row.first_line_at);
        for row in rows {
            let FigureRow {
                figure,
                period,
                part,
                dimensions,
                starts,
                samples,
                values,
                first_line_at: _,
            } = row;
            let answer = answers
                .get_mut(usize::from(figure))
                .expect("the statement answers only the figures it was compiled for");
            let (period, _) = usize::from(period)
                .checked_sub(1)
                .and_then(|position| periods.get(position))
                .expect("the statement answers only the periods it was compiled for");
            let period_answer = match period {
                Period::Current => &mut answer.current,
                Period::Compared => answer
                    .compared
                    .as_mut()
                    .expect("the statement answers the compared period only when it is read"),
            };
            let part = *Part::ALL
                .get(usize::from(part))
                .expect("the statement answers only the parts it was compiled for");
            let PeriodAnswer {
                total,
                buckets,
                headline,
                groupings,
            } = period_answer;
            let part_answer = match (part, groupings.as_mut()) {
                (Part::Buckets, _) => buckets,
                (Part::Total, _) => total,
                (Part::Headline, _) => headline,
                (Part::Overall, Some(groupings)) => &mut groupings.overall,
                (Part::HarnessBuckets, Some(groupings)) => &mut groupings.harness.buckets,
                (Part::HarnessTotal, Some(groupings)) => &mut groupings.harness.total,
                (Part::ModelBuckets, Some(groupings)) => &mut groupings.model.buckets,
                (Part::ModelTotal, Some(groupings)) => &mut groupings.model.total,
                (_, None) => panic!("the statement answers a grouping only for a figure with them"),
            };
            part_answer
                .rows
                .extend(starts.iter().zip(samples).zip(values).map(
                    |((&start, samples), value)| MetricRow {
                        start,
                        dimensions: dimensions.clone(),
                        samples,
                        values: Box::new([value]),
                    },
                ));
        }
        FiguresAnswer {
            figures: answers,
            first_line_at,
        }
    }
}

/// The statement's body after its `WITH`: the lines in either period, `in_periods`, read once
/// ([`call_rows_sql`]), counted by each grouping set the figures keep ([`grouped_sql`]), and
/// spread into each figure's series, every bucket filled. Each row also carries the tenant's
/// earliest stored line, read from the table, since `llm_usage_lines` reads only the periods.
fn figures_sql(bucket: CalendarBucket, in_periods: &str) -> String {
    let dimension_counts = Figure::ALL
        .map(|figure| {
            let counts = Part::ALL.map(|part| figure.kept(part).len().to_string());
            format!("[{}]", counts.join(", "))
        })
        .join(", ");
    let gaps = Figure::ALL
        .map(|figure| (figure.def().values[0].empty_bucket == EmptyBucket::Gap).to_string())
        .join(", ");
    let series_parts = Part::ALL
        .into_iter()
        .filter(|part| part.is_series())
        .map(|part| part.position().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let key = (1..=ROW_DIMENSIONS_MAX)
        .map(|n| format!("key.{n}"))
        .collect::<Vec<_>>()
        .join(", ");
    // A series that keeps no dimension is one group, which the metric answers as empty buckets
    // over a period with no calls, so each period gets a row of no samples for each one.
    let dimensionless_series = Figure::ALL
        .into_iter()
        .enumerate()
        .flat_map(|(position, figure)| {
            figure
                .parts()
                .filter(move |&part| part.is_series() && figure.kept(part).is_empty())
                .map(move |part| format!("({position}, {})", part.position()))
        })
        .collect::<Vec<_>>()
        .join(", ");
    let no_key = ["CAST(NULL AS Nullable(String))"; ROW_DIMENSIONS_MAX].join(", ");
    // Each answer's points are placed at their bucket's index in its period's grid, every other
    // bucket empty; a totals answer's one point starts at its period's start.
    format!(
        "SELECT figure, period, part, dimensions, starts, samples, values, \
            (SELECT min(ts) FROM core_llm_call_line WHERE {TENANT_SQL}) AS first_line_at FROM ( \
         SELECT figure, period, part, part IN ({series_parts}) AS is_series, \
            arraySlice([{key}], 1, [{dimension_counts}][figure + 1][part + 1]) AS dimensions, \
            if(is_series, arrayMap(start -> toDateTime64(start, 9, 'UTC'), `figures.grids`[period]), \
                [`figures.ranges`[period].1]) AS starts, \
            arrayResize(groupArrayInsertAtIf((samples_of_bucket, value_of_bucket), \
                toUInt32(if(is_series, bucket, 1) - 1), samples_of_bucket > 0), length(starts)) \
                AS points, \
            arrayMap(point -> point.1, points) AS samples, \
            arrayMap(point -> if([{gaps}][figure + 1], point.2, ifNull(point.2, 0)), points) \
                AS values \
         FROM (SELECT period, bucket, answer.1 AS figure, answer.2 AS part, answer.3 AS key, \
                answer.4 AS samples_of_bucket, answer.5 AS value_of_bucket \
               FROM ({grouped}) ARRAY JOIN answers AS answer WHERE answer.4 > 0 \
               UNION ALL SELECT period, toUInt64(1) AS bucket, dimensionless.1 AS figure, \
                dimensionless.2 AS part, ({no_key}) AS key, toUInt64(0) AS samples_of_bucket, \
                CAST(NULL AS Nullable(Float64)) AS value_of_bucket \
               FROM (SELECT arrayJoin(range(1, length(`figures.ranges`) + 1)) AS period) \
               ARRAY JOIN [{dimensionless_series}] AS dimensionless) \
         GROUP BY figure, period, part, key \
         ORDER BY figure, period, part, key)",
        grouped = grouped_sql(&call_rows_sql(bucket, in_periods)),
    )
}

/// The lines in either period, `in_periods`, kept in every period they fall in, as rows by
/// period, bucket and call dimensions: the calls' count, the count of those with an estimate, of
/// those with each token bucket and of those with any, the set of their sessions, and the lines'
/// cost, token and prompt token sums, and both for the tokens without an estimate.
///
/// Every call dimension but the model is the call's own, and a call's lines share its `ts`. A
/// call of one line (`line_count = 1`) is its group's only line from that call, since one
/// generation stores a line once, so its line counts it; a call of several lines, a Claude Code
/// call's iterations, keeps a row of its own per model, named by its id (`call`), so a grouping
/// set that merges models counts it once ([`calls_sql`]).
fn call_rows_sql(bucket: CalendarBucket, in_periods: &str) -> String {
    let kinds = TokenBucket::usage_columns().collect::<Vec<_>>();
    let calls_where =
        |condition: &str| format!("if(call IS NULL, countIf({condition}), max({condition}))");
    let mut kind_columns = String::new();
    for kind in &kinds {
        write!(
            kind_columns,
            ", sum({}) AS `tokens.{kind}`, {} AS `calls.{kind}`",
            bucket_tokens_sql(kind),
            calls_where(&has_tokens_sql(kind))
        )
        .expect("writes to a String");
    }
    let has_any_tokens = kinds
        .iter()
        .copied()
        .map(has_tokens_sql)
        .collect::<Vec<_>>()
        .join(" OR ");
    let all_tokens = kinds
        .iter()
        .copied()
        .map(bucket_tokens_sql)
        .collect::<Vec<_>>()
        .join(" + ");
    let measures = format!(
        "session_id AS line_session_id, line_count, cost_estimated_nano_usd, {}, prompt_tokens",
        kinds.join(", ")
    );
    format!(
        "SELECT period, indexOfAssumeSorted(`figures.grids`[period], {bucket_start}) AS bucket, \
            {dimensions}, if(line_count > 1, sample, NULL) AS call, \
            if(call IS NULL, count(), 1) AS calls, {counted_calls} AS counted_calls, \
            {priced_calls} AS priced_calls, \
            uniqExactState(line_session_id) AS sessions, \
            sum({COST_ESTIMATED_SQL}) AS cost{kind_columns}, \
            {calls_with_tokens} AS `calls.tokens`, sum(prompt_tokens) AS prompt_token_count, \
            sumIf({all_tokens}, NOT ({IS_PRICED_SQL})) AS unpriced_tokens, \
            {unpriced_calls} AS unpriced_calls \
         FROM ({records} WHERE {in_periods}) \
         ARRAY JOIN arrayFilter(period -> ts >= `figures.ranges`[period].1 \
            AND ts < `figures.ranges`[period].2, range(1, length(`figures.ranges`) + 1)) AS period \
         GROUP BY period, bucket, {dimensions}, call \
         HAVING throwIf(bucket = 0 AND count() > 0, \
            'a bucket start is missing from the series grid') = 0",
        bucket_start = bucket.start_sql("ts"),
        dimensions = call_dimensions_sql(),
        // A dimension's column is nullable, and no count is.
        counted_calls = calls_where(&format!("ifNull({}, 0)", is_call_sql("source"))),
        priced_calls = calls_where(IS_PRICED_SQL),
        calls_with_tokens = calls_where(&format!("({has_any_tokens})")),
        unpriced_calls = calls_where(&format!("(NOT ({IS_PRICED_SQL}) AND {all_tokens} > 0)")),
        records = line_records(&CALL_DIMENSIONS, &measures),
    )
}

/// `call_rows` grouped by each distinct grouping set a figure's part keeps: its call dimensions,
/// and the bucket for a series. Each row's `answers` are the answers ([`Figure::answers_sql`]) of
/// every figure's part that keeps its set.
fn grouped_sql(call_rows: &str) -> String {
    let mut groupings: Vec<GroupingSet> = Vec::new();
    for (position, figure) in Figure::ALL.into_iter().enumerate() {
        for part in figure.parts() {
            let (is_series, grouping) = (part.is_series(), figure.grouping(part));
            let answers = figure.answers_sql(position, part);
            match groupings
                .iter_mut()
                .find(|set| set.is_series == is_series && set.grouping == grouping)
            {
                Some(set) => set.answers.extend(answers),
                None => groupings.push(GroupingSet {
                    is_series,
                    grouping,
                    answers,
                }),
            }
        }
    }
    let mut sets = Vec::new();
    let mut branches = Vec::new();
    for GroupingSet {
        is_series,
        grouping,
        answers,
    } in &groupings
    {
        // `grouping` names a set by a bit per left-out argument, the last argument lowest
        // (ClickHouse's standard `force_grouping_standard_compatibility`).
        let left_out = std::iter::once(!is_series)
            .chain(CALL_DIMENSIONS.map(|dimension| !grouping.contains(&dimension)))
            .fold(0_u32, |mask, is_left_out| {
                (mask << 1) | u32::from(is_left_out)
            });
        let set = std::iter::once("period")
            .chain(is_series.then_some("bucket"))
            .chain(grouping.iter().map(|dimension| dimension.name()))
            .map(|column| format!("`{column}`"))
            .collect::<Vec<_>>()
            .join(", ");
        sets.push(format!("({set})"));
        branches.push(format!(
            "grouping_set = {left_out}, [{}]",
            answers.join(", ")
        ));
    }
    format!(
        "SELECT period, bucket, grouping(bucket, {dimensions}) AS grouping_set, \
            multiIf({branches}, []) AS answers \
         FROM ({call_rows}) GROUP BY GROUPING SETS ({sets})",
        dimensions = call_dimensions_sql(),
        branches = branches.join(", "),
        sets = sets.join(", "),
    )
}

/// One grouping set of [`grouped_sql`]: whether it keeps the bucket, the call dimensions it keeps,
/// and the answers of every figure's part that keeps them.
struct GroupingSet {
    is_series: bool,
    grouping: Vec<UsageDimension>,
    answers: Vec<String>,
}

/// The distinct calls a group's call rows count in `calls`, one of [`call_rows_sql`]'s call
/// counts: a row of one-line calls counts each once, and a call of several lines counts once
/// however many of the group's rows, one per model, hold it.
fn calls_sql(calls: &str) -> String {
    format!("sumIf({calls}, call IS NULL) + uniqExactIf(call, {calls} > 0)")
}

/// The call dimensions' columns, in order, as a list.
fn call_dimensions_sql() -> String {
    CALL_DIMENSIONS
        .map(|dimension| format!("`{}`", dimension.name()))
        .join(", ")
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, TimeDelta, Utc};
    use scry_query::test_util::time_zone;
    use scry_query::{CompileError, QueryShape, TimeRange};

    use super::{
        CompileFiguresError, Figure, FigureRow, FiguresAnswer, FiguresQuery, Part, Period,
    };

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

    // Calls and Sessions answer from call counts and session sets, not from their metrics' value
    // SQL, so a change to either metric's value has to change its figure's answer too.
    #[test]
    fn calls_and_sessions_are_the_distinct_counts_their_figures_answer() {
        for (figure, value) in [
            (Figure::Calls, "toFloat64(uniqExact(llm_call_id))"),
            (Figure::Sessions, "toFloat64(uniqExact(session_id))"),
        ] {
            assert_eq!(&*figure.def().values[0].sql, value, "{figure:?}");
        }
    }

    // A row names its figure by position in `Figure::ALL`, its period by position, from 1, among
    // the periods read, and its part by position in `Part::ALL`.
    #[test]
    fn each_row_lands_in_the_answer_its_figure_period_and_part_name() {
        let compiled = hourly(
            hours_from("2026-11-01T00:00:00Z", 2),
            Some(hours_from("2026-10-31T22:00:00Z", 2)),
        )
        .compile()
        .expect("compiles");
        let row = |figure: usize, period: u8, part: Part| FigureRow {
            figure: u8::try_from(figure).expect("a position"),
            period,
            part: u8::try_from(part.position()).expect("a position"),
            dimensions: Box::new([Some(format!("{figure}-{period}-{part:?}"))]),
            starts: Box::new([at("2026-11-01T00:00:00Z")]),
            samples: Box::new([1]),
            values: Box::new([Some(1.0)]),
            first_line_at: at("2026-10-13T00:00:00Z"),
        };
        let rows = Figure::ALL
            .into_iter()
            .enumerate()
            .flat_map(|(position, figure)| {
                [1, 2].into_iter().flat_map(move |period| {
                    figure.parts().map(move |part| row(position, period, part))
                })
            })
            .collect();
        let FiguresAnswer {
            figures,
            first_line_at,
        } = compiled.answer(rows);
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
