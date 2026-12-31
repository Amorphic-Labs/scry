//! `GET /api/v0/health`.

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use scry_pipeline::SessionExpiry;
use scry_pipeline::envelope::Build;
use serde::Serialize;
use tracing::debug;
use utoipa::ToSchema;

use crate::App;

/// Whether one part answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PartStatus {
    /// It answers.
    Up,
    /// It doesn't.
    Down,
}

/// The server's build, its view of the stores it needs, and when it deletes sessions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct Health {
    /// The commit the server was built from, with `-dirty` when tracked files differed from it;
    /// null for a build `just build-release` didn't make.
    #[schema(required = true)]
    pub(crate) build: Option<&'static str>,
    /// ClickHouse answers a query.
    pub(crate) clickhouse: PartStatus,
    /// Postgres answers a query.
    pub(crate) postgres: PartStatus,
    /// After how many days without activity the server deletes a session, as it started with; null
    /// while it keeps every session.
    #[schema(required = true)]
    pub(crate) delete_sessions_after_days: Option<u16>,
}

/// Reports the server's build, whether its stores answer and when it deletes sessions.
#[utoipa::path(
    get,
    path = "/api/v0/health",
    security(()),
    responses(
        (status = 200, description = "Both stores answer", body = Health),
        (status = 503, description = "A store doesn't answer; the body says which", body = Health),
    )
)]
pub(crate) async fn health(State(app): State<Arc<App>>) -> Health {
    let stores = &app.stores;
    let (clickhouse, postgres) = tokio::join!(
        probe("clickhouse", stores.clickhouse.ping()),
        probe("postgres", stores.postgres.ping())
    );
    Health {
        build: app.build.map(Build::as_str),
        clickhouse,
        postgres,
        delete_sessions_after_days: app.expiry.map(SessionExpiry::days),
    }
}

impl IntoResponse for Health {
    fn into_response(self) -> Response {
        // 503 while a store is down, not 200 with the stores only in the body, so a check that
        // reads only the status code sees the store that's down.
        let Self {
            build: _,
            clickhouse,
            postgres,
            delete_sessions_after_days: _,
        } = self;
        let status = match (clickhouse, postgres) {
            (PartStatus::Up, PartStatus::Up) => StatusCode::OK,
            (PartStatus::Down, _) | (_, PartStatus::Down) => StatusCode::SERVICE_UNAVAILABLE,
        };
        (status, axum::Json(self)).into_response()
    }
}

/// How long a store has to answer before it counts as down, and so about the longest the health
/// route takes to answer.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

/// Up when `request` succeeds within [`PROBE_TIMEOUT`]; logs why `store` is down otherwise.
async fn probe<T, E: Error + 'static>(
    store: &'static str,
    request: impl Future<Output = Result<T, E>>,
) -> PartStatus {
    match tokio::time::timeout(PROBE_TIMEOUT, request).await {
        Ok(Ok(_)) => PartStatus::Up,
        Ok(Err(err)) => {
            debug!(store, error = &err as &dyn Error, "health check failed");
            PartStatus::Down
        }
        Err(_) => {
            debug!(store, "health check timed out");
            PartStatus::Down
        }
    }
}

#[cfg(test)]
mod tests {
    use std::future;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_store_that_never_answers_is_down() {
        let stalled = future::pending::<Result<(), std::io::Error>>();
        let status = tokio::time::timeout(PROBE_TIMEOUT * 2, probe("clickhouse", stalled)).await;
        assert_eq!(status.ok(), Some(PartStatus::Down));
    }

    #[tokio::test(start_paused = true)]
    async fn a_store_answers_up_or_down() {
        assert_eq!(
            probe("clickhouse", async { Ok::<_, std::io::Error>(()) }).await,
            PartStatus::Up
        );
        let failed = async { Err::<(), _>(std::io::Error::other("refused")) };
        assert_eq!(probe("clickhouse", failed).await, PartStatus::Down);
    }

    #[tokio::test]
    async fn health_answers_ok_only_while_both_stores_are_up() {
        use PartStatus::{Down, Up};
        for (clickhouse, postgres, code) in [
            (Up, Up, StatusCode::OK),
            (Down, Up, StatusCode::SERVICE_UNAVAILABLE),
            (Up, Down, StatusCode::SERVICE_UNAVAILABLE),
            (Down, Down, StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let response = Health {
                build: None,
                clickhouse,
                postgres,
                delete_sessions_after_days: Some(90),
            }
            .into_response();
            assert_eq!(response.status(), code, "{clickhouse:?}, {postgres:?}");
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .expect("reads the body");
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).expect("a JSON body"),
                serde_json::json!({
                    "build": null,
                    "clickhouse": clickhouse,
                    "postgres": postgres,
                    "delete_sessions_after_days": 90,
                }),
            );
        }
    }
}
