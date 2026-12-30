//! The web app: the SPA's build output, embedded, on every path outside the API.

use std::sync::LazyLock;

use axum::http::{HeaderValue, Uri, header};
use axum::response::{Html, IntoResponse, Response};
use base64::prelude::{BASE64_STANDARD, Engine as _};
use rust_embed::RustEmbed;
use sha2::{Digest as _, Sha256};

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

/// The content policy of the built-in shell.
static POLICY: LazyLock<HeaderValue> = LazyLock::new(|| {
    let shell = Assets::get(SHELL).map_or_default(|file| file.data);
    content_policy(&String::from_utf8_lossy(&shell))
        .parse()
        .expect("a policy is a valid header")
});

/// The content policy of `shell`, a second guard should a session's text ever reach the page as
/// markup: the page runs only this server's scripts and the shell's own inline ones, each by its
/// hash, and reads and sends nothing outside this server. Styles stay open, since the SQL editor
/// writes its own. No other site may show the app in a frame, where it could trick someone into
/// clicking the app's own buttons.
fn content_policy(shell: &str) -> String {
    let inline_scripts: String = shell
        .split("<script")
        .skip(1)
        .filter_map(|script| {
            let (attributes, rest) = script.split_once('>')?;
            let (code, _) = rest.split_once("</script>")?;
            (!attributes.contains(" src=")).then(|| {
                let digest = BASE64_STANDARD.encode(Sha256::digest(code));
                format!(" 'sha256-{digest}'")
            })
        })
        .collect();
    format!(
        "default-src 'none'; script-src 'self'{inline_scripts}; style-src 'self' 'unsafe-inline'; \
         img-src 'self' data:; font-src 'self'; connect-src 'self'; base-uri 'none'; \
         form-action 'self'; frame-ancestors 'none'"
    )
}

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
        (
            header::CACHE_CONTROL,
            HeaderValue::from_static(cache_control),
        ),
        (header::CONTENT_SECURITY_POLICY, POLICY.clone()),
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
            let policy = response.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .expect("a policy in ASCII");
            assert!(policy.starts_with("default-src 'none'; "), "{path}");
            assert!(policy.ends_with("; frame-ancestors 'none'"), "{path}");
        }
        let response = get_web("/api/v0/nothing").await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&"application/problem+json".parse().expect("a valid header"))
        );
    }

    #[test]
    fn the_policy_runs_the_shells_inline_scripts_alone_by_their_hashes() {
        let policy = content_policy(
            "<script type=\"module\" src=\"/assets/a.js\"></script><script>start()</script>",
        );
        let (_, scripts) = policy.split_once("script-src ").expect("a script policy");
        let (scripts, _) = scripts.split_once(';').expect("more directives");
        assert_eq!(
            scripts,
            "'self' 'sha256-DIm7WJS6ZKDYe5qFLPy+h4JFI9Bol5QmYC57mt3Fb00='"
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
