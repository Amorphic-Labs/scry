//! Routes whose query string narrows what they read: a range's changes and the logins a task could
//! run on.

use serde_json::{Value, json};

use super::sessions::get_json;
use super::*;

#[tokio::test]
#[ignore = "needs the services"]
async fn the_changes_of_a_range_are_each_harness_or_one_harness() {
    let database = DedicatedDatabase::new("change-markers");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;

    // One host moves Claude Code from 1.0 to 2.0 and Codex from 0.171.0 to 0.172.0, each in a
    // later session than its first.
    let host = "00000000-0000-4000-8000-000000000001";
    let row = |event, session, ts: &str, stream: &str, version: &str| {
        format!(
            "('{tenant}', {}, '{ts}', '{host}', '{stream}', '{version}', {}, '{ts}')",
            id_literal_for(tenant, event),
            id_literal_for(tenant, session),
        )
    };
    let rows = [
        row(
            1,
            10,
            "2026-01-01 00:00:00",
            "claude-code.transcript",
            "1.0",
        ),
        row(
            2,
            11,
            "2026-01-01 12:00:00",
            "claude-code.transcript",
            "2.0",
        ),
        row(3, 12, "2026-01-01 00:00:00", "codex.rollout", "0.171.0"),
        row(4, 13, "2026-01-01 13:00:00", "codex.rollout", "0.172.0"),
    ];
    client_on(&database)
        .query(&format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, host, stream, \
             harness_version, session_id, start_time) VALUES {}",
            rows.join(", ")
        ))
        .execute()
        .await
        .expect("writes the calls");

    let (from, to) = ("2026-01-01T06:00:00Z", "2026-01-02T00:00:00Z");
    let markers = format!("/api/v0/changes?from={from}&to={to}");
    let versions = |body: &Value| -> Vec<Value> {
        body["markers"]
            .as_array()
            .expect("markers")
            .iter()
            .map(|marker| marker["change"]["version"].clone())
            .collect()
    };
    let every = get_json(&app, &markers).await;
    assert_eq!(
        versions(&every),
        [json!("2.0"), json!("0.172.0")],
        "{every}"
    );
    assert_eq!(every["is_truncated"], json!(false));
    let codex = get_json(&app, &format!("{markers}&harness=codex")).await;
    assert_eq!(versions(&codex), [json!("0.172.0")], "{codex}");
}

/// Writes one reading of a Claude Code login and one of a Codex login of the site's tenant,
/// fetched an hour ago, with no runway and a reset 3 days on, so the answer doesn't change
/// between two reads.
async fn write_readings(claude_account: &str, codex_account: &str) {
    #[expect(
        clippy::disallowed_methods,
        reason = "the route hint reads the readings of the days before now"
    )]
    let now = Utc::now();
    let format = "%Y-%m-%d %H:%M:%S";
    let fetched_at = (now - TimeDelta::hours(1)).format(format);
    let resets_at = (now + TimeDelta::days(3)).format(format);
    let tenant = site_tenant();
    let sql = format!(
        "INSERT INTO core_quota_sample (tenant_id, event_id, ts, stream, harness, account, \
         window, used_basis_points, resets_at, fetched_at, source) VALUES \
         ('{tenant}', unhex('{:032x}'), '{fetched_at}', 'claude-code.quota', 'claude-code', \
          '{claude_account}', 'five_hour', 4000, '{resets_at}', '{fetched_at}', 'usage_request'), \
         ('{tenant}', unhex('{:032x}'), '{fetched_at}', 'codex.quota', 'codex', \
          '{codex_account}', 'seven_day', 2000, '{resets_at}', '{fetched_at}', 'app_server')",
        random(),
        random()
    );
    raw_client()
        .query(&sql)
        .execute()
        .await
        .expect("inserts the samples");
}

/// The options of a route hint answer whose account is `account`.
fn options_of<'a>(hint: &'a Value, account: &str) -> Vec<&'a Value> {
    hint["options"]
        .as_array()
        .expect("a list")
        .iter()
        .filter(|option| option["account"] == account)
        .collect()
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_route_hint_ranks_every_login_or_one_harness() {
    // The feature reader reads only the site's tenant; random accounts keep other runs'
    // readings apart.
    let app = app(site_tenant()).await;
    let (claude, codex) = (
        format!("acct-{:08x}", random() >> 96),
        format!("acct-{:08x}", random() >> 96),
    );
    write_readings(&claude, &codex).await;
    let hint = get_json(&app, "/api/v0/quota/route-hint?harness=codex").await;
    let options = hint["options"].as_array().expect("a list");
    assert!(
        options.iter().all(|option| option["harness"] == "codex"),
        "{hint}"
    );
    let [option] = options_of(&hint, &codex)[..] else {
        panic!("one option of {codex}: {hint}");
    };
    assert_eq!(option["tightest"]["window"], "seven_day");
    assert_eq!(option["tightest"]["used_percent"], 20.0);
    assert_eq!(option["windows"], json!([option["tightest"]]));

    // Without a harness, every login is an option.
    let every = get_json(&app, "/api/v0/quota/route-hint").await;
    assert_eq!(options_of(&every, &claude).len(), 1, "{every}");
    assert_eq!(options_of(&every, &codex).len(), 1, "{every}");
}
