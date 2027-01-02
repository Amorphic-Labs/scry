//! The service at an address, as a test stands in for it: it keeps each request and answers with
//! the status the test sets.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::IntoResponse;

/// A request as it arrived.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Received {
    pub(super) method: Method,
    pub(super) path: String,
    /// Its headers, but for the three any client sends: `host`, `accept` and `content-length`.
    pub(super) headers: BTreeMap<String, String>,
    pub(super) body: String,
}

#[derive(Default)]
struct Shared {
    status: Mutex<StatusCode>,
    received: Mutex<Vec<Received>>,
}

/// A running receiver; it answers 200 until [`Self::answer`] sets another status.
pub(super) struct Receiver {
    /// Where it listens, such as `http://127.0.0.1:4321`.
    pub(super) url: String,
    shared: Arc<Shared>,
}

impl Receiver {
    pub(super) async fn start() -> Self {
        let shared = Arc::<Shared>::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binds");
        let url = format!("http://{}", listener.local_addr().expect("an address"));
        let router = Router::new()
            .fallback(receive)
            .with_state(Arc::clone(&shared));
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { url, shared }
    }

    /// Answers every request from now on with `status`.
    pub(super) fn answer(&self, status: StatusCode) {
        *lock(&self.shared.status) = status;
    }

    /// The requests since the last call, oldest first.
    pub(super) fn drain(&self) -> Vec<Received> {
        std::mem::take(&mut lock(&self.shared.received))
    }
}

async fn receive(State(shared): State<Arc<Shared>>, request: Request) -> impl IntoResponse {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .expect("reads the body");
    let headers = parts
        .headers
        .iter()
        .filter(|(name, _)| ![header::HOST, header::ACCEPT, header::CONTENT_LENGTH].contains(name))
        .map(|(name, value)| {
            let value = String::from_utf8(value.as_bytes().to_owned()).expect("UTF-8");
            (name.to_string(), value)
        })
        .collect();
    lock(&shared.received).push(Received {
        method: parts.method,
        path: parts.uri.to_string(),
        headers,
        body: String::from_utf8(body.to_vec()).expect("UTF-8"),
    });
    // A redirect leads back here, so one that is followed shows as a second request.
    (
        *lock(&shared.status),
        [(header::LOCATION, "/elsewhere")],
        "an answer's body",
    )
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
