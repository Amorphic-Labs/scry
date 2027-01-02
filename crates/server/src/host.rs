//! The `Host` checks that keep a page which rebinds its own name to this machine's address from
//! reaching scry's listeners as same-origin.

use axum::extract::Request;
use axum::http::header;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::{Problem, ProblemKind};

/// The names a listener answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answered {
    /// A loopback name only, from a request that sends one: the admin listener's.
    Loopback,
    /// A loopback name, a local proxy's `*.localhost` name or a name on the tailnet, or no
    /// `Host` at all: the API's.
    Local,
}

/// Refuses a request whose `Host` names no loopback address.
pub(crate) async fn loopback_host(request: Request, next: Next) -> Response {
    guard(request, next, Answered::Loopback).await
}

/// Refuses a request whose `Host` names neither a loopback address, nor a `*.localhost` name a
/// local proxy such as Portless gives the server, nor a name on the tailnet that Tailscale Serve
/// gives it. A request with no `Host` passes: no browser sends one without it.
pub(crate) async fn local_host(request: Request, next: Next) -> Response {
    guard(request, next, Answered::Local).await
}

async fn guard(request: Request, next: Next, answered: Answered) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .map(|host| host.to_str());
    let is_answered = match (host, answered) {
        (None, Answered::Local) => true,
        (None, Answered::Loopback) | (Some(Err(_)), _) => false,
        (Some(Ok(host)), Answered::Loopback) => is_loopback(&name(host)),
        (Some(Ok(host)), Answered::Local) => is_answered_by_api(host),
    };
    if is_answered {
        return next.run(request).await;
    }
    let detail = match answered {
        Answered::Loopback => "the admin API answers only a loopback `Host`",
        Answered::Local => "the API answers only a `Host` of this machine or its tailnet",
    };
    Problem::detailed(ProblemKind::InvalidRequest, detail.to_owned()).into_response()
}

/// Whether the API answers a request whose `Host` is `host`.
pub(crate) fn is_answered_by_api(host: &str) -> bool {
    let name = name(host);
    is_loopback(&name) || is_local_proxy(&name) || is_on_tailnet(&name)
}

/// The name `host`, a `Host` header's value, gives, without its port, in lower case.
fn name(host: &str) -> String {
    let name = match host.strip_prefix('[') {
        // An IPv6 address keeps its brackets, so its colons aren't read as a port.
        Some(rest) => rest
            .split_once(']')
            .and_then(|(address, _)| host.get(..address.len() + 2))
            .unwrap_or(host),
        None => host.split_once(':').map_or(host, |(name, _port)| name),
    };
    name.to_ascii_lowercase()
}

fn is_loopback(name: &str) -> bool {
    matches!(name, "127.0.0.1" | "localhost" | "[::1]")
}

/// Whether `name` is a subdomain of `localhost`, which resolves to loopback.
fn is_local_proxy(name: &str) -> bool {
    name.strip_suffix(".localhost")
        .is_some_and(|subdomain| !subdomain.is_empty())
}

/// Whether `name` is a machine or service in a tailnet: a name under the domain Tailscale
/// gives every tailnet, whose last two labels are `ts` and `net`.
pub(crate) fn is_on_tailnet(name: &str) -> bool {
    let mut labels = name.rsplit('.');
    labels.next() == Some("net")
        && labels.next() == Some("ts")
        && labels.next().is_some_and(|tailnet| !tailnet.is_empty())
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::StatusCode;
    use axum::middleware;
    use axum::routing::get;
    use tower::ServiceExt as _;

    use super::*;

    /// The status `host`, or no `Host` when `None`, gets from a route behind the guard `answered` names.
    async fn status(answered: Answered, host: Option<&str>) -> StatusCode {
        let route = Router::new().route("/", get(|| async { StatusCode::OK }));
        let router = match answered {
            Answered::Loopback => route.layer(middleware::from_fn(loopback_host)),
            Answered::Local => route.layer(middleware::from_fn(local_host)),
        };
        let mut request = axum::http::Request::get("/");
        if let Some(host) = host {
            request = request.header(header::HOST, host);
        }
        router
            .oneshot(request.body(Body::empty()).expect("a valid request"))
            .await
            .expect("the router is infallible")
            .status()
    }

    /// A machine's name on a tailnet, built from its labels.
    fn tailnet(machine: &str) -> String {
        [machine, "example-tailnet", "ts", "net"].join(".")
    }

    #[tokio::test]
    async fn the_api_answers_this_machines_names_and_its_tailnets_and_refuses_others() {
        let answered = [
            "localhost",
            "localhost:8080",
            "127.0.0.1",
            "127.0.0.1:4321",
            "[::1]",
            "[::1]:4321",
            "LOCALHOST:8080",
            "scry.localhost",
            "feat-purge.scry.localhost:443",
            &tailnet("workstation"),
            &format!("{}:443", tailnet("scry")),
        ];
        for host in answered {
            assert_eq!(
                status(Answered::Local, Some(host)).await,
                StatusCode::OK,
                "{host}"
            );
        }
        assert_eq!(status(Answered::Local, None).await, StatusCode::OK);
        // A page that rebound its own name to this machine still sends that name.
        let net = ["ts", "net"].join(".");
        let refused = [
            "rebind.attacker.example:8080",
            "127.0.0.1.attacker.example",
            "localhost.attacker.example",
            ".localhost",
            &net,
            &format!("{net}.attacker.example"),
            "",
        ];
        for host in refused {
            assert_eq!(
                status(Answered::Local, Some(host)).await,
                StatusCode::BAD_REQUEST,
                "{host}"
            );
        }
    }

    #[tokio::test]
    async fn the_admin_listener_answers_only_a_loopback_host() {
        for host in ["127.0.0.1:4321", "localhost", "[::1]", "[::1]:4321"] {
            assert_eq!(
                status(Answered::Loopback, Some(host)).await,
                StatusCode::OK,
                "{host}"
            );
        }
        for host in [
            Some("scry.localhost"),
            Some(tailnet("workstation").as_str()),
            None,
        ] {
            assert_eq!(
                status(Answered::Loopback, host).await,
                StatusCode::BAD_REQUEST,
                "{host:?}"
            );
        }
    }
}
