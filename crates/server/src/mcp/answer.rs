//! A tool's answer: the body its REST route answers, plus a link to the same view in scry, what
//! it cost and, when it had to be shortened to fit the client's budget, what it dropped.

use std::fmt::Write as _;
use std::time::Duration;
use std::{io, mem};

use axum::http::header::HOST;
use axum::http::uri::Authority;
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use rmcp::model::{CallToolResult, JsonObject};
use scry_query::TimeRange;
use serde::Serialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use utoipa::ToSchema;

use super::tools::object;
use crate::metrics::MetricRequest;
use crate::monitors::ReadStatsBody;
use crate::{Problem, ProblemKind};

/// The most bytes of JSON one answer carries: under Claude Code's 25,000-token cap on a tool's
/// answer. A client shows its model the text mirror or the structured content, each this size.
pub(super) const ANSWER_BYTES_MAX: usize = 80_000;

/// The bytes a cut keeps free for the sentence that says what it dropped.
const CUT_NOTE_BYTES_MAX: usize = 512;

/// The key under which a faceted page counts its filters' values.
const FACETS_KEY: &str = "facets";

/// The fields every answer adds to its route's body.
#[derive(Debug, Serialize, ToSchema)]
pub(super) struct AnswerFields {
    /// The view in scry that shows the same thing; null where none does.
    #[schema(required = true)]
    app_url: Option<String>,
    /// What the answer cost.
    #[schema(inline)]
    cost: Cost,
    /// What the answer dropped to fit its byte budget, and how to read the rest; null when it
    /// holds everything.
    #[schema(required = true)]
    cut: Option<String>,
}

/// What an answer cost.
#[derive(Debug, Serialize, ToSchema)]
struct Cost {
    /// How long the tool took, in milliseconds.
    elapsed_ms: u64,
    /// The rows ClickHouse read for the answer; null where no single ClickHouse query made it.
    #[schema(required = true)]
    rows_read: Option<u64>,
    /// The bytes ClickHouse read for the answer, uncompressed; null where no single ClickHouse
    /// query made it.
    #[schema(required = true)]
    bytes_read: Option<u64>,
}

/// What a tool answered, before its link, cost and budget are added.
#[derive(Debug)]
pub(super) struct Answer {
    pub(super) usage: Option<crate::counter::UsageRead>,
    /// The body its REST route answers.
    body: JsonObject,
    /// The web app's path and query of the view that shows it; `None` where no view does.
    app_path: Option<String>,
    /// What ClickHouse reported reading, where one query made the answer.
    read: Option<ReadStatsBody>,
    /// The list a cut shortens.
    list: Listed,
}

impl Answer {
    /// The answer whose body is `body`, a JSON object, linking to no view.
    pub(super) fn new(body: &impl Serialize, list: Listed) -> Self {
        let body = object(json!(body));
        if let Some(key) = list.key() {
            assert!(
                body.get(key).is_some_and(Value::is_array),
                "the route's body lists its items under `{key}`"
            );
        }
        if let Listed::FacetedPage { .. } = list {
            assert!(
                body.get(FACETS_KEY).is_some_and(Value::is_object),
                "the route's body counts its filters' values under `{FACETS_KEY}`"
            );
        }
        Self {
            body,
            usage: None,
            app_path: None,
            read: None,
            list,
        }
    }

    /// The answer, shown in the web app at `app_path`, a path and query.
    pub(super) fn with_app_path(mut self, app_path: String) -> Self {
        self.app_path = Some(app_path);
        self
    }

    /// The answer, with what ClickHouse read for it.
    pub(super) const fn with_read(mut self, read: Option<ReadStatsBody>) -> Self {
        self.read = read;
        self
    }

    /// The tool's result: the body with `app_url` under `base` and the cost of `elapsed`, within
    /// [`ANSWER_BYTES_MAX`]. A list past the budget keeps the prefix that fits where `cut` can
    /// say how to read the rest; any other answer past it is a problem that says how to narrow
    /// it.
    pub(super) fn into_result(
        self,
        base: Option<&str>,
        elapsed: Duration,
    ) -> Result<CallToolResult, Problem> {
        let Self {
            mut body,
            app_path,
            read,
            list,
            usage: _,
        } = self;
        let app_url = base
            .zip(app_path.as_deref())
            .map(|(base, path)| format!("{base}{path}"));
        // A refusal carries no `app_url`, so it names the view itself: by its link, else its path.
        let view = app_url.clone().or(app_path);
        let fields = AnswerFields {
            app_url,
            cost: Cost {
                elapsed_ms: u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
                rows_read: read.map(|read| read.rows_read),
                bytes_read: read.map(|read| read.bytes_read),
            },
            cut: None,
        };
        for (field, value) in object(json!(fields)) {
            assert!(
                !body.contains_key(&field),
                "a route's body has no `{field}`"
            );
            body.insert(field, value);
        }

        // A whole answer within the budget goes as it is.
        let len = json_len(&body);
        let has_dropped = list.has_dropped(&body);
        if !has_dropped && len <= ANSWER_BYTES_MAX {
            return Ok(CallToolResult::structured(Value::Object(body)));
        }

        // A list whose items' details give way keeps every item, and its note names the items
        // left without theirs, however long the list.
        if let Listed::Detailed {
            key,
            name,
            detail,
            rest,
        } = &list
        {
            return if empty_details(&mut body, len, key, name, detail, rest) {
                Ok(CallToolResult::structured(Value::Object(body)))
            } else {
                Err(list.too_large_refusal(&body, len, view.as_deref()))
            };
        }

        // Anything else leaves room for the note that says what went and how to read it.
        let budget = ANSWER_BYTES_MAX - CUT_NOTE_BYTES_MAX;
        // A page's facets give way before its items.
        let facets_note = list.shorten_facets(&mut body, budget);
        let Some(cut) = list.key().and_then(|key| shorten(&mut body, key, budget)) else {
            return Err(list.too_large_refusal(&body, len, view.as_deref()));
        };
        let note = match facets_note {
            // Facets that gave way leave the page's items whole.
            Some(note) if cut.kept == cut.total => note,
            _ => list.note(&body, cut, len, view.as_deref())?,
        };
        list.mark_cut(&mut body, cut);
        body.insert("cut".to_owned(), Value::String(note));
        let len = json_len(&body);
        if len > ANSWER_BYTES_MAX {
            return Err(list.too_large_refusal(&body, len, view.as_deref()));
        }
        Ok(CallToolResult::structured(Value::Object(body)))
    }
}

/// The list in a body that a cut may shorten, which says how to read what it dropped.
#[derive(Debug)]
pub(super) enum Listed {
    /// No list: what a monitor write answers, which took effect whatever the answer says.
    Written,
    /// No list: one item a read answers, which the web app shows in full.
    Single,
    /// A metric page's `series`, from the request it answers: a cut moves the rest to the next
    /// page.
    Series(MetricRequest),
    /// `query_sql`'s `rows`, which the store may have cut already.
    Rows,
    /// A page of a list under this key, whose token is the last item of the whole page, so a
    /// cut can't say where the rest starts.
    Page(&'static str),
    /// A [`Self::Page`] that also counts its filters' values under `facets`, each filter's most
    /// counted first: a cut drops each filter's least counted values before any item.
    FacetedPage {
        /// The list's key in the body.
        key: &'static str,
        /// How to read the filter values a cut drops.
        rest: &'static str,
    },
    /// A whole list under `key`; `rest` says where to read what a cut drops. An answer whose
    /// first item alone passes the budget is refused, saying `rest`.
    Whole {
        /// The list's key in the body.
        key: &'static str,
        /// Where to read the items a cut drops, or how to narrow an answer no cut fits.
        rest: String,
    },
    /// A whole list under `key` whose every item stays, named by its `name` field, while each
    /// item's `detail` gives way, the last items' first; `rest` says where to read the details a
    /// cut drops.
    Detailed {
        /// The list's key in the body.
        key: &'static str,
        /// The field that names each item.
        name: &'static str,
        /// The field of each item that a cut empties.
        detail: &'static str,
        /// Where to read the details a cut drops.
        rest: String,
    },
}

/// How many of a list's items a cut kept, of how many.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cut {
    kept: usize,
    total: usize,
}

impl Listed {
    /// The key of the list in the body.
    const fn key(&self) -> Option<&'static str> {
        match self {
            Self::Written | Self::Single => None,
            Self::Series(_) => Some("series"),
            Self::Rows => Some("rows"),
            Self::Page(key)
            | Self::FacetedPage { key, .. }
            | Self::Whole { key, .. }
            | Self::Detailed { key, .. } => Some(key),
        }
    }

    /// Whether `body`'s list dropped items before the budget did: rows the store didn't keep.
    fn has_dropped(&self, body: &JsonObject) -> bool {
        matches!(self, Self::Rows) && body.get("is_truncated") == Some(&Value::Bool(true))
    }

    /// What an answer of `len` bytes, cut to `cut` in `body`, dropped and how to read it; the
    /// problem instead where the cut can't say how, naming `view`, the link or path of the web
    /// app's view of the answer.
    fn note(
        &self,
        body: &JsonObject,
        cut: Cut,
        len: usize,
        view: Option<&str>,
    ) -> Result<String, Problem> {
        let Cut { kept, total } = cut;
        let budget = format!("the {ANSWER_BYTES_MAX}-byte answer budget");
        match self {
            // A detailed list's cut is `empty_details`', which keeps every item.
            Self::Written | Self::Single | Self::Detailed { .. } => {
                Err(self.too_large_refusal(body, len, view))
            }
            Self::Series(_) if kept == 0 => Err(refusal(format!(
                "the page's first series alone passes {budget}; narrow the range, take a \
                 coarser `bucket`, or add a `filter`"
            ))),
            Self::Series(_) => Ok(format!(
                "kept {kept} of the page's {total} series to fit {budget}; `next_page_token` \
                 reads the rest, and `filter` or `group_by` narrows the answer"
            )),
            Self::Rows => Ok(format!(
                "kept the first {kept} rows, within the row limit and {budget}; add a WHERE or \
                 LIMIT, aggregate, or select fewer columns"
            )),
            // A page of one item ends where the route's token starts, so the token steps past it.
            Self::Page(key) | Self::FacetedPage { key, .. } if kept == 0 => {
                let past = match (total, body.get("next_page_token")) {
                    (1, Some(Value::String(token))) => {
                        format!("`page_token` `{token}` reads on past it")
                    }
                    (1, _) => "it is the last".to_owned(),
                    _ => {
                        "read the page with a `limit` of 1 for the `page_token` past it".to_owned()
                    }
                };
                let shown = shown_in_app(view);
                Err(refusal(format!(
                    "the first of the page's {key} alone passes {budget}, so this tool can't \
                     answer it and {shown}; {past}"
                )))
            }
            Self::Page(key) | Self::FacetedPage { key, .. } => Err(refusal(format!(
                "the page's {total} {key} make an answer of {len} bytes, past {budget}; read \
                 it with a `limit` of {kept}"
            ))),
            // No item fits, so the answer can't be cut, only narrowed.
            Self::Whole { .. } if kept == 0 => Err(self.too_large_refusal(body, len, view)),
            Self::Whole { key, rest } => Ok(format!(
                "kept {kept} of {total} {key} to fit {budget}; {rest}"
            )),
        }
    }

    /// Marks `body`'s list as cut to `cut`: a metric page's token moves to the first series
    /// dropped, and `query_sql`'s rows are truncated.
    fn mark_cut(&self, body: &mut JsonObject, cut: Cut) {
        match self {
            Self::Series(request) => {
                let token = request.next_page_token(cut.kept);
                body.insert("next_page_token".to_owned(), Value::String(token));
            }
            Self::Rows => {
                body.insert("is_truncated".to_owned(), Value::Bool(true));
            }
            Self::Written
            | Self::Single
            | Self::Page(_)
            | Self::FacetedPage { .. }
            | Self::Whole { .. }
            | Self::Detailed { .. } => {}
        }
    }

    /// Shortens each of a faceted page's facets in `body` to its most counted values, as many of
    /// each as leave the whole page within `budget` bytes, or none where the page passes it
    /// without them; what they dropped and how to read it, `None` where they dropped nothing.
    fn shorten_facets(&self, body: &mut JsonObject, budget: usize) -> Option<String> {
        let rest = match self {
            Self::FacetedPage { rest, .. } => rest,
            Self::Written
            | Self::Single
            | Self::Series(_)
            | Self::Rows
            | Self::Page(_)
            | Self::Whole { .. }
            | Self::Detailed { .. } => return None,
        };
        let Some(Value::Object(facets)) = body.get_mut(FACETS_KEY).map(mem::take) else {
            unreachable!("a faceted page's body counts its filters' values under `{FACETS_KEY}`");
        };
        let first = |kept: usize| -> JsonObject {
            facets
                .iter()
                .map(|(facet, values)| match values {
                    Value::Array(values) => (
                        facet.clone(),
                        Value::Array(values[..kept.min(values.len())].to_vec()),
                    ),
                    other => (facet.clone(), other.clone()),
                })
                .collect()
        };
        // Only the facets change from here, so the rest of the body is measured once.
        body.insert(FACETS_KEY.to_owned(), Value::Object(JsonObject::new()));
        let others_len = json_len(&*body) - json_len(&JsonObject::new());
        let fits = |kept: usize| others_len + json_len(&first(kept)) <= budget;
        let longest = facets
            .values()
            .filter_map(Value::as_array)
            .map(Vec::len)
            .max()
            .unwrap_or(0);
        if fits(longest) {
            body.insert(FACETS_KEY.to_owned(), Value::Object(facets));
            return None;
        }

        // Fewer values per facet make a shorter answer, so bisect for the most that fit: `low`
        // fits or is 0, and `high` doesn't fit.
        let (mut low, mut high) = (0, longest);
        while high - low > 1 {
            let middle = low + (high - low) / 2;
            if fits(middle) {
                low = middle;
            } else {
                high = middle;
            }
        }
        let kept = low;
        let dropped = facets
            .iter()
            .filter_map(|(facet, values)| {
                let total = values.as_array()?.len();
                (total > kept).then(|| format!("{} of `{facet}`'s {total}", total - kept))
            })
            .collect::<Vec<_>>()
            .join(", ");
        body.insert(FACETS_KEY.to_owned(), Value::Object(first(kept)));
        Some(format!(
            "kept each facet's {kept} most counted values to fit the {ANSWER_BYTES_MAX}-byte \
             answer budget, dropping {dropped}; {rest}"
        ))
    }

    /// The problem of `body`, an answer of `len` bytes that no cut brings within the budget,
    /// naming `view`, the link or path of the web app's view of the answer.
    fn too_large_refusal(&self, body: &JsonObject, len: usize, view: Option<&str>) -> Problem {
        let shown = shown_in_app(view);
        let narrow = match self {
            // The id lets the caller change or delete what it wrote without listing it.
            Self::Written => match body.get("id") {
                Some(Value::String(id)) => {
                    format!("the write took effect on monitor `{id}`, and {shown}")
                }
                _ => format!("the write took effect, and {shown}"),
            },
            Self::Single => shown,
            Self::Series(_) => {
                "narrow the range, take a coarser `bucket`, or add a `filter`".to_owned()
            }
            Self::Rows => "select fewer columns, or give them shorter names".to_owned(),
            Self::Page(_) | Self::FacetedPage { .. } => "read it with a smaller `limit`".to_owned(),
            Self::Whole { rest, .. } | Self::Detailed { rest, .. } => rest.clone(),
        };
        refusal(format!(
            "the answer is {len} bytes, past the {ANSWER_BYTES_MAX}-byte answer budget; {narrow}"
        ))
    }
}

/// Where the web app shows an answer too large to carry: at `view`, its link or, without a host
/// to link from, its path.
fn shown_in_app(view: Option<&str>) -> String {
    match view {
        Some(view) => format!("the web app shows it at {view}"),
        None => "the web app shows it".to_owned(),
    }
}

/// The problem of an answer the budget refuses, saying `why` and how to narrow it.
fn refusal(why: String) -> Problem {
    Problem::detailed(ProblemKind::InvalidRequest, why)
}

/// Shortens `body`'s list under `key` to its longest prefix that leaves the answer within
/// `budget` bytes; `None` when `key` holds no list.
fn shorten(body: &mut JsonObject, key: &str, budget: usize) -> Option<Cut> {
    let Some(Value::Array(items)) = body.get_mut(key).map(mem::take) else {
        return None;
    };
    body.insert(key.to_owned(), Value::Array(Vec::new()));
    let mut len = json_len(&*body);
    let mut kept = 0;
    for item in &items {
        // Each item after the first adds a comma.
        let item_len = json_len(item) + usize::from(kept > 0);
        if len + item_len > budget {
            break;
        }
        len += item_len;
        kept += 1;
    }
    let total = items.len();
    body.insert(
        key.to_owned(),
        Value::Array(items.into_iter().take(kept).collect()),
    );
    Some(Cut { kept, total })
}

/// Empties the `detail` of `body`'s items under `key`, the last items' first, until the answer,
/// with its `cut` note naming those items by their `name` field and saying how `rest` reads their
/// details, fits [`ANSWER_BYTES_MAX`]; false when it doesn't fit with every item's detail
/// emptied.
fn empty_details(
    body: &mut JsonObject,
    body_bytes: usize,
    key: &str,
    name: &str,
    detail: &str,
    rest: &str,
) -> bool {
    const SEPARATOR: &str = ", ";
    // Only the detail arrays and the cut note change. Count their encoded sizes so each
    // dropped item costs one pass over its detail, even for a large schema.
    let mut bytes_without_note = body_bytes - json_len(&body["cut"]);
    let items = body
        .get_mut(key)
        .and_then(Value::as_array_mut)
        .expect("a detailed list");
    let total = items.len();
    let mut names_bytes = 0;
    for kept in (0..total).rev() {
        let item = &mut items[kept];
        bytes_without_note -= json_len(&item[detail]) - b"[]".len();
        item[detail] = Value::Array(Vec::new());
        // The two backticks replace the JSON quotes. The separator needs no escaping.
        let label = item[name].as_str().unwrap_or_default();
        if kept + 1 < total {
            names_bytes += SEPARATOR.len();
        }
        names_bytes += json_len(&label);
        let note = |names: &str| {
            format!(
                "kept the {detail} of {kept} of {total} {key} to fit the {ANSWER_BYTES_MAX}-byte \
                 answer budget, leaving out those of {names}; {rest}"
            )
        };
        if bytes_without_note + names_bytes > ANSWER_BYTES_MAX
            || bytes_without_note + names_bytes + json_len(&note("")) > ANSWER_BYTES_MAX
        {
            continue;
        }
        let names = items[kept..]
            .iter()
            .map(|item| format!("`{}`", item[name].as_str().unwrap_or_default()))
            .collect::<Vec<_>>()
            .join(SEPARATOR);
        body.insert("cut".to_owned(), Value::String(note(&names)));
        return true;
    }
    false
}

/// The bytes of `value`'s compact JSON, without allocating a second copy of an answer that
/// may be much larger than the budget.
fn json_len(value: &impl Serialize) -> usize {
    #[derive(Default)]
    struct ByteCount(usize);

    impl io::Write for ByteCount {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut count = ByteCount::default();
    serde_json::to_writer(&mut count, value).expect("a JSON value writes to a byte counter");
    count.0
}

/// The web app's `range` query parameter of `range`, rounded outward to whole seconds, which the
/// web app reads, so the link covers the answer's range: the start down and the end up.
pub(super) fn range_param(range: TimeRange) -> String {
    let at = |instant: DateTime<Utc>| instant.to_rfc3339_opts(SecondsFormat::Secs, true);
    let end = range.end();
    let end = match end.timestamp_subsec_nanos() {
        0 => end,
        _ => end.checked_add_signed(TimeDelta::seconds(1)).unwrap_or(end),
    };
    format!("range={}/{}", at(range.start()), at(end))
}

/// `text` as a query parameter's value that the web app reads back as that text, written as its
/// router's default `stringifySearch` writes it: JSON-quoted where the router would otherwise
/// read it as JSON, as it reads `404` as a number, then [`percent_encoded`].
pub(super) fn query_value(text: &str) -> String {
    if serde_json::from_str::<IgnoredAny>(text).is_ok() {
        return percent_encoded(&json!(text).to_string());
    }
    percent_encoded(text)
}

/// `values` as a list query parameter's value, written as the web app's router writes a list:
/// their JSON, [`percent_encoded`].
pub(super) fn query_list_value(values: &[impl Serialize]) -> String {
    percent_encoded(&json!(values).to_string())
}

/// `text` percent-encoded as `URLSearchParams` writes a value, which the web app's router reads:
/// a space as `+`, and every byte but ASCII letters, digits and `*-._` as `%XX`, except that `/`
/// and `:` stay as they are, which it reads the same, so a link's range and zone stay readable.
fn percent_encoded(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'*' | b'-' | b'.' | b'_' | b'/' | b':') {
            encoded.push(char::from(byte));
        } else if byte == b' ' {
            encoded.push('+');
        } else {
            write!(encoded, "%{byte:02X}").expect("writing to a String");
        }
    }
    encoded
}

/// The base of a link into the web app, as the client reached scry: the request's `Host`, with
/// the scheme a proxy in front of scry names in `X-Forwarded-Proto`; `None` without a `Host`.
pub(super) fn app_base(headers: &HeaderMap) -> Option<String> {
    let host = headers
        .get(HOST)?
        .to_str()
        .ok()?
        .parse::<Authority>()
        .ok()?;
    // An authority with credentials is no host scry serves.
    if host.as_str().contains('@') {
        return None;
    }
    let forwarded = HeaderName::from_static("x-forwarded-proto");
    let scheme = match headers.get(forwarded).map(HeaderValue::as_bytes) {
        Some(b"https") => "https",
        _ => "http",
    };
    Some(format!("{scheme}://{host}"))
}

#[cfg(test)]
mod tests {
    use scry_query::{MetricQuery, Page, QueryShape, TimeRange};

    use super::*;

    #[test]
    fn the_budget_counts_escaped_and_multibyte_text_as_sent() {
        let body = json!({"items": [{"text": "é\n\t\"\\🦀".repeat(20_000)}, true, null, -1.25]});
        assert_eq!(
            json_len(&body),
            serde_json::to_vec(&body).expect("encodes").len()
        );
    }

    /// A body of `count` rows of `width` bytes' text each.
    fn rows(count: usize, width: usize) -> Answer {
        let rows: Vec<Value> = (0..count).map(|n| json!([n, "x".repeat(width)])).collect();
        Answer::new(
            &json!({ "columns": ["n", "s"], "rows": rows, "is_truncated": false, "read": null }),
            Listed::Rows,
        )
    }

    /// The structured answer of `answer`, checking that its text mirror is within the budget.
    fn structured(answer: Answer) -> Value {
        let result = answer
            .into_result(None, Duration::ZERO)
            .expect("an answer within the budget");
        let text = &result.content[0].as_text().expect("a text mirror").text;
        assert!(text.len() <= ANSWER_BYTES_MAX, "{}", text.len());
        result.structured_content.expect("a structured answer")
    }

    /// The detail of the problem the budget refuses `answer` with.
    fn refused(answer: Answer) -> String {
        refused_at(answer, None)
    }

    /// The detail of the problem the budget refuses `answer` with, reached at `base`.
    fn refused_at(answer: Answer, base: Option<&str>) -> String {
        let problem = json!(
            answer
                .into_result(base, Duration::ZERO)
                .expect_err("an answer past the budget")
        );
        assert_eq!(problem["type"], "/problems/invalid-request");
        problem["detail"].as_str().expect("a detail").to_owned()
    }

    /// The answer of a page of `scry.tokens` holding one series per point list in `points`.
    fn series(points: &[usize]) -> (Answer, MetricRequest) {
        let at = |text: &str| text.parse().expect("a valid time");
        let request = MetricRequest {
            table: None,
            metric: "scry.tokens".parse().expect("a valid metric id"),
            query: MetricQuery {
                range: TimeRange::new(at("2026-01-01T00:00:00Z"), at("2026-01-02T00:00:00Z"))
                    .expect("a valid range"),
                shape: QueryShape::Totals,
                filters: Box::new([]),
                group_by: None,
                page: Page::default(),
            },
        };
        let series: Vec<Value> = points
            .iter()
            .map(|&count| {
                let point =
                    json!({ "start": "2026-01-01T00:00:00Z", "samples": 1, "values": [1.0] });
                json!({ "dimensions": ["m"], "points": vec![point; count] })
            })
            .collect();
        let body = json!({ "series": series, "next_page_token": "route" });
        let answer = Answer::new(&body, Listed::Series(request.clone()));
        (answer, request)
    }

    /// An answer of `count` items of `width` bytes' text each under `key`.
    fn items(key: &str, count: usize, width: usize, list: Listed) -> Answer {
        let items: Vec<Value> = (0..count)
            .map(|_| json!({ "message": "y".repeat(width) }))
            .collect();
        let mut body = JsonObject::new();
        body.insert(key.to_owned(), Value::Array(items));
        body.insert("next_page_token".to_owned(), json!("t"));
        Answer::new(&body, list)
    }

    #[test]
    fn an_answer_that_fits_is_the_body_with_its_link_and_cost() {
        let answer = Answer::new(
            &json!({ "alerts": [] }),
            Listed::Whole {
                key: "alerts",
                rest: String::new(),
            },
        )
        .with_app_path("/monitors".to_owned())
        .with_read(Some(ReadStatsBody {
            rows_read: 3,
            bytes_read: 40,
            elapsed_ms: 2,
        }));
        let result = answer
            .into_result(Some("https://scry.example"), Duration::from_millis(7))
            .expect("an answer");
        assert_eq!(
            result.structured_content,
            Some(json!({
                "alerts": [],
                "app_url": "https://scry.example/monitors",
                "cost": { "elapsed_ms": 7, "rows_read": 3, "bytes_read": 40 },
                "cut": null,
            }))
        );
    }

    #[test]
    fn an_answer_without_a_path_or_a_base_links_nowhere() {
        let list = Listed::Whole {
            key: "metrics",
            rest: String::new(),
        };
        let content = Answer::new(&json!({ "metrics": [] }), list)
            .into_result(Some("http://h"), Duration::ZERO)
            .expect("an answer")
            .structured_content
            .expect("a structured answer");
        assert_eq!(content["app_url"], Value::Null);
        assert_eq!(content["cost"]["rows_read"], Value::Null);
        let answer = Answer::new(&json!({}), Listed::Written).with_app_path("/monitors".to_owned());
        assert_eq!(structured(answer)["app_url"], Value::Null);
    }

    #[test]
    fn a_detailed_list_over_budget_keeps_every_item_and_names_those_whose_details_went() {
        let detail = "c".repeat(30_000);
        let tables: Vec<Value> = ["a", "b", "c", "d"]
            .iter()
            .map(|name| json!({ "name": name, "columns": [detail] }))
            .collect();
        let list = Listed::Detailed {
            key: "tables",
            name: "name",
            detail: "columns",
            rest: "read them elsewhere".to_owned(),
        };
        let content = structured(Answer::new(&json!({ "tables": tables }), list));
        let tables = content["tables"].as_array().expect("tables");
        let names: Vec<&str> = tables
            .iter()
            .filter_map(|table| table["name"].as_str())
            .collect();
        assert_eq!(names, ["a", "b", "c", "d"]);
        let kept: Vec<usize> = tables
            .iter()
            .map(|table| table["columns"].as_array().map_or(0, Vec::len))
            .collect();
        assert_eq!(kept, [1, 1, 0, 0]);
        assert_eq!(
            content["cut"],
            json!(
                "kept the columns of 2 of 4 tables to fit the 80000-byte answer budget, leaving \
                 out those of `c`, `d`; read them elsewhere"
            )
        );
        assert!(json_len(&content) <= ANSWER_BYTES_MAX);
    }

    #[test]
    fn a_detailed_list_counts_escaped_names_at_the_exact_budget() {
        let tables = json!([
            { "name": "first", "columns": ["a long column name"] },
            { "name": "\"\n\\", "columns": ["x".repeat(ANSWER_BYTES_MAX)] }
        ]);
        let answer = |padding: usize| {
            let list = Listed::Detailed {
                key: "tables",
                name: "name",
                detail: "columns",
                rest: "see \"details\"".to_owned(),
            };
            structured(Answer::new(
                &json!({ "tables": tables, "pad": "x".repeat(padding) }),
                list,
            ))
        };
        let padding = ANSWER_BYTES_MAX - json_len(&answer(0));
        let exact = answer(padding);
        assert_eq!(json_len(&exact), ANSWER_BYTES_MAX);
        assert_eq!(exact["tables"][0]["columns"], tables[0]["columns"]);
        assert_eq!(answer(padding + 1)["tables"][0]["columns"], json!([]));
    }

    #[test]
    fn rows_over_budget_keep_the_longest_prefix_that_fits_and_say_so() {
        let content = structured(rows(200, 1000));
        let kept = content["rows"].as_array().map_or(0, Vec::len);
        // One more row would pass the budget less the note's room.
        let text = json!(content).to_string();
        assert!(
            text.len() + 1010 > ANSWER_BYTES_MAX - CUT_NOTE_BYTES_MAX,
            "{kept}"
        );
        assert!((70..200).contains(&kept), "{kept}");
        assert_eq!(content["rows"][kept - 1][0], json!(kept - 1));
        assert_eq!(content["is_truncated"], json!(true));
        assert_eq!(
            content["cut"],
            json!(format!(
                "kept the first {kept} rows, within the row limit and the 80000-byte answer \
                 budget; add a WHERE or LIMIT, aggregate, or select fewer columns"
            ))
        );
    }

    #[test]
    fn rows_the_store_dropped_are_said_to_be_cut_and_a_whole_answer_is_not() {
        let mut stored = rows(3, 10);
        stored.body.insert("is_truncated".to_owned(), json!(true));
        let content = structured(stored);
        assert!(
            content["cut"]
                .as_str()
                .is_some_and(|note| note.starts_with("kept the first 3 rows")),
            "{content}"
        );
        assert_eq!(structured(rows(3, 10))["cut"], Value::Null);
    }

    #[test]
    fn rows_the_store_dropped_leave_room_for_the_note_even_just_under_the_budget() {
        // A row as wide as leaves the answer 10 bytes under the budget before its note.
        let empty = json!(structured(rows(1, 0))).to_string().len();
        let mut stored = rows(1, ANSWER_BYTES_MAX - 10 - empty);
        stored.body.insert("is_truncated".to_owned(), json!(true));
        let content = structured(stored);
        assert_eq!(content["rows"], json!([]));
        assert!(
            content["cut"]
                .as_str()
                .is_some_and(|note| note.starts_with("kept the first 0 rows")),
            "{content}"
        );
    }

    #[test]
    fn columns_that_alone_pass_the_budget_are_refused() {
        let answer = Answer::new(
            &json!({
                "columns": ["c".repeat(ANSWER_BYTES_MAX - 100)],
                "rows": [[1]],
                "is_truncated": false,
                "read": null,
            }),
            Listed::Rows,
        );
        assert!(
            refused(answer).ends_with("select fewer columns, or give them shorter names"),
            "the hint"
        );
    }

    #[test]
    fn a_metric_page_over_budget_keeps_whole_series_and_reads_on_from_the_first_dropped() {
        let (answer, request) = series(&[100; 100]);
        let content = structured(answer);
        let kept = content["series"].as_array().map_or(0, Vec::len);
        assert!((1..100).contains(&kept), "{kept}");
        assert_eq!(content["next_page_token"], request.next_page_token(kept));
        assert_ne!(content["next_page_token"], request.next_page_token(0));
    }

    #[test]
    fn a_metric_page_whose_first_series_alone_passes_the_budget_is_refused() {
        let (answer, _) = series(&[2000, 1]);
        assert!(
            refused(answer).starts_with("the page's first series alone passes"),
            "the detail"
        );
    }

    #[test]
    fn a_page_of_runs_over_budget_is_refused_with_the_limit_that_fits() {
        let detail = refused(items("runs", 100, 2000, Listed::Page("runs")));
        let kept: usize = detail
            .rsplit("`limit` of ")
            .next()
            .and_then(|kept| kept.parse().ok())
            .expect("a limit");
        assert!((30..40).contains(&kept), "{detail}");
        assert!(
            detail.starts_with("the page's 100 runs make an answer of "),
            "{detail}"
        );
        // That limit's page fits.
        let content = structured(items("runs", kept, 2000, Listed::Page("runs")));
        assert_eq!(content["cut"], Value::Null);
    }

    #[test]
    fn a_page_whose_first_item_alone_passes_the_budget_is_refused_with_the_way_past_it() {
        let alone = "the first of the page's changes alone passes the 80000-byte answer budget, \
                     so this tool can't answer it and the web app shows it; ";
        for (count, token, past) in [
            (
                2,
                json!("t"),
                "read the page with a `limit` of 1 for the `page_token` past it",
            ),
            (1, json!("t"), "`page_token` `t` reads on past it"),
            (1, Value::Null, "it is the last"),
        ] {
            let mut answer = items("changes", count, 90_000, Listed::Page("changes"));
            answer.body.insert("next_page_token".to_owned(), token);
            assert_eq!(refused(answer), format!("{alone}{past}"));
        }
    }

    /// A faceted page of `count` items of `width` bytes' text each, whose `cwd` facet counts
    /// `folders` values, the most counted first, and whose `harness` facet counts one.
    fn faceted(count: usize, width: usize, folders: usize) -> Answer {
        let cwd: Vec<Value> = (0..folders)
            .map(|n| {
                let value = format!("/work/repo-{n}/branch-name-xx");
                json!({ "value": value, "session_count": folders - n })
            })
            .collect();
        let mut body = items("items", count, width, Listed::Page("items")).body;
        let facets = json!({
            "harness": [{ "value": "codex", "session_count": 1 }],
            "status": [],
            "model": [],
            "cwd": cwd,
        });
        body.insert("facets".to_owned(), facets);
        let list = Listed::FacetedPage {
            key: "items",
            rest: "narrow the range",
        };
        Answer::new(&body, list)
    }

    #[test]
    fn a_page_whose_facets_alone_pass_the_budget_keeps_each_facets_most_counted_values() {
        let content = structured(faceted(1, 10, 1400));
        assert_eq!(content["items"].as_array().map(Vec::len), Some(1));
        let cwd = content["facets"]["cwd"].as_array().expect("a facet");
        let kept = cwd.len();
        assert!((500..1400).contains(&kept), "{kept}");
        assert_eq!(
            cwd[kept - 1]["value"],
            json!(format!("/work/repo-{}/branch-name-xx", kept - 1))
        );
        assert_eq!(
            content["facets"]["harness"].as_array().map(Vec::len),
            Some(1)
        );
        assert_eq!(
            content["cut"],
            json!(format!(
                "kept each facet's {kept} most counted values to fit the 80000-byte answer \
                 budget, dropping {} of `cwd`'s 1400; narrow the range",
                1400 - kept
            ))
        );
        // One more value of each facet would pass the budget less the note's room.
        let next = json!({
            "value": format!("/work/repo-{kept}/branch-name-xx"),
            "session_count": 1400 - kept,
        });
        let without_note = json_len(&content) - json_len(&content["cut"]) + json_len(&Value::Null);
        assert!(
            without_note + json_len(&next) + 1 > ANSWER_BYTES_MAX - CUT_NOTE_BYTES_MAX,
            "{kept}"
        );
    }

    #[test]
    fn a_faceted_page_whose_items_pass_the_budget_without_facets_is_refused_with_the_limit_that_fits()
     {
        let detail = refused(faceted(100, 2000, 1400));
        let kept: usize = detail
            .rsplit("`limit` of ")
            .next()
            .and_then(|kept| kept.parse().ok())
            .expect("a limit");
        assert!((30..40).contains(&kept), "{detail}");
        // That limit's page fits, its facets cut to make room.
        let content = structured(faceted(kept, 2000, 1400));
        assert_eq!(content["items"].as_array().map(Vec::len), Some(kept));
        assert!(
            content["cut"]
                .as_str()
                .is_some_and(|note| note.starts_with("kept each facet's ")),
            "{content}"
        );
        // A faceted page within the budget is whole.
        assert_eq!(structured(faceted(3, 10, 3))["cut"], Value::Null);
    }

    #[test]
    fn a_whole_list_over_budget_keeps_a_prefix_and_says_where_to_read_the_rest() {
        let rest = "`app_url` shows them all";
        let list = Listed::Whole {
            key: "monitors",
            rest: rest.to_owned(),
        };
        let content = structured(items("monitors", 100, 2000, list));
        let kept = content["monitors"].as_array().map_or(0, Vec::len);
        assert!((30..40).contains(&kept), "{kept}");
        assert_eq!(
            content["cut"],
            json!(format!(
                "kept {kept} of 100 monitors to fit the 80000-byte answer budget; {rest}"
            ))
        );
    }

    #[test]
    fn a_write_whose_answer_passes_the_budget_is_refused_saying_it_took_effect() {
        let monitor = json!({ "id": "m", "description": "d".repeat(ANSWER_BYTES_MAX) });
        let detail = refused(Answer::new(&monitor, Listed::Written));
        assert!(
            detail.starts_with("the answer is 801")
                && detail.contains(" bytes, past the 80000-byte"),
            "{detail}"
        );
        assert!(
            detail.ends_with("the write took effect on monitor `m`, and the web app shows it"),
            "{detail}"
        );
    }

    #[test]
    fn a_refusal_names_the_link_of_the_view_that_shows_the_answer_else_its_path() {
        let session = || {
            Answer::new(
                &json!({ "title": "t".repeat(ANSWER_BYTES_MAX) }),
                Listed::Single,
            )
            .with_app_path("/sessions/s".to_owned())
        };
        let page = || {
            items("items", 2, 90_000, Listed::Page("items"))
                .with_app_path("/sessions?range=a/b".to_owned())
        };
        for (answer, base, shown) in [
            (
                session(),
                Some("https://scry.example"),
                "the web app shows it at https://scry.example/sessions/s",
            ),
            (session(), None, "the web app shows it at /sessions/s"),
            (
                Answer::new(
                    &json!({ "title": "t".repeat(ANSWER_BYTES_MAX) }),
                    Listed::Single,
                ),
                Some("https://scry.example"),
                "the web app shows it",
            ),
            (
                page(),
                Some("https://scry.example"),
                "the web app shows it at https://scry.example/sessions?range=a/b; ",
            ),
            (
                page(),
                None,
                "the web app shows it at /sessions?range=a/b; ",
            ),
        ] {
            let detail = refused_at(answer, base);
            assert!(detail.contains(shown), "{detail}");
            // An answer with no view names no link.
            if !shown.contains(" at ") {
                assert!(!detail.contains("shows it at"), "{detail}");
            }
        }
    }

    #[test]
    #[should_panic(expected = "the route's body lists its items under `runs`")]
    fn an_answer_whose_list_key_names_no_list_in_its_body_is_a_bug() {
        Answer::new(&json!({ "items": [] }), Listed::Page("runs"));
    }

    #[test]
    fn a_query_value_is_written_as_the_web_apps_router_writes_it() {
        // Each expected value is what the router's `defaultStringifySearch` writes for `q`.
        for (text, written) in [
            ("404", "%22404%22"),
            ("true", "%22true%22"),
            ("false", "%22false%22"),
            ("null", "%22null%22"),
            ("-1", "%22-1%22"),
            ("1e999", "%221e999%22"),
            ("1.0", "%221.0%22"),
            (" 1", "%22+1%22"),
            ("\"a b\"", "%22%5C%22a+b%5C%22%22"),
            ("[1]", "%22%5B1%5D%22"),
            ("{}", "%22%7B%7D%22"),
            ("fabric", "fabric"),
            ("nuance", "nuance"),
            ("trial", "trial"),
            ("0x10", "0x10"),
            ("plain", "plain"),
            ("a+b c", "a%2Bb+c"),
            ("cost & tokens=1 #2", "cost+%26+tokens%3D1+%232"),
            ("é", "%C3%A9"),
            ("*~!'()", "*%7E%21%27%28%29"),
        ] {
            assert_eq!(query_value(text), written, "{text}");
        }
        // The router writes `/` and `:` as `%2F` and `%3A`, and reads them the same either way.
        assert_eq!(query_value("America/Los_Angeles"), "America/Los_Angeles");
        assert_eq!(query_value("Etc/GMT+12"), "Etc/GMT%2B12");
    }

    #[test]
    fn a_query_list_is_written_as_the_web_apps_router_writes_it() {
        // Each expected value is what the router's `defaultStringifySearch` writes for the list.
        assert_eq!(
            query_list_value(&["codex", "claude-code"]),
            "%5B%22codex%22%2C%22claude-code%22%5D"
        );
        assert_eq!(
            query_list_value(&["gpt-5", "404"]),
            "%5B%22gpt-5%22%2C%22404%22%5D"
        );
        assert_eq!(
            query_list_value(&["a b", "C\\x"]),
            "%5B%22a+b%22%2C%22C%5C%5Cx%22%5D"
        );
    }

    #[test]
    fn the_link_takes_the_hosts_name_and_a_proxies_scheme() {
        let headers = |pairs: &[(&'static str, &'static str)]| {
            pairs
                .iter()
                .map(|&(name, value)| {
                    (
                        HeaderName::from_static(name),
                        HeaderValue::from_static(value),
                    )
                })
                .collect::<HeaderMap>()
        };
        assert_eq!(
            app_base(&headers(&[("host", "127.0.0.1:4320")])).as_deref(),
            Some("http://127.0.0.1:4320")
        );
        assert_eq!(
            app_base(&headers(&[
                ("host", "scry.example.com"),
                ("x-forwarded-proto", "https")
            ]))
            .as_deref(),
            Some("https://scry.example.com")
        );
        assert_eq!(app_base(&headers(&[])), None);
        assert_eq!(app_base(&headers(&[("host", "a b")])), None);
        assert_eq!(app_base(&headers(&[("host", "u@evil.example")])), None);
    }
}
