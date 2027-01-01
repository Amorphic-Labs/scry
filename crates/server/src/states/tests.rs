use scry_schema::{HarnessKind, SessionId};
use scry_store::test_util::site_tenant;
use serde_json::json;

use super::*;
use crate::stored_tests::{app, send};

fn working() -> StateTable {
    let session = SessionId::from_bytes([1; 16]);
    StateTable {
        number: 5,
        sessions: BTreeMap::from([(
            session,
            scry_agent::LiveSession {
                wait_id: None,
                wait_detail: None,
                harness: HarnessKind::Codex,
                native_id: "one".parse().unwrap(),
                root: session,
                state: SessionState::Working {
                    since: chrono::DateTime::UNIX_EPOCH,
                    can_see_approvals: false,
                },
            },
        )]),
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_states_endpoint_returns_the_number_and_the_live_state_with_its_words() {
    let mut app = app(site_tenant()).await;
    Arc::get_mut(&mut app).unwrap().states.tables =
        watch::Sender::new(Arc::new(working())).subscribe();
    let (status, _, body) = send(&app, "GET", "/api/v0/sessions/states", None).await;
    assert_eq!(status, axum::http::StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "number": 5,
            "last_event_id": app.live.latest_id().to_string(),
            "sessions": {"01010101010101010101010101010101":{
                "harness":"codex", "native_id":"one", "root":"01010101010101010101010101010101",
                "state":{"kind":"working","since":"1970-01-01T00:00:00Z","can_see_approvals":false,
                    "label":"Working","short":"Working","icon":"live_dot","tone":"running","needs_person":false}
            }}
        })
    );
}

#[test]
fn withholding_content_hides_the_command_but_preserves_the_work_kind() {
    let mut display = DisplayState::from(&SessionState::OwnWork {
        since: chrono::DateTime::UNIX_EPOCH,
        work: scry_schema::OwnWork {
            kind: scry_schema::OwnWorkKind::Command,
            name: Some("print report".into()),
            since: chrono::DateTime::UNIX_EPOCH,
        },
        more: 0,
    });
    assert_eq!(json!(&display)["work"]["name"], "print report");
    display.hide_content();
    assert_eq!(json!(&display)["work"]["kind"], "command");
    assert!(json!(&display)["work"]["name"].is_null());
}

#[tokio::test]
async fn a_skipped_snapshot_cannot_leave_a_subscriber_on_the_intermediate_state() {
    let (tables, snapshots) = watch::channel(Arc::new(working()));
    let (events, mut received) = broadcast::channel(4);
    let mut next = working();
    next.number += 2;
    tables.send_replace(Arc::new(next));
    drop(tables);
    changes(
        site_tenant(),
        snapshots,
        Arc::new(working()),
        events,
        CancellationToken::new(),
    )
    .await;
    assert_eq!(received.try_recv().unwrap(), LiveEvent::Resync);
}

#[tokio::test]
async fn only_changed_sessions_enter_the_feed_and_expiry_requests_a_refresh() {
    let (tables, snapshots) = watch::channel(Arc::new(working()));
    let (events, mut received) = broadcast::channel(4);
    let task = tokio::spawn(changes(
        site_tenant(),
        snapshots,
        Arc::new(working()),
        events,
        CancellationToken::new(),
    ));
    let mut next = working();
    next.sessions.values_mut().next().unwrap().state = SessionState::Unknown;
    tables.send_replace(Arc::new(next));
    let event = tokio::time::timeout(std::time::Duration::from_secs(2), received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(event).unwrap()["state"]["kind"],
        "unknown"
    );
    tables.send_replace(Arc::default());
    drop(tables);
    task.await.unwrap();
    assert_eq!(received.try_recv().unwrap(), LiveEvent::Resync);
    assert!(received.try_recv().is_err());
}
