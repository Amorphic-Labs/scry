//! The web app: the SPA's build output, embedded, on every path outside the API.

use axum::http::{Uri, header};
use axum::response::{Html, IntoResponse, Response};
use rust_embed::RustEmbed;

use crate::{Problem, ProblemKind};

/// `vp build`'s client output. Missing on a fresh clone, so `just check` builds the Rust side
/// before the web build exists; then every page is [`PLACEHOLDER`]. The unit tests read a small
/// synthetic build instead, so they see the same files with or without a web build.
#[derive(RustEmbed)]
#[cfg_attr(not(test), folder = "../../web/apps/app/dist/client")]
#[cfg_attr(test, folder = "tests/fixtures/web")]
#[allow_missing = true]
struct Assets;

/// The SPA shell the build prerenders; every path that isn't a file gets it.
const SHELL: &str = "_shell.html";

/// The folder of the build's files whose names carry a hash of their content.
const HASHED_FOLDER: &str = "assets/";

/// How long a browser keeps a file from [`HASHED_FOLDER`]: a year, the customary longest
/// `max-age`, since the file's content never changes under its name.
const IMMUTABLE: &str = "public, max-age=31536000, immutable";

/// How a browser keeps every other file: it asks again on each load, so a new build shows at once.
const REVALIDATE: &str = "no-cache";

/// The page served when the web app wasn't built into this binary.
const PLACEHOLDER: &str = "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
    <title>scry</title></head><body><p>The scry web app isn't built into this binary. The API \
    answers under <code>/api/v0</code>.</p></body></html>";

/// A file of the app, the shell for any other path, or a problem for an unknown API path.
pub(crate) async fn web(uri: Uri) -> Response {
    let path = uri.path();
    if path == "/api" || path.starts_with("/api/") {
        return Problem::new(ProblemKind::NotFound).into_response();
    }
    let path = path.trim_start_matches('/');
    // A missing hashed file gets the shell, which must revalidate like any other shell.
    let (file, cache_control) = match Assets::get(path) {
        Some(file) if path.starts_with(HASHED_FOLDER) => (Some(file), IMMUTABLE),
        file => (file.or_else(|| Assets::get(SHELL)), REVALIDATE),
    };
    let page = match file {
        Some(file) => (
            [(header::CONTENT_TYPE, file.metadata.mimetype())],
            file.data,
        )
            .into_response(),
        None => Html(PLACEHOLDER).into_response(),
    };
    let headers = [
        (header::CACHE_CONTROL, cache_control),
        // No other site may show the app in a frame, where it could trick someone into clicking
        // the app's own buttons.
        (header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'"),
    ];
    (headers, page).into_response()
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use tower::ServiceExt as _;

    use super::*;

    async fn get_web(uri: &str) -> Response {
        axum::Router::new()
            .route("/api/v0/health", get(|| async { "ok" }))
            .fallback(web)
            .oneshot(
                Request::get(uri)
                    .body(Body::empty())
                    .expect("a valid request"),
            )
            .await
            .expect("the router is infallible")
    }

    #[tokio::test]
    async fn app_paths_answer_html_and_unknown_api_paths_a_problem() {
        for path in ["/", "/sessions/abc"] {
            let response = get_web(path).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "text/html",
                "{path}"
            );
            assert_eq!(
                response.headers()[header::CONTENT_SECURITY_POLICY],
                "frame-ancestors 'none'",
                "{path}"
            );
        }
        let response = get_web("/api/v0/nothing").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&"application/problem+json".parse().expect("a valid header"))
        );
    }

    #[tokio::test]
    async fn hashed_files_are_cached_for_a_year_and_the_apps_other_files_revalidate() {
        let immutable = "public, max-age=31536000, immutable";
        for (path, cache_control) in [
            ("/assets/app-Bx12Cd34.js", immutable),
            ("/", "no-cache"),
            ("/sessions/abc", "no-cache"),
            ("/favicon.svg", "no-cache"),
            // A hashed file an older build named gets the shell, which must not stick.
            ("/assets/app-Old12345.js", "no-cache"),
        ] {
            let response = get_web(path).await;
            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(
                response.headers()[header::CACHE_CONTROL],
                cache_control,
                "{path}"
            );
        }
    }
}
