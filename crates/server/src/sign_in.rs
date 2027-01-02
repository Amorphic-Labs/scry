//! The sign-in in front of the API, MCP and the admin API. An install has one key. Programs send
//! it as a bearer token; `scry open` puts a short-lived code made from it in a link, which a
//! browser trades for a cookie. The server stores no sign-in: codes and cookies are signed with
//! the key, so a restart keeps them and a new key ends them all.

use std::fmt;
use std::sync::Arc;

use axum::extract::{MatchedPath, Request, State};
use axum::http::header::{
    AUTHORIZATION, COOKIE, HOST, ORIGIN, REFERRER_POLICY, SET_COOKIE, WWW_AUTHENTICATE,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use base64::Engine as _;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, KeyInit as _, Mac as _};
use serde::Deserialize;
use sha2::Sha256;
use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, ToSchema};

use crate::{Problem, ProblemKind, host, link};

/// How long a link from `scry open` signs a browser in.
const LINK_LIFETIME: TimeDelta = TimeDelta::minutes(10);

/// How long a browser stays signed in without a visit.
const COOKIE_LIFETIME: TimeDelta = TimeDelta::days(90);

/// How old a cookie grows before a request renews it.
const COOKIE_RENEWAL_AGE: TimeDelta = TimeDelta::days(1);

/// The one API route besides the sign-in that answers a signed-out caller: `scry status` and
/// service checks read it, and it says only whether the stores answer and which build runs.
const HEALTH_PATH: &str = "/api/v0/health";

/// An install's sign-in key. Its `Debug` never shows it.
#[derive(Clone)]
pub struct SignInKey(Arc<str>);

impl fmt::Debug for SignInKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SignInKey(<redacted>)")
    }
}

/// What a signed code is for, so a link's code never passes as a cookie.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    Link,
    Cookie,
}

impl Purpose {
    const fn label(self) -> &'static str {
        match self {
            Self::Link => "link",
            Self::Cookie => "cookie",
        }
    }

    const fn lifetime(self) -> TimeDelta {
        match self {
            Self::Link => LINK_LIFETIME,
            Self::Cookie => COOKIE_LIFETIME,
        }
    }
}

impl SignInKey {
    /// Wraps a key read from `secrets.env`.
    pub fn new(key: &str) -> Self {
        Self(key.into())
    }

    /// The key itself, for the `Authorization: Bearer` header a program sends.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// A link to the app at `base`, such as `http://127.0.0.1:4320`, that signs in the browser
    /// that opens it within the next 10 minutes. The code sits in the fragment, which browsers
    /// send to no server or proxy.
    pub fn link(&self, base: &str) -> String {
        format!("{base}/#sign-in={}", self.code(Purpose::Link, link::now()))
    }

    /// A code for `purpose`, valid from `now` for its lifetime: `<expiry, Unix seconds>.<MAC>`.
    fn code(&self, purpose: Purpose, now: DateTime<Utc>) -> String {
        let expires = (now + purpose.lifetime()).timestamp();
        let mac = self.mac(purpose.label(), &expires.to_string()).finalize();
        format!(
            "{expires}.{}",
            BASE64_URL_SAFE_NO_PAD.encode(mac.into_bytes())
        )
    }

    /// When `code` expires, if this key made it for `purpose` and it is still valid at `now`.
    fn expiry(&self, purpose: Purpose, code: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        let (expires, mac) = code.split_once('.')?;
        self.mac(purpose.label(), expires)
            .verify_slice(&BASE64_URL_SAFE_NO_PAD.decode(mac).ok()?)
            .ok()?;
        let expires = DateTime::from_timestamp(expires.parse().ok()?, 0)?;
        (now < expires).then_some(expires)
    }

    /// Whether `given` is this key, compared as MACs so the time taken says nothing about it.
    fn is(&self, given: &str) -> bool {
        let own = self.mac("key", &self.0).finalize().into_bytes();
        self.mac("key", given).verify_slice(&own).is_ok()
    }

    fn mac(&self, label: &str, text: &str) -> Hmac<Sha256> {
        Hmac::<Sha256>::new_from_slice(self.0.as_bytes())
            .expect("HMAC takes a key of any length")
            .chain_update(label)
            .chain_update([0])
            .chain_update(text)
    }
}

/// How the OpenAPI document says a program signs its requests in.
pub(crate) struct SignInScheme;

impl Modify for SignInScheme {
    fn modify(&self, doc: &mut utoipa::openapi::OpenApi) {
        let bearer = HttpBuilder::new()
            .scheme(HttpAuthScheme::Bearer)
            .description(Some(
                "The key `scry open --key` prints. A browser sends the cookie it got from \
                 `POST /api/v0/sign-in` instead.",
            ))
            .build();
        let components = doc.components.get_or_insert_default();
        components.add_security_scheme("sign_in_key", SecurityScheme::Http(bearer));
    }
}

/// `api` behind the sign-in, with the route that signs a browser in beside it.
pub(crate) fn api_behind_sign_in(api: Router, key: &SignInKey) -> Router {
    Router::new()
        .route("/api/v0/sign-in", post(sign_in))
        .layer(middleware::from_fn(host::local_host))
        .with_state(key.clone())
        .merge(behind_sign_in(api, key))
        .layer(middleware::map_response(with_browser_guards))
}

/// `response` with the headers that keep a browser from taking a body for another type than it
/// states, as a tool's output served as text could be a script, and from telling another site the
/// address of the page a link was on, which names a session.
async fn with_browser_guards(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    response
}

/// `routes`, each answering only a signed-in caller, except [`HEALTH_PATH`]. The fallback, which
/// serves the web app's own files, stays open, since those files hold no data and show the
/// sign-in page.
pub(crate) fn behind_sign_in(routes: Router, key: &SignInKey) -> Router {
    routes.layer(middleware::from_fn_with_state(key.clone(), check))
}

/// Passes on a request that shows the key or a browser's cookie, and answers any other with 401.
async fn check(
    State(key): State<SignInKey>,
    matched: Option<MatchedPath>,
    request: Request,
    next: Next,
) -> Response {
    // Going by the matched route, not the path's text, leaves no spelling of a path that reaches a
    // handler unchecked.
    if matched.is_none_or(|matched| matched.as_str() == HEALTH_PATH) {
        return next.run(request).await;
    }
    let headers = request.headers();
    if let Some(given) = bearer(headers) {
        return if key.is(given) {
            next.run(request).await
        } else {
            signed_out("this isn't the install's sign-in key")
        };
    }

    let cookie = BrowserCookie::of(headers);
    let now = link::now();
    let Some(expires) = cookie.expiry(headers, &key, now) else {
        return signed_out("open the link `scry open` prints, or send the sign-in key");
    };
    // SameSite=Strict still sends the cookie from an app on another port of this host, and from
    // the other machines of a tailnet, so a write must also come from the app's own origin.
    if !request.method().is_safe() && is_cross_origin(headers) {
        return Problem::new(ProblemKind::CrossOrigin).into_response();
    }
    let renewed = (expires - now < COOKIE_LIFETIME - COOKIE_RENEWAL_AGE)
        .then(|| cookie.header(&key.code(Purpose::Cookie, now)));
    let mut response = next.run(request).await;
    if let Some(renewed) = renewed {
        response.headers_mut().append(SET_COOKIE, renewed);
    }
    response
}

/// What signs a browser in: the code from a link `scry open` printed, or the install's key.
// No `Debug`, so no log line can print it.
#[derive(Deserialize, ToSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum SignInRequest {
    /// The code after `#sign-in=` in the link, which works for 10 minutes.
    Code(String),
    /// The install's sign-in key, as `scry open --key` prints it.
    Key(String),
}

/// Signs a browser in: sets a cookie that every other operation takes in place of the key. A
/// program sends the key itself, as a bearer token, and needs no sign-in.
#[utoipa::path(
    post,
    path = "/api/v0/sign-in",
    request_body = SignInRequest,
    security(()),
    responses(
        (status = 204, description = "Signed in; the cookie lasts until 90 days pass without a visit"),
        (status = 401, description = "The link expired, or the code or key isn't this install's", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn sign_in(
    State(key): State<SignInKey>,
    headers: HeaderMap,
    Json(request): Json<SignInRequest>,
) -> Response {
    let now = link::now();
    let cookie = BrowserCookie::of(&headers);
    let refusal = match request {
        // An old link opened in a browser that is still signed in opens the app.
        SignInRequest::Code(code) => key
            .expiry(Purpose::Link, &code, now)
            .or_else(|| cookie.expiry(&headers, &key, now))
            .is_none()
            .then_some("the link has expired or isn't this install's"),
        SignInRequest::Key(given) => {
            (!key.is(&given)).then_some("this isn't the install's sign-in key")
        }
    };
    if let Some(refusal) = refusal {
        return signed_out(refusal);
    }
    let cookie = cookie.header(&key.code(Purpose::Cookie, now));
    (StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]).into_response()
}

fn signed_out(detail: &str) -> Response {
    let problem = Problem::detailed(ProblemKind::SignedOut, detail.to_owned());
    ([(WWW_AUTHENTICATE, "Bearer")], problem).into_response()
}

/// The token of an `Authorization: Bearer` header.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, token) = headers.get(AUTHORIZATION)?.to_str().ok()?.split_once(' ')?;
    scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
}

/// Whether a browser says a page of another origin made the request. Browsers send
/// `Sec-Fetch-Site` to HTTPS and loopback addresses, and `Origin` with every write.
fn is_cross_origin(headers: &HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return site != "same-origin" && site != "none";
    }
    headers.get(ORIGIN).is_some_and(|origin| {
        let host = origin
            .to_str()
            .ok()
            .and_then(|origin| Some(origin.split_once("://")?.1));
        host.map(str::as_bytes) != headers.get(HOST).map(HeaderValue::as_bytes)
    })
}

/// The sign-in cookie at the address a browser used. A browser sends a host's cookies to every
/// port of it, so the name carries the port, and two scry servers on one host keep their own.
#[derive(Clone, Debug, PartialEq, Eq)]
struct BrowserCookie {
    name: String,
    is_https: bool,
}

impl BrowserCookie {
    fn of(headers: &HeaderMap) -> Self {
        // Tailscale Serve ends the HTTPS connection and says so in this header.
        let is_https = headers
            .get("x-forwarded-proto")
            .is_some_and(|proto| proto == "https");
        let port = headers
            .get(HOST)
            .and_then(|host| Some(host.to_str().ok()?.rsplit_once(':')?.1))
            .filter(|port| !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()));
        // A browser takes a `__Host-` cookie only from the host itself over HTTPS, so no other
        // machine of the tailnet can plant one.
        let prefix = if is_https { "__Host-" } else { "" };
        let name = match port {
            Some(port) => format!("{prefix}scry_{port}"),
            None => format!("{prefix}scry"),
        };
        Self { name, is_https }
    }

    /// When the sign-in the request's cookie holds ends; `None` for a signed-out browser.
    fn expiry(
        &self,
        headers: &HeaderMap,
        key: &SignInKey,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let code = headers
            .get_all(COOKIE)
            .iter()
            .filter_map(|cookies| cookies.to_str().ok())
            .flat_map(|cookies| cookies.split(';'))
            .filter_map(|cookie| cookie.trim().split_once('='))
            .find_map(|(name, value)| (name == self.name).then_some(value))?;
        key.expiry(Purpose::Cookie, code, now)
    }

    /// The `Set-Cookie` value that stores `code`. Scripts can't read it, and no other site's page
    /// can send it.
    fn header(&self, code: &str) -> HeaderValue {
        let Self { name, is_https } = self;
        let secure = if *is_https { "; Secure" } else { "" };
        let max_age = COOKIE_LIFETIME.num_seconds();
        HeaderValue::try_from(format!(
            "{name}={code}; Path=/; Max-Age={max_age}; HttpOnly; SameSite=Strict{secure}"
        ))
        .expect("digits, base64 and a port are visible ASCII")
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Method;
    use axum::http::request::Builder;
    use axum::routing::get;
    use proptest::prelude::*;
    use tower::ServiceExt as _;

    use super::*;
    use crate::link::now;

    const LOOPBACK: &str = "127.0.0.1:4320";

    fn key() -> SignInKey {
        SignInKey::new("synthetic-key")
    }

    /// An API with one route to read, one to write, the health route and the web app's files.
    fn app() -> Router {
        let api = Router::new()
            .route(
                "/api/v0/sessions",
                get(|| async { "read" }).post(|| async { "written" }),
            )
            .route(HEALTH_PATH, get(|| async { "up" }))
            .route("/mcp", post(|| async { "answered" }))
            .fallback(|| async { "the web app" });
        api_behind_sign_in(api, &key())
    }

    async fn answer(request: Builder) -> Response {
        let request = request.body(Body::empty()).expect("a valid request");
        app()
            .oneshot(request)
            .await
            .expect("the router is infallible")
    }

    /// Signs in at `host` with `body`, over HTTPS as Tailscale Serve passes it on when `is_https`.
    async fn signed_in(host: &str, is_https: bool, body: String) -> Response {
        let request = Request::post("/api/v0/sign-in")
            .header(HOST, host)
            .header("content-type", "application/json");
        let request = if is_https {
            request.header("x-forwarded-proto", "https")
        } else {
            request
        };
        let request = request.body(Body::from(body)).expect("a valid request");
        app()
            .oneshot(request)
            .await
            .expect("the router is infallible")
    }

    fn set_cookie(response: &Response) -> &str {
        response.headers()[SET_COOKIE].to_str().expect("ASCII")
    }

    fn code_body(code: &str) -> String {
        serde_json::json!({ "code": code }).to_string()
    }

    fn link_body() -> String {
        code_body(&key().code(Purpose::Link, now()))
    }

    #[tokio::test]
    async fn a_signed_out_caller_gets_only_the_health_and_the_apps_files() {
        for (request, status) in [
            (Request::get("/api/v0/sessions"), StatusCode::UNAUTHORIZED),
            (Request::post("/api/v0/sessions"), StatusCode::UNAUTHORIZED),
            (Request::post("/mcp"), StatusCode::UNAUTHORIZED),
            (Request::get(HEALTH_PATH), StatusCode::OK),
            (Request::get("/"), StatusCode::OK),
            (Request::get("/sessions/abc"), StatusCode::OK),
        ] {
            let shown = format!("{request:?}");
            assert_eq!(answer(request).await.status(), status, "{shown}");
        }
    }

    #[tokio::test]
    async fn every_answer_keeps_its_type_and_its_address_from_other_sites() {
        for request in [
            Request::get("/"),
            Request::get(HEALTH_PATH),
            Request::get("/api/v0/sessions"),
            Request::post("/api/v0/sign-in"),
        ] {
            let shown = format!("{request:?}");
            let response = answer(request).await;
            let headers = response.headers();
            assert_eq!(headers[X_CONTENT_TYPE_OPTIONS], "nosniff", "{shown}");
            assert_eq!(headers[REFERRER_POLICY], "same-origin", "{shown}");
        }
    }

    #[tokio::test]
    async fn a_program_sends_the_key_as_a_bearer_token() {
        for (token, status) in [
            ("Bearer synthetic-key", StatusCode::OK),
            ("bearer synthetic-key", StatusCode::OK),
            ("Bearer synthetic-ke", StatusCode::UNAUTHORIZED),
            ("Bearer ", StatusCode::UNAUTHORIZED),
            ("Basic synthetic-key", StatusCode::UNAUTHORIZED),
        ] {
            let request = Request::post("/mcp").header(AUTHORIZATION, token);
            assert_eq!(answer(request).await.status(), status, "{token}");
        }
        // A link's code opens only the sign-in route.
        let code = key().code(Purpose::Link, now());
        let request =
            Request::get("/api/v0/sessions").header(AUTHORIZATION, format!("Bearer {code}"));
        assert_eq!(answer(request).await.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn a_link_signs_a_browser_in_at_the_address_it_used() {
        let tailnet = ["scry", "example-tailnet", "ts", "net"].join(".");
        for (host, is_https, name, attributes) in [
            (LOOPBACK, false, "scry_4320", "HttpOnly; SameSite=Strict"),
            (
                &*tailnet,
                true,
                "__Host-scry",
                "HttpOnly; SameSite=Strict; Secure",
            ),
        ] {
            let response = signed_in(host, is_https, link_body()).await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
            let (cookie, rest) = set_cookie(&response).split_once("; ").expect("attributes");
            assert_eq!(rest, format!("Path=/; Max-Age=7776000; {attributes}"));
            assert_eq!(cookie.split_once('=').expect("a value").0, name);

            let read = |host: &str, proto: &str| {
                Request::get("/api/v0/sessions")
                    .header(HOST, host)
                    .header("x-forwarded-proto", proto)
                    .header(COOKIE, format!("other=1; {cookie}"))
            };
            let proto = if is_https { "https" } else { "http" };
            let response = answer(read(host, proto)).await;
            assert_eq!(response.status(), StatusCode::OK);
            assert!(
                !response.headers().contains_key(SET_COOKIE),
                "a fresh cookie stays"
            );
            // Another scry on the same host has its own cookie.
            let response = answer(read("127.0.0.1:5320", proto)).await;
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
    }

    #[tokio::test]
    async fn the_key_signs_in_and_expired_or_foreign_codes_dont() {
        let refused = StatusCode::UNAUTHORIZED;
        let stale = now() - LINK_LIFETIME;
        for (body, status) in [
            (
                r#"{"key":"synthetic-key"}"#.to_owned(),
                StatusCode::NO_CONTENT,
            ),
            (r#"{"key":"another-key"}"#.to_owned(), refused),
            (code_body(&key().code(Purpose::Link, stale)), refused),
            (code_body(&key().code(Purpose::Cookie, now())), refused),
            (
                code_body(&SignInKey::new("another-key").code(Purpose::Link, now())),
                refused,
            ),
        ] {
            let response = signed_in(LOOPBACK, false, body.clone()).await;
            assert_eq!(response.status(), status, "{body}");
            assert_eq!(
                response.headers().contains_key(SET_COOKIE),
                status != refused
            );
        }
    }

    #[tokio::test]
    async fn an_expired_link_opens_the_app_in_a_browser_still_signed_in() {
        let body = code_body(&key().code(Purpose::Link, now() - LINK_LIFETIME));
        for (made, status) in [
            (now(), StatusCode::NO_CONTENT),
            (now() - COOKIE_LIFETIME, StatusCode::UNAUTHORIZED),
        ] {
            let request = Request::post("/api/v0/sign-in")
                .header(HOST, LOOPBACK)
                .header("content-type", "application/json")
                .header(
                    COOKIE,
                    format!("scry_4320={}", key().code(Purpose::Cookie, made)),
                )
                .body(Body::from(body.clone()))
                .expect("a valid request");
            let response = app()
                .oneshot(request)
                .await
                .expect("the router is infallible");
            assert_eq!(response.status(), status);
        }
    }

    #[tokio::test]
    async fn another_origins_page_cant_write_with_the_browsers_cookie() {
        let cookie = format!("scry_4320={}", key().code(Purpose::Cookie, now()));
        let (own, other) = ("http://127.0.0.1:4320", "http://127.0.0.1:3000");
        for (name, value, status) in [
            ("sec-fetch-site", "same-origin", StatusCode::OK),
            ("sec-fetch-site", "same-site", StatusCode::FORBIDDEN),
            ("sec-fetch-site", "cross-site", StatusCode::FORBIDDEN),
            (ORIGIN.as_str(), own, StatusCode::OK),
            (ORIGIN.as_str(), other, StatusCode::FORBIDDEN),
            (ORIGIN.as_str(), "null", StatusCode::FORBIDDEN),
        ] {
            let request = |method: Method| {
                Request::builder()
                    .method(method)
                    .uri("/api/v0/sessions")
                    .header(HOST, LOOPBACK)
                    .header(COOKIE, &cookie)
                    .header(name, value)
            };
            let written = answer(request(Method::POST)).await;
            assert_eq!(written.status(), status, "{name}: {value}");
            // A read answers, and the browser keeps the answer from the other origin's page.
            assert_eq!(answer(request(Method::GET)).await.status(), StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn a_visit_renews_a_cookie_older_than_a_day() {
        let old = key().code(Purpose::Cookie, now() - TimeDelta::days(2));
        let request = Request::get("/api/v0/sessions")
            .header(HOST, LOOPBACK)
            .header(COOKIE, format!("scry_4320={old}"));
        let response = answer(request).await;
        assert_eq!(response.status(), StatusCode::OK);
        let renewed = set_cookie(&response);
        assert!(
            renewed.starts_with("scry_4320=") && !renewed.contains(&old),
            "{renewed}"
        );
    }

    proptest! {
        #[test]
        fn a_made_up_code_never_signs_in(code in "\\PC{0,40}|[0-9]{1,12}\\.[0-9A-Za-z_-]{43}") {
            for purpose in [Purpose::Link, Purpose::Cookie] {
                prop_assert_eq!(key().expiry(purpose, &code, DateTime::UNIX_EPOCH), None);
            }
        }
    }
}
