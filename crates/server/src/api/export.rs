//! The lists behind Sessions and Usage as CSV, and the paths `scry export` reads: every session of
//! a range (`GET /api/v0/sessions.csv`), and a range's tokens and cost by day, harness and model
//! (`GET /api/v0/usage.csv`).

use std::fmt::Write as _;
use std::sync::Arc;

use axum::extract::{Query, State};
use axum::http::{HeaderName, Uri, header};
use axum::response::{IntoResponse as _, Response};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde::Deserialize;
use utoipa::IntoParams;

use super::Params;
use super::period::{Period, days_of};
use super::sessions::markdown::name;
use super::sessions::{
    SessionFilterParams, SessionListItem, SessionListQuery, SessionOrderParams, TokenCounts,
    session_page,
};
use super::usage_cost::{CostByBillingKind, daily_usage};
use crate::caller::Caller;
use crate::metrics::{invalid, time_zone_or_first};
use crate::{App, Problem};

/// The range of an export that names none: the 30 days up to `now`.
fn default_range(now: DateTime<Utc>) -> (DateTime<Utc>, DateTime<Utc>) {
    (now - TimeDelta::days(30), now)
}

/// What `scry export` asks the server for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Export {
    /// One session as Markdown, by its id or the start of it.
    Session(String),
    /// The sessions that started in a range as CSV.
    Sessions {
        /// The start, as [`Export::path`] sends it; the server's default when `None`.
        from: Option<String>,
        /// The end; now when `None`.
        to: Option<String>,
    },
    /// A range's usage by day, harness and model as CSV.
    Usage {
        /// The start; the server's default when `None`.
        from: Option<String>,
        /// The end; now when `None`.
        to: Option<String>,
    },
}

impl Export {
    /// The API path and query that answers it.
    pub fn path(&self) -> String {
        let range = |route: &str, from: &Option<String>, to: &Option<String>| {
            let query: Vec<String> = [("from", from), ("to", to)]
                .into_iter()
                .filter_map(|(key, text)| {
                    Some(format!("{key}={}", percent_encoded(text.as_deref()?)))
                })
                .collect();
            format!("{route}?{}", query.join("&"))
        };
        match self {
            // A path reads `+` as itself.
            Self::Session(id) => format!(
                "/api/v0/sessions/{}/markdown",
                percent_encoded(id).replace('+', "%20")
            ),
            Self::Sessions { from, to } => range("/api/v0/sessions.csv", from, to),
            Self::Usage { from, to } => range("/api/v0/usage.csv", from, to),
        }
    }
}

/// `text` percent-encoded as `URLSearchParams` writes a value, except that `/` and `:` stay as
/// they are, which a query reads the same, so a range and a zone stay readable: a space as `+`,
/// and every other byte but ASCII letters, digits and `*-._` as `%XX`.
pub(crate) fn percent_encoded(text: &str) -> String {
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

/// A CSV document being written, one record a line, as RFC 4180 has it.
#[derive(Debug)]
struct Csv(String);

impl Csv {
    /// A document with `columns` as its first line.
    fn new(columns: &[&str]) -> Self {
        let mut csv = Self(String::new());
        csv.record(columns.iter().map(|&column| column.to_owned()));
        csv
    }

    fn record(&mut self, cells: impl IntoIterator<Item = String>) {
        for (index, cell) in cells.into_iter().enumerate() {
            if index > 0 {
                self.0.push(',');
            }
            if cell.contains([',', '"', '\n', '\r']) {
                write!(self.0, "\"{}\"", cell.replace('"', "\"\"")).expect("writing to a String");
            } else {
                self.0.push_str(&cell);
            }
        }
        self.0.push_str("\r\n");
    }

    /// The document as the attachment `file`.
    fn attached(self, file: &str) -> Attachment {
        (
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{file}\""),
                ),
            ],
            self.0,
        )
    }
}

/// A file a browser saves.
type Attachment = ([(HeaderName, String); 2], String);

/// `text` as a cell no spreadsheet runs: a session's title or branch can hold another's words, and
/// a cell that starts like a formula is one.
fn text_cell(text: &str) -> String {
    if text.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{text}")
    } else {
        text.to_owned()
    }
}

/// `nano_usd` in dollars, exact to the nano-dollar.
fn usd_cell(nano_usd: u64) -> String {
    format!(
        "{}.{:09}",
        nano_usd / 1_000_000_000,
        nano_usd % 1_000_000_000
    )
}

fn time_cell(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

/// The columns [`usage_cells`] fills.
const USAGE_COLUMNS: [&str; 10] = [
    "input_tokens",
    "cache_read_tokens",
    "cache_write_5m_tokens",
    "cache_write_1h_tokens",
    "cache_write_other_tokens",
    "output_tokens",
    "cost_usd",
    "spent_usd",
    "plan_value_usd",
    "unknown_billing_usd",
];

/// Tokens by bucket, then the cost at API prices and its parts.
fn usage_cells(tokens: &TokenCounts, cost: &CostByBillingKind) -> [String; 10] {
    let &TokenCounts {
        input_uncached,
        cache_read,
        cache_write_5m,
        cache_write_1h,
        cache_write_unspecified,
        output,
    } = tokens;
    [
        input_uncached.to_string(),
        cache_read.to_string(),
        cache_write_5m.to_string(),
        cache_write_1h.to_string(),
        cache_write_unspecified.to_string(),
        output.to_string(),
        usd_cell(cost.total()),
        usd_cell(cost.spent()),
        usd_cell(cost.included),
        usd_cell(cost.unknown),
    ]
}

/// The columns of a session before its usage. Every count but `own_turns` takes in its subagents.
const SESSION_COLUMNS: [&str; 18] = [
    "id",
    "title",
    "harness",
    "harness_version",
    "models",
    "project",
    "folder",
    "branch",
    "started",
    "ended",
    "status",
    "duration_seconds",
    "own_turns",
    "tool_calls",
    "failed_tool_calls",
    "request_errors",
    "subagents",
    "unpriced_calls",
];

/// Exports the root sessions that started in a range, each with what its whole tree used, as the
/// Sessions page lists them: the same filters and order, on one page.
#[utoipa::path(
    get,
    path = "/api/v0/sessions.csv",
    tag = "sessions",
    params(Period, SessionFilterParams, SessionOrderParams),
    responses(
        (status = 200, description = "One line per session under a line of column names", body = String, content_type = "text/csv",
            headers(("Content-Disposition" = String, description = "An attachment, with the document's file name"))),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn sessions_csv(
    State(app): State<Arc<App>>,
    caller: Caller,
    uri: Uri,
) -> Result<Response, Problem> {
    // A sequence of pairs keeps every repeated filter.
    let Query(pairs) = Query::<Vec<(String, String)>>::try_from_uri(&uri)
        .map_err(|_| invalid("the query string doesn't parse".to_owned()))?;
    let (mut period, mut filters) = (Period::default(), Vec::new());
    for (key, value) in pairs {
        match key.as_str() {
            "from" => period.from = Some(value),
            "to" => period.to = Some(value),
            "limit" | "page_token" => {
                return Err(invalid(format!("unknown parameter `{key}`")));
            }
            _ => filters.push((key, value)),
        }
    }
    let (now, time_zone) = (now(), app.time_zones.first());
    let range = period
        .range(&app, time_zone, now, default_range(now))
        .await?;
    filters.extend([
        ("from".to_owned(), range.start().to_rfc3339()),
        ("to".to_owned(), range.end().to_rfc3339()),
        ("limit".to_owned(), super::PageLimit::MAX.to_string()),
    ]);

    // shortcut: the document is built in memory, about 400 bytes a session; stream it when a
    // range holds more sessions than that suits.
    let mut csv = Csv::new(&[SESSION_COLUMNS.as_slice(), &USAGE_COLUMNS].concat());
    let mut token: Option<String> = None;
    let mut usage = None;
    loop {
        let mut pairs = filters.clone();
        pairs.extend(token.map(|token| ("page_token".to_owned(), token)));
        let query = SessionListQuery::parse(pairs)?;
        let (page, read) = session_page(&app, caller, query).await?;
        usage = usage.or(read);
        for item in &page.items {
            csv.record(session_cells(item));
        }
        token = page.next_page_token;
        if token.is_none() {
            break;
        }
    }
    crate::metrics::counted::complete(
        &app,
        usage,
        csv.attached("scry-sessions.csv").into_response(),
    )
    .await
}

/// A session's cells, in [`SESSION_COLUMNS`]' order and then [`USAGE_COLUMNS`]'.
fn session_cells(SessionListItem { session, tree, .. }: &SessionListItem) -> Vec<String> {
    let text = |text: &Option<String>| text.as_deref().map_or_else(String::new, text_cell);
    let cells: [String; SESSION_COLUMNS.len()] = [
        session.id.clone(),
        text_cell(&name(session)),
        session.harness.clone(),
        text(&session.harness_version),
        text_cell(&session.models.join(" ")),
        text(&session.project),
        text(&session.cwd),
        text(&session.git_branch),
        time_cell(session.start),
        session.end.map_or_else(String::new, time_cell),
        session.status_word().to_owned(),
        (tree.duration_ms / 1000).to_string(),
        session.turn_count.to_string(),
        tree.tool_call_count.to_string(),
        tree.failed_tool_call_count.to_string(),
        tree.error_count.to_string(),
        tree.child_session_count.to_string(),
        tree.unpriced_line_count.to_string(),
    ];
    cells
        .into_iter()
        .chain(usage_cells(&tree.tokens, &tree.cost_estimated_nano_usd))
        .collect()
}

/// The range `GET /api/v0/usage.csv` covers, and whose days it counts.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct UsageCsvParams {
    /// The start: an age such as `30d`, `12h` or `15m`, a day such as `2026-12-31`, or an RFC 3339
    /// time with an offset; 30 days ago when absent.
    from: Option<String>,
    /// The end, in the same forms: a day counts in full, a time is excluded; now when absent.
    to: Option<String>,
    /// The IANA time zone of the days: one of the install's, which `GET /api/v0/metrics` lists,
    /// and the list's first when absent.
    time_zone: Option<String>,
}

/// Exports a range's tokens and estimated cost by day, harness and model: the figures the Usage
/// page shows, which they add up to. Balances without a known day have `undated` in that column.
#[utoipa::path(
    get,
    path = "/api/v0/usage.csv",
    tag = "usage-cost",
    params(UsageCsvParams),
    responses(
        (status = 200, description = "One line per day, harness and model under a line of column names", body = String, content_type = "text/csv",
            headers(("Content-Disposition" = String, description = "An attachment, with the document's file name"))),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn usage_csv(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(UsageCsvParams {
        from,
        to,
        time_zone,
    }): Params<UsageCsvParams>,
) -> Result<Response, Problem> {
    let (now, time_zone) = (
        now(),
        time_zone_or_first(&app.time_zones, time_zone.as_deref())?,
    );
    let range = Period { from, to }
        .range(&app, &time_zone, now, default_range(now))
        .await?;
    let (usage, read) = daily_usage(&app, caller, range, &time_zone).await?;
    let days = days_of(
        &app,
        &time_zone,
        usage.rows.iter().filter_map(|row| row.day),
    )
    .await?;
    let mut csv = Csv::new(
        &[
            &["day", "harness", "model", "calls", "unpriced_calls"],
            USAGE_COLUMNS.as_slice(),
        ]
        .concat(),
    );
    for row in &usage.rows {
        let own = [
            row.day_label(&days),
            row.harness.clone(),
            text_cell(&row.model),
            row.call_count.to_string(),
            row.unpriced_call_count().to_string(),
        ];
        csv.record(
            own.into_iter()
                .chain(usage_cells(&row.tokens, &row.cost_estimated_nano_usd)),
        );
    }
    crate::metrics::counted::complete(
        &app,
        Some(read),
        csv.attached("scry-usage.csv").into_response(),
    )
    .await
}

/// The API boundary's clock, which a range with an open end reads to.
#[expect(
    clippy::disallowed_methods,
    reason = "an export without an end reads up to the moment it is asked for"
)]
fn now() -> DateTime<Utc> {
    Utc::now()
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use scry_schema::TenantId;
    use scry_store::test_util::{
        DedicatedDatabase, hex_id_for, id_literal_for, random, store_call_lines_on,
    };
    use uuid::Uuid;

    use super::*;
    use crate::stored_tests::{
        PROMPT_WORDS, app_reading, client_on, count_calls, get_text, write_prompts,
        write_ranked_sessions,
    };

    #[test]
    fn a_cell_keeps_its_commas_quotes_and_lines_and_runs_no_formula() {
        let mut csv = Csv::new(&["a", "b"]);
        csv.record([
            "x,\"y\"\nz".to_owned(),
            text_cell("=HYPERLINK(\"http://e\")"),
        ]);
        csv.record([text_cell("a-b"), text_cell("-1")]);
        assert_eq!(
            csv.0,
            "a,b\r\n\"x,\"\"y\"\"\nz\",\"'=HYPERLINK(\"\"http://e\"\")\"\r\na-b,'-1\r\n"
        );
    }

    #[test]
    fn a_cost_keeps_every_nano_dollar() {
        for (nano_usd, cell) in [
            (0, "0.000000000"),
            (7, "0.000000007"),
            (12_345_678_901, "12.345678901"),
        ] {
            assert_eq!(usd_cell(nano_usd), cell);
        }
    }

    #[test]
    fn an_exports_path_carries_its_range_encoded() {
        let sessions = Export::Sessions {
            from: Some("2026-12-31T00:00:00+01:00".to_owned()),
            to: None,
        };
        assert_eq!(
            sessions.path(),
            "/api/v0/sessions.csv?from=2026-12-31T00:00:00%2B01:00"
        );
        let usage = Export::Usage {
            from: None,
            to: None,
        };
        assert_eq!(usage.path(), "/api/v0/usage.csv?");
        assert_eq!(
            Export::Session("ab 1?".to_owned()).path(),
            "/api/v0/sessions/ab%201%3F/markdown"
        );
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn a_range_exports_its_sessions_and_its_usage_as_csv() {
        let database = DedicatedDatabase::new("export-csv");
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;
        let writer = client_on(&database);
        write_ranked_sessions(&app, &writer, tenant).await;
        write_prompts(&app, &writer, tenant).await;
        count_calls(&app, &writer, tenant).await;
        let get = async |uri: &str| {
            let (status, headers, text) = get_text(&app, uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {text}");
            assert_eq!(headers[header::CONTENT_TYPE], "text/csv; charset=utf-8");
            if uri.starts_with("/api/v0/usage.csv") || uri.contains("sort=cost") {
                assert_eq!(headers[header::CACHE_CONTROL], "no-store");
            }
            let disposition = headers[header::CONTENT_DISPOSITION]
                .to_str()
                .expect("ASCII");
            assert!(disposition.starts_with("attachment; "), "{disposition}");
            text
        };
        // The value of the column `name` in each line of `csv` after the first. No cell of these
        // columns holds a comma.
        let column = |csv: &str, name: &str| -> Vec<String> {
            let mut lines = csv.lines().map(|line| line.split(',').collect::<Vec<_>>());
            let columns = lines.next().expect("a line of names");
            let at = columns.iter().position(|column| *column == name);
            let at = at.unwrap_or_else(|| panic!("no {name} in {columns:?}"));
            lines.map(|cells| cells[at].to_owned()).collect()
        };

        // The whole of 2026-11-01 in the install's first zone, UTC, the costliest tree first.
        let sessions = get("/api/v0/sessions.csv?from=2026-11-01&to=2026-11-01&sort=cost").await;
        let [root, plan, unknown] = [21, 23, 24].map(|n| hex_id_for(tenant, n));
        assert_eq!(column(&sessions, "id"), [&*unknown, &*plan, &*root]);
        let costs = ["30.000000000", "20.000000000", "4.000000000"];
        assert_eq!(column(&sessions, "cost_usd"), costs);
        assert_eq!(column(&sessions, "spent_usd")[2], "4.000000000");
        assert_eq!(column(&sessions, "subagents"), ["0", "0", "1"]);
        assert_eq!(column(&sessions, "title")[1], "Ship the parser");
        assert!(column(&sessions, "title")[0].contains(PROMPT_WORDS));
        let codex = get("/api/v0/sessions.csv?from=2026-11-01&harness=codex").await;
        assert_eq!(column(&codex, "id"), [&*unknown], "{codex}");

        // The same money and tokens by day, harness and model.
        let usage = get("/api/v0/usage.csv?from=2026-11-01&to=2026-11-01").await;
        assert_eq!(column(&usage, "day"), ["2026-11-01", "2026-11-01"]);
        assert_eq!(column(&usage, "harness"), ["claude-code", "codex"]);
        assert_eq!(column(&usage, "calls"), ["3", "2"]);
        assert_eq!(column(&usage, "output_tokens"), ["150000", "2500000"]);
        assert_eq!(column(&usage, "cost_usd"), ["4.000000000", "50.000000000"]);
        assert_eq!(column(&usage, "plan_value_usd")[1], "20.000000000");
        assert_eq!(column(&usage, "unknown_billing_usd")[1], "30.000000000");
        // A range of more days than one series holds reads the days that hold calls.
        let ever = get("/api/v0/usage.csv?from=1990-01-01&to=2060-01-01").await;
        assert_eq!(ever, usage);
        for range in [
            "from=2020-01-01&to=2020-01-02",
            "from=1990-01-01&to=2020-01-02",
        ] {
            let empty = get(&format!("/api/v0/usage.csv?{range}")).await;
            assert_eq!(empty.lines().count(), 1, "{empty}");
        }

        // A call at 03:00 UTC was made the evening before in Los Angeles. Its model has no known
        // price, which its line says.
        let insert = format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, start_time, end_time, stream, \
             session_id, served_model, output) VALUES ('{tenant}', {}, '2026-11-01 03:00:00', \
             '2026-11-01 03:00:00', '2026-11-01 03:00:05', 'codex.rollout', {}, 'm-unpriced', 7)",
            id_literal_for(tenant, 60),
            id_literal_for(tenant, 24)
        );
        writer.query(&insert).execute().await.expect("writes");
        let unknown = unknown.parse().expect("a session id");
        store_call_lines_on(&writer, tenant, &[unknown]).await;
        count_calls(&app, &writer, tenant).await;
        let west = "&time_zone=America/Los_Angeles";
        for (query, days, unpriced) in [
            (
                "from=2026-11-01&to=2026-11-01",
                &["2026-11-01", "2026-11-01", "2026-11-01"][..],
                &["0", "0", "1"][..],
            ),
            (
                &format!("from=2026-10-31&to=2026-11-01{west}"),
                &["2026-10-31", "2026-11-01", "2026-11-01"],
                &["1", "0", "0"],
            ),
            (
                &format!("from=2026-11-01&to=2026-11-01{west}"),
                &["2026-11-01", "2026-11-01"],
                &["0", "0"],
            ),
        ] {
            let usage = get(&format!("/api/v0/usage.csv?{query}")).await;
            assert_eq!(column(&usage, "day"), days, "{query}");
            assert_eq!(column(&usage, "unpriced_calls"), unpriced, "{query}");
        }

        for uri in [
            "/api/v0/sessions.csv?from=soon",
            "/api/v0/sessions.csv?limit=5",
            "/api/v0/sessions.csv?color=red",
            "/api/v0/usage.csv?from=2026-11-02&to=2026-11-01T00:00:00Z",
            "/api/v0/usage.csv?to=9999-12-31",
            "/api/v0/usage.csv?color=red",
            "/api/v0/usage.csv?time_zone=Asia/Tokyo",
        ] {
            let (status, _, text) = get_text(&app, uri).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {text}");
        }
    }
}
