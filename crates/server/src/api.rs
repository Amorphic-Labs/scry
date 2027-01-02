//! The feature endpoints: one module per feature, each a thin handler per endpoint that resolves
//! the tenant, builds the feature crate's query and runs it. Each module's types are its
//! endpoints' contract.

pub(crate) mod attention;
pub(crate) mod changes;
pub(crate) mod export;
pub(crate) mod period;
pub(crate) mod pipeline_health;
pub(crate) mod quota;
pub(crate) mod sessions;
pub(crate) mod status_line;
pub(crate) mod tools;
pub(crate) mod usage_cost;
pub(crate) mod usage_total;

use std::num::NonZeroU32;
use std::str::FromStr;

use axum::Json;
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request};
use axum::http::request::Parts;
use chrono::{DateTime, FixedOffset};
use scry_query::TimeRange;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use utoipa::IntoParams;

use crate::{Problem, ProblemKind, SignInKey};

/// The whole HTTP/1.0 request `scry` writes to post `body` as JSON to `path` on one of the
/// server's loopback listeners, with a loopback `Host` and the sign-in `key`.
pub(crate) fn loopback_post(path: &str, key: &SignInKey, body: &impl Serialize) -> Vec<u8> {
    let body = serde_json::to_vec(body).expect("a request body serializes");
    let mut request = format!(
        "POST {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        key.expose(),
        body.len()
    )
    .into_bytes();
    request.extend(body);
    request
}

/// Query parameters `T`, parsed where they enter. A query string that doesn't parse into `T`
/// is refused with an invalid-request [`Problem`] naming what failed.
#[derive(Debug)]
pub(crate) struct Params<T>(pub(crate) T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequestParts<S> for Params<T> {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Problem> {
        let Query(params) = Query::from_request_parts(parts, state)
            .await
            .map_err(|rejection| {
                Problem::detailed(ProblemKind::InvalidRequest, rejection.body_text())
            })?;
        Ok(Self(params))
    }
}

/// A JSON request body `T`, parsed where it enters. A body that isn't JSON of `T`'s shape is
/// refused with an invalid-request [`Problem`] naming what failed.
#[derive(Debug)]
pub(crate) struct JsonBody<T>(pub(crate) T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for JsonBody<T> {
    type Rejection = Problem;

    async fn from_request(request: Request, state: &S) -> Result<Self, Problem> {
        let Json(body) = Json::from_request(request, state)
            .await
            .map_err(|rejection| {
                Problem::detailed(ProblemKind::InvalidRequest, rejection.body_text())
            })?;
        Ok(Self(body))
    }
}

/// Path parameters `T`, parsed where they enter. A path that doesn't parse into `T` is refused
/// with an invalid-request [`Problem`] naming what failed.
#[derive(Debug)]
pub(crate) struct PathParams<T>(pub(crate) T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for PathParams<T> {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Problem> {
        let Path(params) = Path::from_request_parts(parts, state)
            .await
            .map_err(|rejection| {
                Problem::detailed(ProblemKind::InvalidRequest, rejection.body_text())
            })?;
        Ok(Self(params))
    }
}

/// A page of a list: absent on the first request, then the previous page's `next_page_token`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct PageParams {
    /// The previous page's `next_page_token`; absent for the first page. An endpoint whose token
    /// fixes more of its first page's request says so in its description.
    pub(crate) page_token: Option<String>,
    /// The most items to return; the endpoint's default when absent.
    #[param(value_type = Option<u32>, minimum = 1, maximum = 1000)]
    pub(crate) limit: Option<PageLimit>,
}

impl PageParams {
    /// The most items the page holds: its `limit`, else 100.
    pub(crate) fn limit_or_default(&self) -> u32 {
        self.limit.map_or(100, |limit| limit.get().get())
    }

    /// Where the page starts, parsed from its `page_token`; `None` for the first page.
    pub(crate) fn cursor<C: FromStr<Err = InvalidPageTokenError>>(
        &self,
    ) -> Result<Option<C>, InvalidPageTokenError> {
        self.page_token.as_deref().map(str::parse).transpose()
    }
}

/// `items`, fetched one past `limit`, cut to `limit`; the last item kept when more follow.
pub(crate) fn next_page<T>(items: &mut Vec<T>, limit: u32) -> Option<&T> {
    let limit = usize::try_from(limit).expect("a page limit fits usize");
    let has_more = items.len() > limit;
    items.truncate(limit);
    has_more.then(|| items.last()).flatten()
}

/// A `page_token` that no page of the list gave.
#[derive(Debug, Error)]
#[error("`page_token` isn't one this list gave")]
pub(crate) struct InvalidPageTokenError;

impl From<InvalidPageTokenError> for Problem {
    fn from(err: InvalidPageTokenError) -> Self {
        Self::detailed(ProblemKind::InvalidRequest, err.to_string())
    }
}

/// The most items one page holds: 1 to 1,000.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "u32")]
pub(crate) struct PageLimit(NonZeroU32);

impl PageLimit {
    /// The most a limit may be.
    pub(crate) const MAX: u32 = 1000;

    /// The limit.
    pub(crate) const fn get(self) -> NonZeroU32 {
        self.0
    }
}

impl TryFrom<u32> for PageLimit {
    type Error = InvalidPageLimitError;

    fn try_from(limit: u32) -> Result<Self, Self::Error> {
        NonZeroU32::new(limit)
            .filter(|limit| limit.get() <= Self::MAX)
            .map(Self)
            .ok_or(InvalidPageLimitError { limit })
    }
}

/// A page limit outside 1 to 1,000.
#[derive(Debug, Error)]
#[error("`limit` must be from 1 to 1000, not {limit}")]
pub(crate) struct InvalidPageLimitError {
    limit: u32,
}

/// The rows a list page holds when the request names no limit.
pub(crate) const DEFAULT_PAGE_LIMIT: u32 = 100;

/// A list page's position, newest first: the row id it lists below (exclusive), from the
/// previous page's token, and its size. A token is that row id.
pub(crate) struct IdPage {
    pub(crate) before: Option<u64>,
    pub(crate) limit: u32,
}

impl IdPage {
    /// The page `page` asks for; a token above the largest row id Postgres can bind is refused.
    pub(crate) fn parse(page: &PageParams) -> Result<Self, Problem> {
        let before = page
            .page_token
            .as_deref()
            .map(|token| {
                token
                    .parse::<i64>()
                    .ok()
                    .and_then(|id| u64::try_from(id).ok())
                    .ok_or_else(|| {
                        Problem::detailed(
                            ProblemKind::InvalidRequest,
                            "`page_token` isn't a token this endpoint returned".to_owned(),
                        )
                    })
            })
            .transpose()?;
        let limit = page.limit.map_or(DEFAULT_PAGE_LIMIT, |l| l.get().get());
        Ok(Self { before, limit })
    }
}

/// A half-open time range, which every list of telemetry requires; [`ListRange`] parses it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct RangeParams {
    /// The range's start, RFC 3339 with an offset; included.
    pub(crate) from: DateTime<FixedOffset>,
    /// The range's end, RFC 3339 with an offset; excluded.
    pub(crate) to: DateTime<FixedOffset>,
}

/// A list's time range, parsed from its [`RangeParams`] where it enters; a range that is empty
/// or that the store can't bind is refused with an invalid-request [`Problem`].
#[derive(Debug)]
pub(crate) struct ListRange(pub(crate) TimeRange);

impl<S: Send + Sync> FromRequestParts<S> for ListRange {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Problem> {
        let Params(range) = Params::<RangeParams>::from_request_parts(parts, state).await?;
        range.try_into()
    }
}

impl TryFrom<RangeParams> for ListRange {
    type Error = Problem;

    fn try_from(RangeParams { from, to }: RangeParams) -> Result<Self, Problem> {
        Ok(Self(TimeRange::new(from.to_utc(), to.to_utc())?))
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use tower::ServiceExt as _;

    use super::*;

    async fn status(uri: &str) -> StatusCode {
        Router::new()
            .route(
                "/sessions",
                get(|_: sessions::SessionListQuery| async { StatusCode::NOT_IMPLEMENTED }),
            )
            .route(
                "/route-hint",
                get(|Params(_): Params<quota::RouteHintParams>| async {
                    StatusCode::NOT_IMPLEMENTED
                }),
            )
            .oneshot(
                Request::get(uri)
                    .body(Body::empty())
                    .expect("a valid request"),
            )
            .await
            .expect("the router is infallible")
            .status()
    }

    #[tokio::test]
    async fn list_parameters_are_refused_where_they_enter() {
        // A request whose parameters parse reaches the stand-in handlers, which answer 501.
        let range = "from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z";
        let cases = [
            (format!("/sessions?{range}"), StatusCode::NOT_IMPLEMENTED),
            (
                "/sessions?from=2026-01-02T00:00:00Z&to=2026-01-01T00:00:00Z".to_owned(),
                StatusCode::BAD_REQUEST,
            ),
            (
                "/sessions?to=2026-01-02T00:00:00Z".to_owned(),
                StatusCode::BAD_REQUEST,
            ),
            (
                format!("/sessions?{range}&limit=1000"),
                StatusCode::NOT_IMPLEMENTED,
            ),
            (
                format!("/sessions?{range}&limit=0"),
                StatusCode::BAD_REQUEST,
            ),
            (
                format!("/sessions?{range}&limit=1001"),
                StatusCode::BAD_REQUEST,
            ),
            (
                format!("/sessions?{range}&harness=codex"),
                StatusCode::NOT_IMPLEMENTED,
            ),
            (
                format!("/sessions?{range}&harness=Claude%20Code"),
                StatusCode::BAD_REQUEST,
            ),
            (
                format!("/sessions?{range}&harness=codex&harness=claude-code&status=error"),
                StatusCode::NOT_IMPLEMENTED,
            ),
            (
                format!("/sessions?{range}&status=running"),
                StatusCode::BAD_REQUEST,
            ),
            (
                format!("/sessions?{range}&background=yes"),
                StatusCode::BAD_REQUEST,
            ),
            (
                format!("/sessions?{range}&background=true&background=false"),
                StatusCode::BAD_REQUEST,
            ),
            (
                format!("/sessions?{range}&statuses=error"),
                StatusCode::BAD_REQUEST,
            ),
            ("/route-hint".to_owned(), StatusCode::NOT_IMPLEMENTED),
            (
                "/route-hint?harness=Claude%20Code".to_owned(),
                StatusCode::BAD_REQUEST,
            ),
        ];
        for (uri, expected) in cases {
            assert_eq!(status(&uri).await, expected, "{uri}");
        }
    }

    #[derive(Deserialize)]
    struct Named {
        #[expect(dead_code, reason = "only its parse is tested")]
        name: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum Kind {
        Host,
    }

    #[tokio::test]
    async fn a_body_or_path_that_doesnt_parse_is_refused_as_a_problem() {
        let router = Router::new().route(
            "/{kind}",
            axum::routing::post(
                |PathParams(Kind::Host): PathParams<Kind>, JsonBody(_): JsonBody<Named>| async {
                    StatusCode::NO_CONTENT
                },
            ),
        );
        let cases = [
            (
                "/host",
                "application/json",
                r#"{"name":"n"}"#,
                StatusCode::NO_CONTENT,
            ),
            ("/host", "application/json", "{", StatusCode::BAD_REQUEST),
            (
                "/host",
                "application/json",
                r#"{"name":1}"#,
                StatusCode::BAD_REQUEST,
            ),
            (
                "/host",
                "text/plain",
                r#"{"name":"n"}"#,
                StatusCode::BAD_REQUEST,
            ),
            (
                "/nobody",
                "application/json",
                r#"{"name":"n"}"#,
                StatusCode::BAD_REQUEST,
            ),
        ];
        for (uri, content_type, body, expected) in cases {
            let response = router
                .clone()
                .oneshot(
                    Request::post(uri)
                        .header("content-type", content_type)
                        .body(Body::from(body))
                        .expect("a valid request"),
                )
                .await
                .expect("the router is infallible");
            assert_eq!(response.status(), expected, "{uri} {body}");
            if expected != StatusCode::NO_CONTENT {
                assert_eq!(
                    response.headers()["content-type"],
                    "application/problem+json",
                    "{uri} {body}"
                );
            }
        }
    }

    #[test]
    fn a_page_hands_on_its_last_row_only_when_more_follow() {
        for (fetched, last, kept) in [
            (vec![9, 7, 4, 2], Some(4), vec![9, 7, 4]),
            (vec![9, 7, 4], None, vec![9, 7, 4]),
            (vec![9, 7], None, vec![9, 7]),
            (vec![], None, vec![]),
        ] {
            let mut rows = fetched;
            assert_eq!(next_page(&mut rows, 3).copied(), last);
            assert_eq!(rows, kept);
        }
    }

    #[test]
    fn a_page_token_past_the_largest_bindable_row_id_is_refused() {
        let page = |token: &str| PageParams {
            page_token: Some(token.to_owned()),
            limit: None,
        };
        assert_eq!(
            IdPage::parse(&page("9223372036854775807"))
                .ok()
                .map(|page| page.before),
            Some(Some(9_223_372_036_854_775_807))
        );
        for refused in ["9223372036854775808", "18446744073709551615", "-1", "x"] {
            assert!(IdPage::parse(&page(refused)).is_err(), "{refused}");
        }
    }
}
