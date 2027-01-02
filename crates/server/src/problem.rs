//! RFC 9457 problem details, the API's one error shape.

use std::error::Error;
use std::time::Duration;

use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use scry_query::InvalidTimeRangeError;
use scry_store::server::mcp::QuerySqlError;
use serde::Serialize;
use tracing::{debug, warn};
use utoipa::ToSchema;

/// An error kind, with a stable `type` URI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProblemKind {
    /// The request's parameters don't parse or don't fit the resource.
    InvalidRequest,
    /// The caller shows neither the sign-in key nor a signed-in browser's cookie.
    SignedOut,
    /// A write that a page of another origin made with this browser's cookie.
    CrossOrigin,
    /// The resource doesn't exist.
    NotFound,
    /// A requested usage table has expired or was removed.
    TableGone,
    /// A body that parses but breaks a field's rules; `errors` names each field.
    Validation,
    /// A request that conflicts with the resource's state: a create or update that breaks a
    /// unique key.
    Conflict,
    /// The server failed; the detail carries internal error text only on the loopback admin
    /// listener.
    Internal,
    /// A query that changes a ClickHouse setting, which the read-only reader refuses.
    SettingRefused,
    /// ClickHouse refused a query for load or it waited out its reader turn, another backtest
    /// holds the backtests' gate, or a backtest's run waited out a replay's swap; the same request
    /// may pass after `retry_after`.
    Busy,
}

impl ProblemKind {
    const fn parts(self) -> (&'static str, &'static str, StatusCode) {
        match self {
            Self::InvalidRequest => (
                "/problems/invalid-request",
                "Invalid request",
                StatusCode::BAD_REQUEST,
            ),
            Self::SignedOut => (
                "/problems/signed-out",
                "Signed out",
                StatusCode::UNAUTHORIZED,
            ),
            Self::CrossOrigin => (
                "/problems/cross-origin",
                "Cross-origin request",
                StatusCode::FORBIDDEN,
            ),
            Self::NotFound => ("/problems/not-found", "Not found", StatusCode::NOT_FOUND),
            Self::TableGone => ("/problems/table-gone", "Usage table gone", StatusCode::GONE),
            Self::Validation => (
                "/problems/validation",
                "Validation failed",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            Self::Conflict => ("/problems/conflict", "Conflict", StatusCode::CONFLICT),
            Self::Internal => (
                "/problems/internal",
                "Internal error",
                StatusCode::INTERNAL_SERVER_ERROR,
            ),
            Self::SettingRefused => (
                "/problems/setting-refused",
                "Setting refused",
                StatusCode::UNPROCESSABLE_ENTITY,
            ),
            Self::Busy => ("/problems/busy", "Busy", StatusCode::SERVICE_UNAVAILABLE),
        }
    }
}

// Built only from a `ProblemKind`, so its type, title and status always agree. The doc
// comment below is the OpenAPI schema's description.
/// A problem details body (`application/problem+json`). `detail` never holds a secret, and holds
/// internal error text only in a failed replay's answer on the loopback admin listener.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct Problem {
    /// A URI reference naming the error kind; stable.
    #[serde(rename = "type")]
    kind: String,
    /// A short summary of the kind.
    title: String,
    /// The HTTP status.
    status: u16,
    /// What went wrong with this request, when there is more to say.
    #[schema(required = true)]
    detail: Option<String>,
    /// On a validation problem, each field that broke its rules; absent otherwise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<FieldError>,
    /// On a busy problem, the seconds to wait before sending the request again, as the
    /// `Retry-After` header says; absent otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    retry_after: Option<u32>,
}

/// The seconds a query ClickHouse refused for load asks the caller to wait: about one Usage page
/// query's run on a real install, after which the refused query has usually freed its memory.
const BUSY_RETRY_AFTER_SECONDS: u32 = 5;

/// One body field, or query parameter, that broke its rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct FieldError {
    /// The field, as a JSON pointer into the body (`/threshold`), or a query parameter's name
    /// after a slash (`/span_seconds`).
    pub(crate) field: String,
    /// What is wrong with it.
    pub(crate) message: String,
}

impl Problem {
    /// Whether this problem has the given kind, regardless of its details.
    pub(crate) fn is(&self, kind: ProblemKind) -> bool {
        self.kind == kind.parts().0
    }

    /// A problem of `kind` with nothing more to say.
    pub(crate) fn new(kind: ProblemKind) -> Self {
        Self::build(kind, None)
    }

    /// A problem of `kind` with a `detail` for the caller, which holds internal error text only
    /// on the loopback admin listener.
    pub(crate) fn detailed(kind: ProblemKind, detail: String) -> Self {
        Self::build(kind, Some(detail))
    }

    /// A busy problem saying why, which asks the caller to send the request again after
    /// `retry_after`, in whole seconds.
    pub(crate) fn busy(detail: String, retry_after: Duration) -> Self {
        Self {
            retry_after: Some(u32::try_from(retry_after.as_secs()).unwrap_or(u32::MAX)),
            ..Self::detailed(ProblemKind::Busy, detail)
        }
    }

    /// A validation problem naming each field that broke its rules.
    pub(crate) fn validation(errors: Vec<FieldError>) -> Self {
        Self {
            errors,
            ..Self::new(ProblemKind::Validation)
        }
    }

    /// The problem with each field's JSON pointer renamed by `rename`, for a caller that names
    /// the body's fields otherwise.
    pub(crate) fn rename_fields(mut self, rename: impl Fn(&str) -> Option<&'static str>) -> Self {
        for error in &mut self.errors {
            if let Some(renamed) = rename(&error.field) {
                renamed.clone_into(&mut error.field);
            }
        }
        self
    }

    /// The answer to a request a store or the tenant resolver failed: the error is logged here,
    /// at warn without its causes so the operator sees it (the error of a failed feature query
    /// names its query id) and no query text reaches the log, and never reaches the caller. A
    /// refusal for load, or a query that waited out its reader turn, answers busy, which the
    /// caller may send again.
    pub(crate) fn internal(err: impl Error + 'static) -> Self {
        // The error alone at warn: its causes can quote ClickHouse's message, and with it the
        // query's text, so they go at debug.
        warn!(error = %err, "request failed");
        debug!(error = &err as &dyn Error, "request failed");
        if scry_store::is_busy(&err) {
            return Self {
                retry_after: Some(BUSY_RETRY_AFTER_SECONDS),
                ..Self::new(ProblemKind::Busy)
            };
        }
        Self::new(ProblemKind::Internal)
    }

    fn build(kind: ProblemKind, detail: Option<String>) -> Self {
        let (uri, title, status) = kind.parts();
        Self {
            kind: uri.to_owned(),
            title: title.to_owned(),
            status: status.as_u16(),
            detail,
            errors: Vec::new(),
            retry_after: None,
        }
    }
}

impl From<InvalidTimeRangeError> for Problem {
    /// An invalid-request problem naming what is wrong with `from` and `to`.
    fn from(err: InvalidTimeRangeError) -> Self {
        RangeNames::RANGE.invalid(&err)
    }
}

/// The query parameters that bound a range, as a problem names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RangeNames {
    /// The start's, included.
    pub(crate) from: &'static str,
    /// The end's, excluded.
    pub(crate) to: &'static str,
}

impl RangeNames {
    /// A request's range: `from` and `to`.
    pub(crate) const RANGE: Self = Self {
        from: "from",
        to: "to",
    };

    /// An invalid-request problem naming what is wrong with the range these parameters bound.
    pub(crate) fn invalid(self, err: &InvalidTimeRangeError) -> Problem {
        let Self { from, to } = self;
        let detail = match err {
            InvalidTimeRangeError::Empty { .. } => format!("`{to}` must be after `{from}`"),
            InvalidTimeRangeError::OutOfRange { .. } => {
                format!("`{from}` and `{to}` must fall between 1677-09-21 and 2262-04-11")
            }
        };
        Problem::detailed(ProblemKind::InvalidRequest, detail)
    }
}

/// What the author of SQL that ClickHouse refused reads about it: ClickHouse's own message, the
/// timeout the query ran past, or the clause to leave out; `None` for a failure that isn't theirs.
/// A refusal for load keeps its message here, and its callers answer it busy first.
pub(crate) fn sql_refusal_message(err: &QuerySqlError) -> Option<String> {
    match err {
        QuerySqlError::Refused { message, .. } => Some(message.clone()),
        QuerySqlError::TimedOut { timeout, .. } => Some(format!(
            "the query ran past {} s and was stopped",
            timeout.as_secs()
        )),
        QuerySqlError::Decode { .. } => Some(
            "the answer isn't JSONCompactEachRowWithProgress, the format scry reads: leave \
             the FORMAT clause out"
                .to_owned(),
        ),
        QuerySqlError::CheckReader { .. }
        | QuerySqlError::Bind { .. }
        | QuerySqlError::OtherTenant { .. }
        | QuerySqlError::WaitForTurn { .. }
        | QuerySqlError::Read { .. } => None,
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.status).expect("a Problem's status comes from a StatusCode");
        let retry_after = self.retry_after;
        let mut response = (
            status,
            [(header::CONTENT_TYPE, "application/problem+json")],
            axum::Json(self),
        )
            .into_response();
        if let Some(seconds) = retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_refused_for_load_answers_busy_with_when_to_retry_and_another_failure_internal() {
        let refused = clickhouse::error::Error::BadResponse(
            "Code: 241. DB::Exception: (total) memory limit exceeded".to_owned(),
        );
        let busy = Problem::internal(refused);
        let body = serde_json::to_value(&busy).expect("serializes");
        assert_eq!(
            (&body["type"], &body["retry_after"]),
            (&"/problems/busy".into(), &5.into())
        );
        let response = busy.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "5");

        let refused_sql = || QuerySqlError::Refused {
            database: scry_store::DatabaseName::for_target(&scry_store::Target::Install),
            code: Some(scry_store::server::mcp::ErrorCode(241)),
            message: "Code: 241. DB::Exception: memory limit exceeded".to_owned(),
        };
        assert!(
            sql_refusal_message(&refused_sql()).is_some(),
            "a refusal for load keeps its message for a run's record"
        );
        let response = Problem::internal(refused_sql()).into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

        let failed = clickhouse::error::Error::BadResponse("Code: 60. DB::Exception".to_owned());
        let response = Problem::internal(failed).into_response();
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!response.headers().contains_key(header::RETRY_AFTER));
    }

    #[test]
    fn a_query_that_got_no_reader_turn_answers_busy() {
        let no_turn = scry_store::ClickHouseQueryError::WaitForTurn {
            database: scry_store::DatabaseName::for_target(&scry_store::Target::Install),
            source: scry_store::NoReaderTurnError,
        };
        let response = Problem::internal(no_turn).into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "5");
    }
}
