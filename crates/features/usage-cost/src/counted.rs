//! Project the winning lines onto the registry's dimensions. Group within each
//! cell first so every figure can reuse the same reading of a period.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use scry_count::{CallTable, CellView, Cost, CountedCall, Sum, TokenBucket};
use scry_query::{
    CountedMetric as Measure, MetricDef, MetricPage, MetricQuery, MetricRow, MetricSource,
    QueryShape, SortDirection, TimeRange,
};
use scry_schema::SessionId;

/// A calendar boundary in the database's time zone rules.
#[derive(serde::Deserialize)]
pub struct BucketStart {
    /// Start in UTC, possibly before the requested range.
    pub start: DateTime<Utc>,
}

/// Use exactly the same calendar as SQL metrics, including skipped and
/// repeated local hours. This query reads no usage data.
pub fn calendar(query: &MetricQuery) -> Option<scry_query::CompiledQuery<BucketStart>> {
    use scry_query::{CompiledQuery, RANGE_END_SQL, RANGE_START_SQL};
    let QueryShape::Series { bucket, time_zone } = &query.shape else {
        return None;
    };
    let grid = bucket.grid_sql(
        &format!("toUnixTimestamp64Nano({RANGE_START_SQL})"),
        &format!("toUnixTimestamp64Nano({RANGE_END_SQL})"),
    );
    Some(CompiledQuery::over(
        query.range,
        format!("SELECT arrayJoin({grid}) AS start ORDER BY start"),
        bucket.sql_params(time_zone).into(),
    ))
}

/// Attribution published with the count. Empty strings mean unknown.
#[derive(Clone, Copy, Default)]
pub struct Attribution<'a> {
    /// Harness owning the session.
    pub harness: &'a str,
    /// The account or installation.
    pub account: &'a str,
    /// Login or installation.
    pub account_kind: &'a str,
    /// The resolved person.
    pub person_id: &'a str,
    /// Billing evidence, or `unknown`.
    pub billing_kind: &'a str,
    /// Who started the turn.
    pub started_by: &'a str,
}

/// Lines of one period, split on the requested calendar boundaries.
pub struct Usage<'a> {
    grid: Vec<DateTime<Utc>>,
    records: Vec<Record<'a>>,
}

struct Record<'a> {
    bucket: Option<usize>,
    session: Option<SessionId>,
    session_id: String,
    iteration_of: Option<usize>,
    model: Cow<'a, str>,
    speed: &'a str,
    source: &'a str,
    class: Attribution<'a>,
    status: &'static str,
    counts: Counts,
}

#[derive(Default)]
struct Counts {
    sum: Sum,
    lines: u64,
    known: [u64; 6],
    token_samples: u64,
    unpriced_tokens: u64,
    unpriced_samples: u64,
    misses: u64,
    rebuild: Cost,
}

impl Counts {
    fn contribute(
        &self,
        measure: Measure,
        by_kind: bool,
        mut add: impl FnMut(&'static str, u64, u128, u64),
    ) {
        let c = self;
        let sum = c.sum;
        match measure {
            Measure::Tokens if by_kind => {
                for (i, kind) in TokenBucket::usage_columns().enumerate() {
                    add(kind, c.known[i], u128::from(sum.tokens[i]), 0);
                }
            }
            Measure::Tokens => {
                let tokens = sum
                    .tokens
                    .iter()
                    .zip(c.known)
                    .filter(|(_, n)| *n > 0)
                    .map(|(&n, _)| u128::from(n))
                    .sum();
                add("", c.token_samples, tokens, 0);
            }
            Measure::Calls => add("", sum.calls, 0, 0),
            Measure::Sessions | Measure::Coverage => add("", c.lines, 0, 0),
            Measure::Cost => add("", c.lines - sum.unpriced, sum.cost.0, 0),
            Measure::UnpricedTokens => {
                add("", c.unpriced_samples, u128::from(c.unpriced_tokens), 0);
            }
            Measure::CacheReadShare => {
                let [input, read, short, long, _, other] = sum.tokens;
                add(
                    "",
                    c.lines,
                    u128::from(read),
                    input + read + short + long + other,
                );
            }
            Measure::CacheMisses => add("", c.lines, u128::from(c.misses), 0),
            Measure::CacheRebuildCost => add("", c.lines, c.rebuild.0, 0),
        }
    }

    fn add(&mut self, line: CountedCall<'_>, selected: [bool; 6]) {
        self.sum += line.sum;
        if line.iteration_of.is_some() && line.cell.source.is_call() {
            self.sum.calls = 1;
        }
        self.lines += 1;
        let mut has_tokens = false;
        for (i, known) in line.known.into_iter().enumerate() {
            if known && selected[i] {
                self.known[i] += 1;
                has_tokens = true;
            }
        }
        self.token_samples += u64::from(has_tokens);
        if line.sum.unpriced > 0 {
            let tokens = line.sum.tokens.iter().sum::<u64>();
            self.unpriced_tokens += tokens;
            self.unpriced_samples += u64::from(tokens > 0);
        }
    }
}

impl<'a> Record<'a> {
    fn new(line: CountedCall<'a>, bucket: Option<usize>, class: Attribution<'a>) -> Self {
        let cell = line.cell;
        Self {
            bucket,
            session: Some(cell.session),
            session_id: cell.session.to_string(),
            iteration_of: line.iteration_of,
            model: Cow::Borrowed(cell.model.as_ref().map_or("", scry_schema::ModelId::as_str)),
            speed: cell.speed.map_or("", scry_schema::Speed::as_str),
            source: cell.source.as_str(),
            class,
            status: "",
            counts: Counts::default(),
        }
    }

    fn dimension(&self, name: &str, kind: &'static str) -> &str {
        match name {
            "model" => &self.model,
            "harness" => self.class.harness,
            "speed" => self.speed,
            "source" => self.source,
            "billing_kind" => self.class.billing_kind,
            "account" => self.class.account,
            "account_kind" => self.class.account_kind,
            "person_id" => self.class.person_id,
            "started_by" => self.class.started_by,
            "session_id" => &self.session_id,
            "status" => self.status,
            "kind" => kind,
            _ => unreachable!("checked usage dimension"),
        }
    }
}

fn bucket(grid: &[DateTime<Utc>], at: DateTime<Utc>) -> usize {
    grid.partition_point(|&start| start <= at).saturating_sub(1)
}

fn dated_bucket(
    grid: &[DateTime<Utc>],
    days: &[DateTime<Utc>],
    line: CountedCall<'_>,
) -> Option<usize> {
    // A running balance belongs to a day only if both readings fall on it.
    // The first midnight may precede the requested range.
    if !grid.is_empty() && line.cell.source != scry_schema::UsageSource::Recorded {
        line.cell.day_by(|quarter| {
            days.partition_point(|start| start.timestamp().div_euclid(900) <= quarter)
                .checked_sub(1)
        })?;
    }
    Some(bucket(grid, line.at))
}

/// Visit each request and its iterations together with whether its cache expired.
/// Earlier requests can refresh the cache even before the selected range.
pub fn visit_requests<'a>(
    table: &'a CallTable,
    sessions: impl Iterator<Item = SessionId>,
    range: TimeRange,
    mut visit: impl FnMut(&[CountedCall<'a>], bool),
) {
    for session in sessions {
        let calls = table.calls(session);
        let mut previous = None;
        // Calls with the same start have the same predecessor. None
        // of them can refresh the cache for another at that instant.
        for concurrent in calls.chunk_by(|a, b| a.at == b.at) {
            let missed = previous.is_some_and(|deadline| concurrent[0].at.timestamp() > deadline);
            for lines in concurrent
                .chunk_by(|a, b| a.iteration_of.is_some() && a.iteration_of == b.iteration_of)
            {
                let line = lines[0];
                if line.sum.calls == 0 || line.at >= range.end() {
                    continue;
                }
                let lifetime = if lines.iter().any(|l| l.sum.tokens[3] > 0) {
                    3600
                } else {
                    300
                };
                previous = Some(line.last_at.timestamp() + lifetime);
                if line.at < range.start() {
                    continue;
                }
                visit(lines, missed);
            }
        }
    }
}

impl<'a> Usage<'a> {
    /// Read every line once. A filter on kind must apply before counting the
    /// samples of a group that drops kind. Figures have no filters.
    pub fn read(
        table: &'a CallTable,
        query: &MetricQuery,
        grid: Vec<DateTime<Utc>>,
        days: &[DateTime<Utc>],
        attribution: impl Fn(&CellView) -> Attribution<'a>,
    ) -> Self {
        let kinds: BTreeSet<_> = query
            .filters
            .iter()
            .filter(|f| f.dimension.as_str() == "kind")
            .map(|f| f.value.as_str())
            .collect();
        let mut selected = [false; 6];
        for (kind, keep) in TokenBucket::usage_columns().zip(&mut selected) {
            *keep = kinds.is_empty() || kinds.contains(kind);
        }
        let range = query.range.start()..query.range.end();
        let mut records = Vec::<Record<'_>>::new();
        for cell in table.cells_in(range.clone()) {
            let mut current = None;
            let mut iterations = Vec::new();
            for line in cell.filter(|l| range.contains(&l.at)) {
                let index = dated_bucket(&grid, days, line);
                if line.iteration_of.is_some() {
                    let mut record = Record::new(line, index, attribution(line.cell));
                    record.counts.add(line, selected);
                    iterations.push(record);
                    continue;
                }
                if current != Some(index) {
                    records.push(Record::new(line, index, attribution(line.cell)));
                    current = Some(index);
                }
                records
                    .last_mut()
                    .expect("a group for the bucket")
                    .counts
                    .add(line, selected);
            }
            records.extend(iterations);
        }
        Self { grid, records }
    }

    /// Coverage and idle gaps are properties of requests, before filtering
    /// their iterations by model. A previous request can predate the range.
    pub fn requests(
        table: &'a CallTable,
        range: TimeRange,
        grid: Vec<DateTime<Utc>>,
        days: &[DateTime<Utc>],
        measure: Measure,
        attribution: impl Fn(&CellView) -> Attribution<'a>,
        aborted: impl Iterator<Item = (DateTime<Utc>, &'a str)>,
    ) -> Self {
        let mut records: Vec<Record<'_>> = Vec::new();
        visit_requests(table, table.sessions(), range, |lines, missed| {
            let line = lines[0];
            let index = dated_bucket(&grid, days, line);
            let class = attribution(line.cell);
            if measure == Measure::CacheRebuildCost {
                if missed && class.harness == "claude-code" {
                    for &part in lines.iter().filter(|l| l.sum.unpriced == 0) {
                        let mut record = Record::new(part, index, class);
                        record.counts.rebuild = part.cache_write_cost.expect("a priced line");
                        record.counts.lines = 1;
                        records.push(record);
                    }
                }
                return;
            }
            Self::add_request(&mut records, lines, index, class, measure, missed);
        });
        if measure == Measure::Coverage {
            for (at, harness) in aborted.filter(|(at, _)| (range.start()..range.end()).contains(at))
            {
                records.push(Record {
                    bucket: Some(bucket(&grid, at)),
                    session: None,
                    session_id: String::new(),
                    iteration_of: None,
                    model: Cow::Borrowed(""),
                    speed: "",
                    source: "",
                    class: Attribution {
                        harness,
                        ..Attribution::default()
                    },
                    status: "aborted",
                    counts: Counts {
                        lines: 1,
                        ..Counts::default()
                    },
                });
            }
        }
        Self { grid, records }
    }

    fn add_request(
        records: &mut Vec<Record<'a>>,
        lines: &[CountedCall<'a>],
        index: Option<usize>,
        class: Attribution<'a>,
        measure: Measure,
        missed: bool,
    ) {
        let line = lines[0];
        let unpriced = measure == Measure::Coverage && lines.iter().any(|l| l.sum.unpriced != 0);
        let status = if unpriced { "unpriced" } else { "priced" };
        let model = if unpriced && lines.len() > 1 {
            let models: BTreeSet<_> = lines
                .iter()
                .filter(|l| l.sum.unpriced != 0)
                .map(|l| {
                    l.cell
                        .model
                        .as_ref()
                        .map_or("", scry_schema::ModelId::as_str)
                })
                .collect();
            Cow::Owned(models.into_iter().collect::<Vec<_>>().join(", "))
        } else {
            let model = if unpriced {
                line.cell.model.as_ref()
            } else {
                line.call_model
            };
            Cow::Borrowed(model.map_or("", scry_schema::ModelId::as_str))
        };
        // These two measures only expose model, harness and status.
        // Keep a run together even when it spans several sessions.
        if let Some(last) = records.last_mut().filter(|last| {
            last.bucket == index
                && last.class.harness == class.harness
                && last.model == model
                && last.status == status
        }) {
            last.counts.lines += 1;
            last.counts.misses += u64::from(missed);
        } else {
            let mut record = Record::new(line, index, class);
            record.iteration_of = None;
            record.counts.lines = 1;
            record.counts.misses = u64::from(missed);
            record.status = status;
            record.model = model;
            records.push(record);
        }
    }

    /// One checked metric query, with an optional page limit. Figures need
    /// every series and so pass no limit.
    pub fn answer(&self, def: &MetricDef, query: &MetricQuery, limit: Option<u32>) -> MetricPage {
        let MetricSource::Counted(measure) = def.source else {
            unreachable!("a counted metric")
        };
        let dimensions: Vec<_> = def
            .kept_dimensions(query)
            .map(|d| d.name.as_str())
            .collect();
        let series = matches!(query.shape, QueryShape::Series { .. });
        let by_kind = dimensions.contains(&"kind");
        let mut groups = BTreeMap::<Vec<Label<'_>>, BTreeMap<Option<usize>, Total>>::new();
        if series && dimensions.is_empty() {
            groups.insert(Vec::new(), BTreeMap::new());
        }
        let mut filters = scry_query::DimensionFilter::by_dimension(&query.filters);
        // A token kind is selected before grouping so a call contributes at most one sample.
        filters.remove("kind");
        for row in &self.records {
            if !filters.iter().all(|(name, values)| {
                let label = row.dimension(name, "");
                !label.is_empty() && values.contains(label)
            }) {
                continue;
            }
            let add = |kind: &'static str, samples, amount, denominator| {
                if samples == 0 {
                    return;
                }
                let key = dimensions
                    .iter()
                    .map(|name| match row.dimension(name, kind) {
                        "" => Label::Unknown,
                        text => Label::Known(text),
                    })
                    .collect();
                let point = groups
                    .entry(key)
                    .or_default()
                    .entry(if series { row.bucket } else { Some(0) })
                    .or_default();
                point.add(row, samples, amount, denominator);
            };
            row.counts.contribute(measure, by_kind, add);
        }

        let mut groups: Vec<_> = groups.into_iter().collect();
        if let QueryShape::Table(order) = &query.shape {
            groups.sort_by(|(_, a), (_, b)| {
                let a = a[&Some(0)].value(measure);
                let b = b[&Some(0)].value(measure);
                match (a, b) {
                    (Some(a), Some(b)) => match order.direction {
                        SortDirection::Ascending => a.total_cmp(&b),
                        SortDirection::Descending => b.total_cmp(&a),
                    },
                    _ => b.is_some().cmp(&a.is_some()),
                }
            });
        }
        let merged = series && dimensions.is_empty();
        let offset = if merged {
            0
        } else {
            usize::try_from(query.page.offset).unwrap_or(usize::MAX)
        };
        let size = limit.map_or(usize::MAX, |n| n as usize);
        let next = (groups.len().saturating_sub(offset) > size).then(|| scry_query::Page {
            offset: query.page.offset + u64::from(limit.expect("limited page")),
            size: query.page.size,
        });
        let start = query.range.start();
        let starts = if series {
            self.grid.as_slice()
        } else {
            std::slice::from_ref(&start)
        };
        let mut rows = Vec::new();
        let mut undated = Vec::new();
        for (key, points) in groups.into_iter().skip(offset).take(size) {
            let row = |start, point: &Total| MetricRow {
                start,
                dimensions: key.iter().map(Label::text).collect(),
                samples: point.samples,
                values: Box::new([point.value(measure)]),
            };
            if let Some(point) = points.get(&None) {
                undated.push(row(start, point));
            }
            for (i, &start) in starts.iter().enumerate() {
                rows.push(row(
                    start,
                    points.get(&Some(i)).unwrap_or(&Total::default()),
                ));
            }
        }
        MetricPage {
            rows,
            undated,
            next,
        }
    }
}

// ClickHouse orders a nullable string after all the non-null strings.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Label<'a> {
    Known(&'a str),
    Unknown,
}

impl Label<'_> {
    fn text(&self) -> Option<String> {
        match self {
            Self::Known(s) => Some((*s).to_owned()),
            Self::Unknown => None,
        }
    }
}

#[derive(Default)]
struct Total {
    samples: u64,
    amount: u128,
    denominator: u64,
    sessions: u64,
    last_session: Option<SessionId>,
    iterations: BTreeSet<usize>,
}

impl Total {
    fn add(&mut self, row: &Record<'_>, samples: u64, amount: u128, denominator: u64) {
        // Cells arrive in session order. Only a request split across several
        // models can meet the same group twice.
        if self.last_session != row.session {
            self.last_session = row.session;
            self.sessions += 1;
            self.iterations.clear();
        }
        if row.iteration_of.is_none_or(|id| self.iterations.insert(id)) {
            self.samples += samples;
        }
        self.amount += amount;
        self.denominator += denominator;
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "the registry returns Float64 values, exact for integers below 2^53"
    )]
    fn value(&self, measure: Measure) -> Option<f64> {
        Some(match measure {
            Measure::Calls | Measure::Coverage => self.samples as f64,
            Measure::Sessions => self.sessions as f64,
            Measure::CacheReadShare if self.denominator == 0 => return None,
            Measure::CacheReadShare => self.amount as f64 / self.denominator as f64,
            Measure::Cost | Measure::CacheRebuildCost => Cost(self.amount).nano_usd() as f64,
            Measure::Tokens | Measure::UnpricedTokens | Measure::CacheMisses => self.amount as f64,
        })
    }
}

#[cfg(test)]
mod tests {
    use scry_count::{
        CallKey, CallLine, CallList, Held, LineOrigin, ModelCallLine, PriceBook, Tokens, count,
    };
    use scry_query::test_util::{column, metric_query};
    use scry_schema::{LlmCallId, UsageSource};
    use std::sync::Arc;

    use super::*;

    fn time(seconds: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + seconds, 0).expect("time")
    }

    fn call(id: u8, seconds: i64, readings: [Option<u64>; 6]) -> CallLine {
        CallLine {
            at: time(seconds),
            session: SessionId::from_bytes([7; 16]),
            holds: Held::Model(ModelCallLine {
                position: None,
                id: CallKey::Request {
                    call: LlmCallId::from_bytes([id; 16]),
                    message: 1,
                },
                tokens: Tokens::from_readings(readings).expect("counts"),
                model: Some("claude-haiku-5-5".parse().expect("model")),
                reasoning: 0,
                parts: Box::default(),
                is_finished: true,
                origin: LineOrigin::Own,
                source: UsageSource::Recorded,
                speed: None,
                service_tier: None,
                region: None,
            }),
        }
    }

    fn table(lines: Vec<CallLine>) -> CallTable {
        let mut list = CallList::new(lines[0].session);
        list.join(lines).expect("list");
        count(&[Arc::new(list)], PriceBook::built_in())
    }

    fn class<'a>(_: &CellView) -> Attribution<'a> {
        Attribution {
            harness: "claude-code",
            billing_kind: "metered",
            ..Attribution::default()
        }
    }

    #[test]
    fn a_filtered_zero_is_a_sample_and_a_missing_bucket_is_not() {
        let table = table(vec![
            call(1, 0, [None, Some(0), None, None, Some(5), None]),
            call(2, 1, [None, None, None, None, Some(7), None]),
        ]);
        let range = TimeRange::new(time(0), time(100)).expect("range");
        let mut query = metric_query(range, None, &[("kind", "cache_read")]);
        query.group_by = Some(Box::new([]));
        let usage = Usage::read(&table, &query, vec![], &[], class);
        let rows = usage.answer(&crate::tokens(), &query, None).rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].samples, 1);
        assert_eq!(rows[0].values[0], Some(0.0));
    }

    #[test]
    fn a_partial_session_keeps_bucket_edges_and_filters_before_ordering() {
        let table = table(vec![
            call(1, 0, [Some(50); 6]),
            call(2, 1, [Some(3), None, None, None, Some(7), None]),
            call(3, 60, [Some(1), None, None, None, Some(2), None]),
            call(4, 121, [Some(50); 6]),
        ]);
        let range = TimeRange::new(time(1), time(121)).expect("range");
        let mut query = metric_query(range, Some("1m"), &[("harness", "claude-code")]);
        query.group_by = Some(Box::new([]));
        let usage = Usage::read(
            &table,
            &query,
            vec![time(0), time(60), time(120)],
            &[time(0)],
            class,
        );
        let rows = usage.answer(&crate::tokens(), &query, None).rows;
        assert_eq!(
            rows.iter()
                .map(|r| (r.start, r.samples, r.values[0]))
                .collect::<Vec<_>>(),
            [
                (time(0), 1, Some(10.0)),
                (time(60), 1, Some(3.0)),
                (time(120), 0, Some(0.0)),
            ]
        );
        query.group_by = Some(Box::new([column("kind")]));
        for (direction, first) in [
            (SortDirection::Ascending, 4.0),
            (SortDirection::Descending, 9.0),
        ] {
            query.shape = QueryShape::Table(scry_query::TableOrder {
                value: column("tokens"),
                direction,
            });
            let page = usage.answer(&crate::tokens(), &query, Some(1));
            assert_eq!(page.rows[0].values[0], Some(first));
            assert!(page.next.is_some());
        }
        query.filters[0].value = "codex".into();
        assert_eq!(usage.answer(&crate::tokens(), &query, None).rows.len(), 0);
    }

    #[test]
    fn models_share_one_call_and_coverage_names_only_the_unpriced_models() {
        let mut request = call(1, 0, [None; 6]);
        let Held::Model(ref mut model) = request.holds else {
            unreachable!()
        };
        let tokens = Tokens::from([0, 0, 0, 0, 4, 0]);
        model.parts = ["z", "a", "z", "claude-haiku-5-5"]
            .map(|name| (Some(name.parse().expect("model")), tokens))
            .into();
        let table = table(vec![request]);
        let range = TimeRange::new(time(0), time(100)).expect("range");
        let mut query = metric_query(range, None, &[]);
        let usage = Usage::read(&table, &query, vec![], &[], class);
        query.group_by = Some(Box::new([]));
        for (def, value) in [
            (crate::calls(), 1.0),
            (crate::sessions(), 1.0),
            (crate::tokens(), 16.0),
        ] {
            let rows = usage.answer(&def, &query, None).rows;
            assert_eq!(rows[0].samples, 1);
            assert_eq!(rows[0].values[0], Some(value));
        }
        query.group_by = Some(Box::new([column("model")]));
        let calls = usage.answer(&crate::calls(), &query, Some(2));
        assert_eq!(calls.rows.len(), 2);
        query.page = calls.next.expect("third model");
        let last = usage.answer(&crate::tokens(), &query, Some(2));
        assert_eq!(last.rows[0].dimensions[0].as_deref(), Some("z"));
        assert_eq!(last.rows[0].samples, 1);
        assert_eq!(last.rows[0].values[0], Some(8.0));
        let usage = Usage::requests(
            &table,
            range,
            vec![],
            &[],
            Measure::Coverage,
            class,
            [(time(5), "codex")].into_iter(),
        );
        let rows = usage
            .answer(&crate::coverage(), &metric_query(range, None, &[]), None)
            .rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].dimensions[0].as_deref(), Some("aborted"));
        assert_eq!(rows[1].dimensions[1].as_deref(), Some("a, z"));
    }

    #[test]
    fn cache_lifetime_runs_from_the_last_line_even_before_the_range() {
        let short = [None, None, Some(10), None, None, None];
        let long = [None, None, None, Some(10), None, None];
        let table = table(vec![
            call(1, 0, short),
            call(1, 200, short),
            call(2, 500, long),
            call(3, 4100, short),
            call(4, 4401, short),
            call(5, 4401, short),
        ]);
        let range = TimeRange::new(time(500), time(4500)).expect("range");
        let query = metric_query(range, None, &[]);
        let gaps = Usage::requests(
            &table,
            range,
            vec![],
            &[],
            Measure::CacheMisses,
            class,
            std::iter::empty(),
        );
        let rows = gaps
            .answer(&crate::cache_misses_after_idle(), &query, None)
            .rows;
        assert_eq!(rows[0].samples, 4);
        assert_eq!(rows[0].values[0], Some(2.0));
        let rebuilds = Usage::requests(
            &table,
            range,
            vec![],
            &[],
            Measure::CacheRebuildCost,
            class,
            std::iter::empty(),
        );
        let rows = rebuilds
            .answer(&crate::cache_rebuild_cost(), &query, None)
            .rows;
        assert_eq!(rows[0].samples, 2);
        assert!(rows[0].values[0].is_some_and(|cost| cost > 0.0));
    }
}
