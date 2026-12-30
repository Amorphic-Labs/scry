//! Tests of the change read against ClickHouse (`just test-int scry-feature-changes`). Each test
//! makes a random tenant.

use chrono::{DateTime, Utc};
use scry_feature_changes::{ChangeKind, ChangeMarkerList, ChangeMarkerRow, HostSwitch, changes};
use scry_query::TimeRange;
use scry_schema::{HarnessKind, HostId, TenantId};
use scry_store::core_migrations;
use scry_store::test_util::{HttpClickHouse as ClickHouse, id_literal_for};

/// `text`, an RFC 3339 time.
fn at(text: &str) -> DateTime<Utc> {
    text.parse().expect("an RFC 3339 time")
}

/// The id of synthetic host `n`.
fn host(n: u8) -> String {
    format!("00000000-0000-4000-8000-0000000000{n:02}")
}

/// Writes `tenant`'s calls, session roots and host name. Host 1, named atlas, starts on Claude Code
/// 1.0 with opus, whose haiku subagent session, rooted only by the settled session facts, calls in
/// the range; it moves to 1.5 before the range, then 2.0, rolls back for a call whose OTel facet
/// names a rerouted model, returns and tries sonnet. Host 2 joins in the range on 2.0 with opus and
/// haiku in its first session, moves to 3.0, then tries sonnet. Host 3's early calls are unstamped.
/// Host 4 moves to 1.5 in the range, after host 1 did before it. A host that isn't an agent's id
/// switches too. Codex on host 1 starts in OTel, where a subagent thread its rollout links to the
/// first conversation tries another model, and moves from 0.171.0 to 0.172.0. A switch after the range's end doesn't
/// count yet.
fn write_history(ch: &ClickHouse, tenant: TenantId) {
    let stream_call =
        |stream: &str, event, ts: &str, host: &str, session, version: &str, model: &str| {
            format!(
                "('{tenant}', {}, '{ts}', '{host}', '{stream}', '{version}', {}, '{ts}', \
                  '{model}')",
                id_literal_for(tenant, event),
                id_literal_for(tenant, session),
            )
        };
    let call = |event, ts: &str, host: &str, session, version: &str, model: &str| {
        stream_call(
            "claude-code.transcript",
            event,
            ts,
            host,
            session,
            version,
            model,
        )
    };
    let (one, two, three, four) = (host(1), host(2), host(3), host(4));
    let calls = [
        call(1, "2026-01-01 00:00:00", &one, 100, "1.0", "opus"),
        call(2, "2026-01-11 01:00:00", &one, 99, "1.0", "haiku"),
        call(3, "2026-01-05 00:00:00", &one, 101, "1.5", "opus"),
        call(4, "2026-01-12 00:00:00", &one, 102, "2.0", "opus"),
        call(5, "2026-01-13 00:00:00", &one, 103, "1.0", "opus"),
        call(6, "2026-01-14 00:00:00", &one, 104, "2.0", "sonnet"),
        call(7, "2026-01-25 00:00:00", &one, 105, "4.0", "opus"),
        call(8, "2026-01-11 00:00:00", &two, 110, "2.0", "opus"),
        call(9, "2026-01-11 00:00:02", &two, 110, "2.0", "haiku"),
        call(10, "2026-01-15 00:00:00", &two, 111, "3.0", "opus"),
        call(11, "2026-01-16 00:00:00", &two, 112, "3.0", "sonnet"),
        call(12, "2026-01-01 00:00:00", &three, 120, "", "opus"),
        call(13, "2026-01-12 00:00:00", &three, 121, "2.0", "opus"),
        call(14, "2026-01-01 00:00:00", "legacy", 130, "1.0", "opus"),
        call(15, "2026-01-12 00:00:00", "legacy", 131, "9.0", "opus"),
        call(16, "2026-01-01 00:00:00", &four, 150, "1.0", "opus"),
        stream_call(
            "codex.rollout",
            22,
            "2026-01-12 00:00:00",
            &one,
            142,
            "0.171.0",
            "gpt-5.5-mini",
        ),
        call(17, "2026-01-15 00:00:00", &four, 151, "1.5", "opus"),
    ];
    ch.run(
        &format!(
            "INSERT INTO core_llm_call (tenant_id, event_id, ts, host, stream, harness_version, \
             session_id, start_time, served_model) VALUES {}",
            calls.join(", ")
        ),
        &[],
    );
    let facet = |event, ts: &str, stream: &str, session, version: &str, model: &str| {
        format!(
            "('{tenant}', {}, '{ts}', '{one}', '{stream}', '{version}', {}, '{model}')",
            id_literal_for(tenant, event),
            id_literal_for(tenant, session),
        )
    };
    ch.run(
        &format!(
            "INSERT INTO core_llm_call_otel (tenant_id, event_id, ts, host, stream, \
             harness_version, session_id, requested_model) VALUES {}, {}, {}",
            facet(
                5,
                "2026-01-13 00:00:00",
                "claude-code.otel",
                103,
                "1.0",
                "fable"
            ),
            facet(
                20,
                "2026-01-02 00:00:00",
                "codex.otel",
                140,
                "0.171.0",
                "gpt-5.5"
            ),
            facet(
                21,
                "2026-01-18 00:00:00",
                "codex.otel",
                141,
                "0.172.0",
                "gpt-5.5"
            ),
        ),
        &[],
    );
    write_roots_and_names(ch, tenant);
}

/// Writes the host name and session roots [`write_history`] describes, for `tenant`.
fn write_roots_and_names(ch: &ClickHouse, tenant: TenantId) {
    let one = host(1);
    ch.run(
        &format!(
            "INSERT INTO core_host (tenant_id, event_id, ts, host, stream, name) VALUES \
             ('{tenant}', {}, '2026-01-01 00:00:00', '{one}', 'scry.agent', 'atlas')",
            id_literal_for(tenant, 30),
        ),
        &[],
    );
    // The link loop roots the Claude Code subagent session and the Codex subagent thread.
    let root = |session, root| {
        format!(
            "('{tenant}', {}, {})",
            id_literal_for(tenant, session),
            id_literal_for(tenant, root)
        )
    };
    ch.run(
        &format!(
            "INSERT INTO core_session_fact (tenant_id, session_id, root_session_id) VALUES {}, {}",
            root(99, 100),
            root(142, 140),
        ),
        &[],
    );
}

#[test]
#[ignore = "needs the services"]
fn a_change_is_a_hosts_first_use_of_a_value_after_its_first_session() {
    let ch = ClickHouse::migrated_for(&[core_migrations()]);
    let tenant = ch.new_tenant();
    write_history(&ch, tenant);
    let (one, two) = (host(1), host(2));

    let range = TimeRange::new(at("2026-01-10T00:00:00Z"), at("2026-01-20T00:00:00Z"))
        .expect("a valid range");
    let read = |harness| {
        ChangeMarkerList::from_read(ch.reading(tenant).fetch_rows(&changes(range, harness)))
    };
    let change = |kind, harness, value: &str, previous: &str, hosts: &[(&str, &str)]| {
        let hosts: Vec<HostSwitch> = hosts
            .iter()
            .map(|&(id, time)| HostSwitch {
                host: id.parse::<HostId>().expect("a host id"),
                name: (id == one).then(|| "atlas".parse().expect("a host name")),
                at: at(time),
            })
            .collect();
        ChangeMarkerRow {
            kind,
            harness,
            value: value.to_owned(),
            previous: previous.to_owned(),
            at: hosts.first().expect("a host").at,
            hosts,
        }
    };
    let version = ChangeKind::HarnessVersion;
    let codex = change(
        version,
        HarnessKind::Codex,
        "0.172.0",
        "0.171.0",
        &[(&one, "2026-01-18T00:00:00Z")],
    );
    assert_eq!(
        read(None).markers,
        [
            change(
                version,
                HarnessKind::ClaudeCode,
                "2.0",
                "1.5",
                &[(&one, "2026-01-12T00:00:00Z")]
            ),
            change(
                ChangeKind::Model,
                HarnessKind::ClaudeCode,
                "sonnet",
                "haiku",
                &[
                    (&one, "2026-01-14T00:00:00Z"),
                    (&two, "2026-01-16T00:00:00Z")
                ],
            ),
            change(
                version,
                HarnessKind::ClaudeCode,
                "3.0",
                "2.0",
                &[(&two, "2026-01-15T00:00:00Z")]
            ),
            codex.clone(),
        ]
    );
    assert_eq!(read(Some(&HarnessKind::Codex)).markers, [codex]);
}
