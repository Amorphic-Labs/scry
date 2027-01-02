//! The inbox's tests against the dev stores, run with `just test-int scry-server`. The inbox
//! reads as the site's readers do, so each test reads as the site's tenant in a database of its
//! own.

#[tokio::test]
#[ignore = "needs the services"]
async fn the_inbox_lists_a_limit_that_needs_a_person_and_a_child_wait_only_once() {
    let (_database, mut app) = installed_app("attention-child").await;
    let since = super::clock();
    let child = "000000000000000000000000000000a3";
    crate::stored_tests::set_states(
        &mut app,
        &[
            (
                SESSION,
                SessionState::HitLimit {
                    since,
                    resets_at: None,
                    continues_at: None,
                },
            ),
            (
                OTHER_SESSION,
                SessionState::NeedsApproval {
                    since,
                    in_subagent: Some(child.parse().unwrap()),
                },
            ),
            (
                child,
                SessionState::NeedsApproval {
                    since,
                    in_subagent: None,
                },
            ),
        ],
    );
    let (_, _, body) = send(&app, "GET", "/api/v0/alerts", None).await;
    let waits = body["waits"].as_array().unwrap();
    assert_eq!(waits.len(), 2);
    assert_eq!(waits[0]["wait_kind"], "hit_limit");
    assert_eq!(waits[1]["session_id"], child);
}

use std::sync::Arc;

use axum::http::StatusCode;
use chrono::{DateTime, TimeDelta, Utc};
use scry_schema::{SessionState, TenantId};
use scry_store::test_util::{
    DedicatedDatabase, TestStores, add_tenant, execute_as_owner, site_tenant,
};
use serde_json::{Value, json};

use crate::features::migration_sets;
use crate::stored_tests::{app_with, client_on, rfc3339, send};
use crate::{App, Stores};

#[tokio::test]
#[ignore = "needs the services"]
async fn a_deleted_sessions_wait_leaves_the_inbox_and_the_alerts_at_once() {
    let (_database, mut app) = installed_app("attention-deleted").await;
    let since = super::clock();
    let asked = || SessionState::AskedQuestion {
        since,
        in_subagent: None,
    };
    crate::stored_tests::set_states(&mut app, &[(SESSION, asked()), (OTHER_SESSION, asked())]);
    app.deletions
        .add(
            SESSION.parse().unwrap(),
            scry_schema::HarnessKind::Codex,
            scry_pipeline::DeletionCause::Asked,
            scry_store::server::purge::StoredUsage::Kept,
        )
        .await
        .unwrap();
    let (_, _, alerts) = send(&app, "GET", "/api/v0/alerts", None).await;
    let (_, _, inbox) = send(&app, "GET", &inbox_uri(since), None).await;
    for (list, session) in [
        (&alerts["waits"], &alerts["waits"][0]["session_id"]),
        (&inbox["items"], &inbox["items"][0]["session"]["id"]),
    ] {
        assert_eq!(list.as_array().unwrap().len(), 1, "{list}");
        assert_eq!(session, OTHER_SESSION, "{list}");
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_tool_mute_cannot_republish_a_withheld_permission_prompt() {
    let (_database, app) = installed_app("attention-tool").await;
    for subject in [
        json!({"kind":"tool", "id":"claude-code/private-tool"}),
        json!({"kind":"session","id":SESSION}),
    ] {
        let body = json!({"subject":subject, "muted_until":null});
        assert_eq!(
            send(&app, "POST", MUTES, Some(&body.to_string())).await.0,
            StatusCode::NO_CONTENT
        );
    }
    let denied = Err(crate::Problem::new(crate::ProblemKind::SignedOut));
    let visible = super::fetch_mutes(&app, site_tenant(), super::clock(), denied)
        .await
        .unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible.values().next().unwrap().subject.id, SESSION);
    assert_eq!(
        send(&app, "GET", MUTES, None).await.2["mutes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_click_covers_only_the_question_opened_even_when_clocks_disagree() {
    let (_database, mut app) = installed_app("attention-clocks").await;
    let now = super::clock();
    let uri = inbox_uri(now);
    let list = |since| SessionState::AskedQuestion {
        since,
        in_subagent: None,
    };
    let first = now - TimeDelta::minutes(5);
    for since in [
        first,
        first + TimeDelta::nanoseconds(1),
        now + TimeDelta::minutes(5),
    ] {
        crate::stored_tests::set_states(&mut app, &[(SESSION, list(since))]);
        let (_, _, inbox) = send(&app, "GET", &uri, None).await;
        assert_eq!(inbox["items"].as_array().unwrap().len(), 1, "{since}");
        let looked = format!(
            "/api/v0/sessions/{SESSION}/looked?since={}",
            inbox["items"][0]["opened_at"].as_str().unwrap()
        );
        assert_eq!(
            send(&app, "POST", &looked, None).await.0,
            StatusCode::NO_CONTENT
        );
        // A fresh server sees the same wait in its first snapshot.
        app = app_with(
            Arc::clone(&app.stores),
            site_tenant(),
            crate::features::registry().unwrap(),
        );
        crate::stored_tests::set_states(&mut app, &[(SESSION, list(since))]);
        assert_eq!(
            send(&app, "GET", "/api/v0/alerts", None).await.2["waits"],
            json!([])
        );
        assert_eq!(send(&app, "GET", &uri, None).await.2["items"], json!([]));
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_click_during_restart_cannot_hide_a_second_call_at_the_same_time() {
    let (_database, mut app) = installed_app("attention-restart").await;
    let now = super::clock();
    let uri = inbox_uri(now);
    let ask = |app: &mut Arc<App>, byte| {
        let state = SessionState::AskedQuestion {
            since: now,
            in_subagent: None,
        };
        crate::stored_tests::set_states(app, &[(SESSION, state)]);
        let mut sessions = app.state_table(site_tenant()).sessions.clone();
        let session = sessions.values_mut().next().unwrap();
        session.wait_id = Some(scry_schema::EventId::from_bytes([byte; 16]));
        session.wait_detail = Some("Which file?".into());
        let table = scry_agent::StateTable {
            number: 1,
            sessions,
        };
        Arc::get_mut(app).unwrap().states.tables =
            tokio::sync::watch::Sender::new(Arc::new(table)).subscribe();
    };
    ask(&mut app, 1);
    let (_, _, inbox) = send(&app, "GET", &uri, None).await;
    let item = &inbox["items"][0];
    let looked = format!(
        "/api/v0/sessions/{SESSION}/looked?episode={}&since={}",
        item["id"].as_str().unwrap(),
        item["opened_at"].as_str().unwrap()
    );
    app = app_with(
        Arc::clone(&app.stores),
        site_tenant(),
        crate::features::registry().unwrap(),
    );
    assert_eq!(
        send(&app, "POST", &looked, None).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    ask(&mut app, 1);
    assert_eq!(
        send(&app, "POST", &looked, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(send(&app, "GET", &uri, None).await.2["items"], json!([]));
    crate::stored_tests::set_states(&mut app, &[]);
    assert_eq!(
        send(&app, "POST", &looked, None).await.0,
        StatusCode::NO_CONTENT
    );
    ask(&mut app, 2);
    assert_eq!(
        send(&app, "POST", &looked, None).await.0,
        StatusCode::NO_CONTENT
    );
    let (_, _, next) = send(&app, "GET", &uri, None).await;
    assert_eq!(next["items"][0]["detail"]["question"], "Which file?");
    assert_ne!(next["items"][0]["id"], item["id"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn acknowledging_a_wait_by_fingerprint_can_be_undone() {
    let (_database, mut app) = installed_app("attention-undo").await;
    let now = super::clock();
    let state = SessionState::AskedQuestion {
        since: now - TimeDelta::minutes(1),
        in_subagent: None,
    };
    crate::stored_tests::set_states(&mut app, &[(SESSION, state)]);
    let fingerprint = format!("attention.wait:{SESSION}");
    let body = json!({"fingerprint": fingerprint}).to_string();
    assert_eq!(
        send(&app, "POST", ACKNOWLEDGEMENTS, Some(&body)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&app, "GET", "/api/v0/alerts", None).await.2["waits"],
        json!([])
    );
    let undo = format!("{ACKNOWLEDGEMENTS}?fingerprint={fingerprint}");
    assert_eq!(
        send(&app, "DELETE", &undo, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        send(&app, "GET", "/api/v0/alerts", None).await.2["waits"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn polling_live_waits_reads_no_session_history() {
    use scry_store::test_util::{OwnQueries, query_log};
    let (database, mut app) = installed_app("attention-poll").await;
    let tenant = site_tenant();
    let now = super::clock();
    let client = client_on(&database);
    client.query("INSERT INTO core_session (tenant_id, event_id, ts, stream, native_id, harness) \
        SELECT toUUID(?), unhex(leftPad(hex(number + 1), 32, '0')), now(), 'codex.rollout', toString(number), 'codex' FROM numbers(28000)")
        .bind(tenant.to_string())
        .execute().await.unwrap();
    let ids: Vec<_> = (1..=50).map(|n| format!("{n:032x}")).collect();
    let sessions: Vec<_> = ids
        .iter()
        .map(|id| {
            (
                id.as_str(),
                SessionState::AskedQuestion {
                    since: now,
                    in_subagent: None,
                },
            )
        })
        .collect();
    crate::stored_tests::set_states(&mut app, &sessions);
    let uri = inbox_uri(now);
    let (_, _, inbox) = send(&app, "GET", &uri, None).await;
    assert_eq!(inbox["items"].as_array().unwrap().len(), 50);
    let (_, _, alerts) = send(&app, "GET", "/api/v0/alerts", None).await;
    assert_eq!(alerts["waits"].as_array().unwrap().len(), 50);
    let reads = query_log(&client, OwnQueries::InDatabase(&database), "count()",
        "type = 'QueryFinish' AND query_kind = 'Select' AND (query LIKE '%core_session%' OR query LIKE '%core_wait%' OR query LIKE '%core_message%')")
        .await.fetch_one::<u64>().await.unwrap();
    assert_eq!(reads, 0);
}

/// The built-in "Agent stuck" match monitor, which every tenant is seeded with.
const STUCK: &str = "00000000-0000-4000-8000-00000000001a";

/// The built-in "ClickHouse memory near its cap" `resource` monitor, which the install's first
/// tenant is seeded with.
const CLICKHOUSE_MEMORY: &str = "00000000-0000-4000-8000-00000000000f";

/// Two sessions, as the API spells their ids.
pub(crate) const SESSION: &str = "000000000000000000000000000000a1";
const OTHER_SESSION: &str = "000000000000000000000000000000a2";

/// An alert `insert_alert` writes.
struct AlertRow {
    monitor: &'static str,
    alert_id: u128,
    group: Value,
    severity: &'static str,
    fired_at: Option<DateTime<Utc>>,
    resolved_at: Option<DateTime<Utc>>,
}

impl AlertRow {
    /// The stuck monitor's critical alert `alert_id`, about the call `alert_id` in `session`.
    fn stuck(
        alert_id: u128,
        session: &str,
        fired_at: Option<DateTime<Utc>>,
        resolved_at: Option<DateTime<Utc>>,
    ) -> Self {
        Self {
            monitor: STUCK,
            alert_id,
            group: stuck_group(alert_id, session),
            severity: "critical",
            fired_at,
            resolved_at,
        }
    }
}

/// The stuck monitor's group of the call `call` in `session`.
fn stuck_group(call: u128, session: &str) -> Value {
    json!([
        { "dimension": "session_id", "value": session },
        { "dimension": "tool_call_id", "value": format!("{call:032x}") },
    ])
}

/// Inserts `alert` of the site's tenant as the owner, past row-level security.
async fn insert_alert(app: &App, alert: AlertRow) {
    let AlertRow {
        monitor,
        alert_id,
        group,
        severity,
        fired_at,
        resolved_at,
    } = alert;
    let tenant = site_tenant();
    let at = |instant: Option<DateTime<Utc>>| {
        instant.map_or_else(|| "NULL".to_owned(), |at| format!("'{}'", rfc3339(at)))
    };
    let pending_since = fired_at.unwrap_or_else(super::clock) - TimeDelta::minutes(1);
    execute_as_owner(
        &app.stores.postgres,
        &format!(
            "INSERT INTO alerts (tenant_id, alert_id, monitor_id, group_values, severity, \
             pending_since, fired_at, resolved_at) VALUES ('{tenant}', '{}', '{monitor}', \
             '{group}', '{severity}', '{}', {}, {})",
            uuid::Uuid::from_u128(alert_id),
            rfc3339(pending_since),
            at(fired_at),
            at(resolved_at),
        ),
    )
    .await;
}

/// The fingerprint of the stuck monitor's alerts about the call `call` in `session`, as `Alert`
/// builds it.
fn fingerprint(call: u128, session: &str) -> String {
    format!("monitors:{STUCK}:{}", stuck_group(call, session))
}

/// A subject the API sends, as `kind:id`; `none` for null.
fn subject_text(subject: &Value) -> String {
    if subject.is_null() {
        return "none".to_owned();
    }
    format!(
        "{}:{}",
        subject["kind"].as_str().expect("a kind"),
        subject["id"].as_str().expect("an id")
    )
}

/// Where a person acknowledges an item.
const ACKNOWLEDGEMENTS: &str = "/api/v0/attention/acknowledgements";

/// Where a person mutes a subject.
const MUTES: &str = "/api/v0/attention/mutes";

/// The URI that withdraws the acknowledgement of the item fingerprinted `fingerprint`.
fn withdrawal_uri(fingerprint: &str) -> String {
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("fingerprint", fingerprint)
        .finish();
    format!("{ACKNOWLEDGEMENTS}?{query}")
}

/// The inbox's URI over the day before `now`.
fn inbox_uri(now: DateTime<Utc>) -> String {
    format!(
        "/api/v0/attention/inbox?from={}&to={}",
        rfc3339(now - TimeDelta::days(1)),
        rfc3339(now + TimeDelta::minutes(1)),
    )
}

/// The API's state on a database of its own, labelled `label`, as the site's tenant, installed
/// so it holds its built-in monitors; the database lives as long as the guard returned with it.
pub(crate) async fn installed_app(label: &str) -> (DedicatedDatabase, Arc<App>) {
    let database = DedicatedDatabase::new(label);
    let TestStores {
        clickhouse,
        postgres,
    } = TestStores::migrated((*database).clone(), &migration_sets()).await;
    let registry = crate::features::registry().expect("unique ids");
    let app = app_with(
        Arc::new(Stores {
            clickhouse,
            postgres,
        }),
        site_tenant(),
        registry,
    );
    // Installing the tenant seeds its built-in monitors, which its alerts belong to.
    app.stores
        .postgres
        .install_tenant(site_tenant())
        .await
        .expect("installs the tenant");
    (database, app)
}

/// Writes the inbox's fixture, at `now`: an open wait in `SESSION`, a labelled session, the
/// stuck monitor's alerts 1 to 6, the second acknowledged before it fired, and an open alert of a
/// `resource` monitor.
pub(crate) async fn write_inbox(app: &mut Arc<App>, now: DateTime<Utc>) {
    let tenant = site_tenant();
    let minutes_ago = |minutes: i64| now - TimeDelta::minutes(minutes);
    crate::stored_tests::set_states(
        app,
        &[(
            SESSION,
            SessionState::NeedsApproval {
                since: minutes_ago(5),
                in_subagent: None,
            },
        )],
    );
    // A stale stored wait in a different session must never create an inbox item.
    let client = client_on(app.stores.clickhouse.database());
    let ts = minutes_ago(5).format("%Y-%m-%d %H:%M:%S%.9f");
    for statement in [
        format!(
            "INSERT INTO core_wait (tenant_id, event_id, ts, start_time, stream, session_id, \
             turn_id, kind) VALUES ('{tenant}', unhex('{:032x}'), '{ts}', '{ts}', \
             'claude-code.hook', unhex('{OTHER_SESSION}'), unhex('{:032x}'), 'permission')",
            0xb1, 0xc1,
        ),
        format!(
            "INSERT INTO core_session (tenant_id, event_id, ts, stream, native_id, harness, cwd) \
             VALUES ('{tenant}', unhex('{SESSION}'), '{ts}', 'claude-code.transcript', 'n', \
             'claude-code', '/work/repo')"
        ),
    ] {
        client.query(&statement).execute().await.expect("inserts");
    }

    // Alerts: 1 open since an hour, acknowledged after it fired; 2 open since 10 minutes,
    // acknowledged before it fired, so it shows again; 3 pending, never fired; 4 resolved in the
    // range; 5 resolved before it; 6 a warning, open since 40 minutes. A `resource` monitor's
    // alert badges pipeline health, so it is no item.
    for alert in [
        AlertRow::stuck(1, SESSION, Some(minutes_ago(60)), None),
        AlertRow::stuck(2, OTHER_SESSION, Some(minutes_ago(10)), None),
        AlertRow::stuck(3, OTHER_SESSION, None, None),
        AlertRow::stuck(
            4,
            OTHER_SESSION,
            Some(minutes_ago(50)),
            Some(minutes_ago(20)),
        ),
        AlertRow::stuck(
            5,
            OTHER_SESSION,
            Some(minutes_ago(3000)),
            Some(minutes_ago(2900)),
        ),
        AlertRow {
            severity: "warning",
            ..AlertRow::stuck(6, OTHER_SESSION, Some(minutes_ago(40)), None)
        },
        AlertRow {
            monitor: CLICKHOUSE_MEMORY,
            group: json!([]),
            ..AlertRow::stuck(7, OTHER_SESSION, Some(minutes_ago(15)), None)
        },
    ] {
        insert_alert(app, alert).await;
    }
    execute_as_owner(
        &app.stores.postgres,
        &format!(
            "INSERT INTO inbox_acknowledgements (tenant_id, fingerprint, acknowledged_at, actor) \
             VALUES ('{tenant}', '{}', '{}', 'local')",
            fingerprint(2, OTHER_SESSION),
            rfc3339(minutes_ago(30)),
        ),
    )
    .await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_inbox_lists_open_waits_and_fired_alerts_with_their_acknowledgements_and_mutes() {
    let (_database, mut app) = installed_app("attention-inbox").await;
    let now = super::clock();
    write_inbox(&mut app, now).await;
    // Alert 1 is acknowledged twice, which only moves its time; `SESSION` is muted for good, and
    // the stuck monitor for an hour.
    let session_subject = json!({ "kind": "session", "id": SESSION });
    let monitor_subject = json!({ "kind": "monitor", "id": STUCK });
    let in_an_hour = rfc3339(now + TimeDelta::hours(1));
    for (uri, body) in [
        (
            ACKNOWLEDGEMENTS,
            json!({ "fingerprint": fingerprint(1, SESSION) }),
        ),
        (
            ACKNOWLEDGEMENTS,
            json!({ "fingerprint": fingerprint(1, SESSION) }),
        ),
        (
            MUTES,
            json!({ "subject": session_subject, "muted_until": null }),
        ),
        (
            MUTES,
            json!({ "subject": monitor_subject, "muted_until": in_an_hour }),
        ),
    ] {
        let (status, _, problem) = send(&app, "POST", uri, Some(&body.to_string())).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{problem}");
    }

    let inbox_uri = inbox_uri(now);
    let (status, _, inbox) = send(&app, "GET", &inbox_uri, None).await;
    assert_eq!(status, StatusCode::OK, "{inbox}");
    let items = inbox["items"].as_array().expect("items");
    // Each item on one line: its fingerprint and producer, whether it is urgent, acknowledged and
    // resolved, and the subject of the mute in force over it.
    let summary: Vec<String> = items
        .iter()
        .map(|item| {
            format!(
                "{} {} urgent={} acknowledged={} resolved={} mute={}",
                item["fingerprint"].as_str().expect("a fingerprint"),
                item["detail"]["kind"],
                item["is_urgent"],
                item["acknowledged_at"].is_string(),
                item["resolved_at"].is_string(),
                subject_text(&item["mute"]["subject"]),
            )
        })
        .collect();
    // Open items first, newest first; a session muted for good outlasts the monitor's hour. The
    // wait and the critical alerts are urgent, the warning isn't.
    assert_eq!(
        summary,
        [
            format!(
                r#"attention.wait:{SESSION} "wait" urgent=true acknowledged=false resolved=false mute=session:{SESSION}"#
            ),
            format!(
                r#"{} "alert" urgent=true acknowledged=false resolved=false mute=monitor:{STUCK}"#,
                fingerprint(2, OTHER_SESSION)
            ),
            format!(
                r#"{} "alert" urgent=false acknowledged=false resolved=false mute=monitor:{STUCK}"#,
                fingerprint(6, OTHER_SESSION)
            ),
            format!(
                r#"{} "alert" urgent=true acknowledged=true resolved=false mute=session:{SESSION}"#,
                fingerprint(1, SESSION)
            ),
            format!(
                r#"{} "alert" urgent=true acknowledged=false resolved=true mute=monitor:{STUCK}"#,
                fingerprint(4, OTHER_SESSION)
            ),
        ]
    );
    assert!(
        items
            .iter()
            .all(|item| item["detail"]["alert"]["monitor_id"] != json!(CLICKHOUSE_MEMORY))
    );
    let wait = &items[0];
    assert_eq!(wait["session"]["cwd"], json!("/work/repo"));
    assert_eq!(wait["detail"]["wait_kind"], json!("permission"));
    assert_eq!(items[1]["session"]["id"], json!(OTHER_SESSION));

    // Withdrawing and unmuting leave the item as it was.
    for uri in [
        withdrawal_uri(&fingerprint(1, SESSION)),
        format!("{MUTES}?kind=session&id={SESSION}"),
    ] {
        let (status, _, body) = send(&app, "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    }
    let (_, _, inbox) = send(&app, "GET", &inbox_uri, None).await;
    let first_alert = inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["fingerprint"] == json!(fingerprint(1, SESSION)))
        .expect("alert 1");
    assert_eq!(first_alert["acknowledged_at"], Value::Null);
    assert_eq!(first_alert["mute"]["subject"], monitor_subject);
    assert_eq!(inbox["items"][0]["mute"], Value::Null);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_mute_or_acknowledgement_that_names_no_item_or_ends_in_the_past_is_refused() {
    let (_database, app) = installed_app("attention-refusals").await;

    let past = rfc3339(super::clock() - TimeDelta::minutes(1));
    let (status, _, problem) = send(
        &app,
        "POST",
        MUTES,
        Some(
            &json!({ "subject": { "kind": "session", "id": SESSION }, "muted_until": past })
                .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(problem["errors"][0]["field"], json!("/muted_until"));

    // A subject's id must take its kind's form, in a body and in a query.
    let (status, _, _) = send(
        &app,
        "POST",
        MUTES,
        Some(
            &json!({ "subject": { "kind": "session", "id": "a1" }, "muted_until": null })
                .to_string(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = send(&app, "DELETE", &format!("{MUTES}?kind=tool&id=Bash"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, _) = send(
        &app,
        "POST",
        ACKNOWLEDGEMENTS,
        Some(&json!({ "fingerprint": "alerts:1" }).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn each_episode_of_a_group_is_an_item_of_its_own_id() {
    let (_database, app) = installed_app("attention-episodes").await;
    let now = super::clock();
    let minutes_ago = |minutes: i64| now - TimeDelta::minutes(minutes);
    // Alert 7 fired and resolved; alert 8, about the same call, fired again and is open.
    let resolved = AlertRow::stuck(7, SESSION, Some(minutes_ago(50)), Some(minutes_ago(40)));
    let open = AlertRow {
        group: stuck_group(7, SESSION),
        ..AlertRow::stuck(8, SESSION, Some(minutes_ago(30)), None)
    };
    for alert in [resolved, open] {
        insert_alert(&app, alert).await;
    }
    // Acknowledging the group covers the episode open now, not the one that resolved before.
    let (status, _, problem) = send(
        &app,
        "POST",
        ACKNOWLEDGEMENTS,
        Some(&json!({ "fingerprint": fingerprint(7, SESSION) }).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{problem}");

    let (status, _, inbox) = send(&app, "GET", &inbox_uri(now), None).await;
    assert_eq!(status, StatusCode::OK, "{inbox}");
    let items: Vec<_> = inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            (
                item["id"].clone(),
                item["fingerprint"].clone(),
                item["resolved_at"].is_string(),
                item["acknowledged_at"].is_string(),
            )
        })
        .collect();
    let episode = |alert_id: u128| json!(uuid::Uuid::from_u128(alert_id).to_string());
    assert_eq!(
        items,
        [
            (episode(8), json!(fingerprint(7, SESSION)), false, true),
            (episode(7), json!(fingerprint(7, SESSION)), true, false),
        ]
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_inbox_lists_every_open_alert_and_the_most_recently_resolved_up_to_its_cap() {
    let (_database, app) = installed_app("attention-resolved-cap").await;
    let now = super::clock();
    let tenant = site_tenant();
    let resolved_count = crate::monitors::INBOX_RESOLVED_ALERTS_MAX + 1;
    // Alerts 1 to 201 resolved in the range, alert n at second n past two hours ago.
    execute_as_owner(
        &app.stores.postgres,
        &format!(
            "INSERT INTO alerts (tenant_id, alert_id, monitor_id, group_values, severity, \
             pending_since, fired_at, resolved_at) \
             SELECT '{tenant}', ('00000000-0000-0000-0000-' || lpad(to_hex(n), 12, '0'))::uuid, \
             '{STUCK}', jsonb_build_array(jsonb_build_object('dimension', 'tool_call_id', \
             'value', lpad(to_hex(n), 32, '0'))), 'critical', '{fired}', '{fired}', \
             '{resolved}'::timestamptz + n * interval '1 second' \
             FROM generate_series(1, {resolved_count}) AS n",
            fired = rfc3339(now - TimeDelta::hours(3)),
            resolved = rfc3339(now - TimeDelta::hours(2)),
        ),
    )
    .await;
    // Two open alerts beside them, and a `resource` monitor's alert resolved after them all,
    // which is no item and takes no place under the cap.
    for alert in [
        AlertRow::stuck(0x500, SESSION, Some(now - TimeDelta::hours(4)), None),
        AlertRow::stuck(0x501, OTHER_SESSION, Some(now - TimeDelta::hours(5)), None),
        AlertRow {
            monitor: CLICKHOUSE_MEMORY,
            group: json!([]),
            ..AlertRow::stuck(
                0x502,
                OTHER_SESSION,
                Some(now - TimeDelta::hours(2)),
                Some(now - TimeDelta::hours(1)),
            )
        },
    ] {
        insert_alert(&app, alert).await;
    }

    let (status, _, inbox) = send(&app, "GET", &inbox_uri(now), None).await;
    assert_eq!(status, StatusCode::OK, "{inbox}");
    let ids: Vec<String> = inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| item["id"].as_str().expect("an id").to_owned())
        .collect();
    let id = |alert_id: u128| uuid::Uuid::from_u128(alert_id).to_string();
    // Both open alerts, and resolved alerts 201 down to 2: alert 1 resolved first, past the cap.
    assert_eq!(ids.len(), 202);
    assert_eq!(ids[..2], [id(0x500), id(0x501)]);
    for listed in [201, 2] {
        assert!(ids.contains(&id(listed)), "{ids:?}");
    }
    assert!(!ids.contains(&id(1)), "{ids:?}");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn looked_clears_the_same_live_wait_in_the_inbox_and_alerts_until_it_reopens() {
    let (_database, mut app) = installed_app("attention-looked").await;
    let now = super::clock();
    let uri = inbox_uri(now);
    let looked = format!("/api/v0/sessions/{SESSION}/looked");
    let (_, _, starting) = send(&app, "GET", &uri, None).await;
    assert!(
        starting["wait_coverage"]
            .as_str()
            .unwrap()
            .contains("starting")
    );
    let since = now - TimeDelta::minutes(1);
    crate::stored_tests::set_states(
        &mut app,
        &[
            (SESSION, SessionState::WentOn { since }),
            (
                OTHER_SESSION,
                SessionState::HitLimit {
                    since,
                    resets_at: None,
                    continues_at: Some(now),
                },
            ),
        ],
    );
    let (_, _, first) = send(&app, "GET", &uri, None).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["items"][0]["detail"]["wait_kind"], "went_on");
    let (_, _, alerts) = send(&app, "GET", "/api/v0/alerts", None).await;
    assert_eq!(alerts["waits"][0]["since"], first["items"][0]["opened_at"]);
    assert_eq!(alerts["waits"][0]["session_id"], SESSION);
    assert_eq!(
        send(&app, "POST", &looked, None).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(send(&app, "GET", &uri, None).await.2["items"], json!([]));
    assert_eq!(
        send(&app, "GET", "/api/v0/alerts", None).await.2["waits"],
        json!([])
    );
    crate::stored_tests::set_states(
        &mut app,
        &[(
            SESSION,
            SessionState::AskedQuestion {
                since: super::clock() + TimeDelta::seconds(1),
                in_subagent: None,
            },
        )],
    );
    let stale = format!("{looked}?since={}", rfc3339(since));
    assert_eq!(
        send(&app, "POST", &stale, None).await.0,
        StatusCode::NO_CONTENT
    );
    let (_, _, reopened) = send(&app, "GET", &uri, None).await;
    assert_eq!(reopened["items"][0]["detail"]["wait_kind"], "user_input");
    assert_ne!(reopened["items"][0]["id"], first["items"][0]["id"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_mute_that_ended_mutes_nothing() {
    let (_database, mut app) = installed_app("attention-ended-mute").await;
    let now = super::clock();
    write_inbox(&mut app, now).await;
    execute_as_owner(
        &app.stores.postgres,
        &format!(
            "INSERT INTO inbox_mutes (tenant_id, subject, muted_at, muted_until, actor) \
             VALUES ('{}', 'session:{SESSION}', '{}', '{}', 'local')",
            site_tenant(),
            rfc3339(now - TimeDelta::hours(2)),
            rfc3339(now - TimeDelta::hours(1)),
        ),
    )
    .await;

    let (status, _, inbox) = send(&app, "GET", &inbox_uri(now), None).await;
    assert_eq!(status, StatusCode::OK, "{inbox}");
    let wait = &inbox["items"][0];
    assert_eq!(wait["detail"]["kind"], json!("wait"));
    assert_eq!(wait["mute"], Value::Null);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_mutes_list_holds_each_mute_in_force_until_it_ends_or_is_lifted() {
    let (_database, app) = installed_app("attention-mutes-list").await;
    let now = super::clock();
    // One mute ended an hour ago; the API refuses a mute that ends in the past.
    execute_as_owner(
        &app.stores.postgres,
        &format!(
            "INSERT INTO inbox_mutes (tenant_id, subject, muted_at, muted_until, actor) \
             VALUES ('{}', 'session:{OTHER_SESSION}', '{}', '{}', 'local')",
            site_tenant(),
            rfc3339(now - TimeDelta::hours(2)),
            rfc3339(now - TimeDelta::hours(1)),
        ),
    )
    .await;
    let in_an_hour = rfc3339(now + TimeDelta::hours(1));
    for body in [
        json!({ "subject": { "kind": "monitor", "id": STUCK }, "muted_until": in_an_hour }),
        json!({ "subject": { "kind": "session", "id": SESSION }, "muted_until": null }),
    ] {
        let (status, _, problem) = send(&app, "POST", MUTES, Some(&body.to_string())).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{problem}");
    }

    let listed = |list: &Value| -> Vec<(String, Value)> {
        list["mutes"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|mute| (subject_text(&mute["subject"]), mute["muted_until"].clone()))
            .collect()
    };
    let (status, _, list) = send(&app, "GET", MUTES, None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    // By subject kind, sessions before monitors; the mute that ended isn't listed.
    assert_eq!(
        listed(&list),
        [
            (format!("session:{SESSION}"), Value::Null),
            (format!("monitor:{STUCK}"), json!(in_an_hour)),
        ]
    );

    let (status, _, _) = send(
        &app,
        "DELETE",
        &format!("{MUTES}?kind=monitor&id={STUCK}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, _, list) = send(&app, "GET", MUTES, None).await;
    assert_eq!(listed(&list), [(format!("session:{SESSION}"), Value::Null)]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_tenants_acknowledgements_and_mutes_are_its_own() {
    let (_database, mut app) = installed_app("attention-tenants").await;
    let now = super::clock();
    write_inbox(&mut app, now).await;
    let other_tenant = TenantId::from_uuid(uuid::Uuid::from_u128(0x0e));
    add_tenant(&app.stores.postgres, other_tenant).await;
    let registry = crate::features::registry().expect("unique ids");
    let other = app_with(Arc::clone(&app.stores), other_tenant, registry);
    let acknowledge = |call: u128, session: &str| {
        json!({ "fingerprint": fingerprint(call, session) }).to_string()
    };
    let monitor_mute =
        json!({ "subject": { "kind": "monitor", "id": STUCK }, "muted_until": null }).to_string();
    let session_mute =
        json!({ "subject": { "kind": "session", "id": SESSION }, "muted_until": null }).to_string();

    // The site's tenant acknowledges alert 1 and mutes its monitor. The other tenant does the
    // same, acknowledges alert 2 and mutes `SESSION` besides, then withdraws and unmutes the
    // first two.
    for (tenant_app, uri, body) in [
        (&app, ACKNOWLEDGEMENTS, acknowledge(1, SESSION)),
        (&app, MUTES, monitor_mute.clone()),
        (&other, ACKNOWLEDGEMENTS, acknowledge(1, SESSION)),
        (&other, MUTES, monitor_mute),
        (&other, ACKNOWLEDGEMENTS, acknowledge(2, OTHER_SESSION)),
        (&other, MUTES, session_mute),
    ] {
        let (status, _, problem) = send(tenant_app, "POST", uri, Some(&body)).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "POST {uri}: {problem}");
    }
    for uri in [
        withdrawal_uri(&fingerprint(1, SESSION)),
        format!("{MUTES}?kind=monitor&id={STUCK}"),
    ] {
        let (status, _, problem) = send(&other, "DELETE", &uri, None).await;
        assert_eq!(status, StatusCode::NO_CONTENT, "DELETE {uri}: {problem}");
    }

    // The site's inbox shows its own marks, as the other tenant's left them.
    let (status, _, inbox) = send(&app, "GET", &inbox_uri(now), None).await;
    assert_eq!(status, StatusCode::OK, "{inbox}");
    let marks: Vec<String> = inbox["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            format!(
                "{} acknowledged={} mute={}",
                item["id"].as_str().expect("an id"),
                item["acknowledged_at"].is_string(),
                subject_text(&item["mute"]["subject"]),
            )
        })
        .collect();
    let alert = |alert_id: u128| uuid::Uuid::from_u128(alert_id);
    assert_eq!(
        marks,
        [
            format!(
                "{} acknowledged=false mute=none",
                scry_schema::EventId::derive_in(
                    scry_schema::CoreTable::Wait,
                    scry_schema::Owner::Harness(&scry_schema::HarnessKind::ClaudeCode),
                    &[
                        &format!("{SESSION}:{}", (now - TimeDelta::minutes(5)).to_rfc3339())
                            .parse()
                            .unwrap()
                    ]
                )
            ),
            format!("{} acknowledged=false mute=monitor:{STUCK}", alert(2)),
            format!("{} acknowledged=false mute=monitor:{STUCK}", alert(6)),
            format!("{} acknowledged=true mute=monitor:{STUCK}", alert(1)),
            format!("{} acknowledged=false mute=monitor:{STUCK}", alert(4)),
        ]
    );

    // Each tenant's mutes list holds its own mutes alone.
    for (tenant_app, mutes) in [
        (&app, [format!("monitor:{STUCK}")]),
        (&other, [format!("session:{SESSION}")]),
    ] {
        let (status, _, list) = send(tenant_app, "GET", MUTES, None).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let subjects: Vec<String> = list["mutes"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|mute| subject_text(&mute["subject"]))
            .collect();
        assert_eq!(subjects, mutes);
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_item_names_an_untitled_session_by_its_first_prompt() {
    let (_database, mut app) = installed_app("attention-first-prompt").await;
    let now = super::clock();
    write_inbox(&mut app, now).await;
    let client = client_on(app.stores.clickhouse.database());
    let row = format!(
        "'{}', unhex('{:032x}'), '2026-11-01 10:00:00', 'claude-code.transcript', unhex('{SESSION}')",
        site_tenant(),
        0xd1
    );
    for statement in [
        format!(
            "INSERT INTO core_message (tenant_id, event_id, ts, stream, session_id, role, \
             is_injected) VALUES ({row}, 'user', false)"
        ),
        format!(
            "INSERT INTO core_content_messages (tenant_id, event_id, ts, stream, session_id, \
             blocks, text) VALUES ({row}, '[]', 'Fix the parser\\nIt drops rows')"
        ),
    ] {
        client.query(&statement).execute().await.expect("inserts");
    }

    let (status, _, inbox) = send(&app, "GET", &inbox_uri(now), None).await;
    assert_eq!(status, StatusCode::OK, "{inbox}");
    for item in inbox["items"].as_array().expect("items") {
        let session = &item["session"];
        let expected = if session["id"] == SESSION {
            json!("Fix the parser")
        } else {
            Value::Null
        };
        assert_eq!(session["first_prompt"], expected, "{item}");
        assert_eq!(session["title"], Value::Null);
    }
}
