//! The live pass and a fresh load must assemble the same holders.

use super::*;
use crate::counter::Inputs;

const RANGE: &str = "/api/v0/usage/total?from=2026-01-01T00:00:00Z&to=2026-01-03T00:00:00Z";

#[tokio::test]
#[ignore = "needs the services"]
async fn a_count_survives_reversed_arrival_restart_replay_and_a_price_edit() {
    let tenant = site_tenant();
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream = "claude-code.transcript".parse().expect("a stream");
    let mut reference: Option<Arc<crate::counter::Counted>> = None;
    for order in [["original", "fork"], ["fork", "original"]] {
        let mut r = Replaying::new("counted").await;
        r.tenant = *tenant.as_uuid();
        let mut app = app_on(Arc::clone(&r.stores), tenant);
        let mut inputs = Inputs::default();
        assert_eq!(
            send(&app, "GET", RANGE, None).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let mut previous = inputs.tick(&app, tenant).await;
        assert_eq!(
            previous.number,
            inputs.tick(&app, tenant).await.number,
            "an idle tick"
        );
        for name in order {
            let reply = copies::reply(name, (name == "fork").then_some("original"));
            r.insert_on(&stream, &[(r.tenant, &reply)]).await;
            let scans: Vec<_> = Scan::for_harness(&harness, &r.live, blocks(8))
                .into_iter()
                .map(|scan| scan.with_counters(&app.counters))
                .collect();
            r.run_scans(
                &scans,
                &ExtId::from(&harness.def().kind),
                &harness.storage_normalizers(),
            )
            .await;
            let current = inputs.tick(&app, tenant).await;
            assert!(current.number > previous.number);
            let pinned = format!("{RANGE}&table={}", previous.number);
            assert_eq!(send(&app, "GET", &pinned, None).await.0, StatusCode::OK);
            // Drop the in-memory lists in the middle of the import.
            app = app_on(Arc::clone(&r.stores), tenant);
            inputs = Inputs::default();
            previous = inputs.tick(&app, tenant).await;
            assert!(previous.number > current.number);
            assert_eq!(previous.table, current.table);
            let (status, _, gone) = send(&app, "GET", &pinned, None).await;
            assert_eq!(status, StatusCode::GONE);
            assert_eq!(gone["type"], "/problems/table-gone");
        }
        if let Some(first) = &reference {
            assert_eq!(previous.table, first.table);
        }
        let path = format!(
            "{RANGE}&filter=harness:claude-code&filter=model:claude-opus-5-5&filter=model:other&time_zone=America%2FLos_Angeles"
        );
        let (status, _, answer) = send(&app, "GET", &path, None).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["total"]["calls"], 1);
        assert_eq!(answer["total"]["input_uncached"], 8);
        assert_eq!(answer["total"]["output"], 5);
        assert_eq!(answer["total"]["cost_usd"], "0.000132000000000");
        assert_eq!(answer["days"][0]["day"], "2026-01-01");
        assert_eq!(answer["days"][0]["total"], answer["total"]);
        let (_, _, excluded) =
            send(&app, "GET", &format!("{RANGE}&filter=harness:codex"), None).await;
        assert_eq!(excluded["total"]["calls"], 0);

        let id = SessionId::derive(
            Owner::Harness(&harness.def().kind),
            &[&"original".parse().expect("session")],
        );
        assert_eq!(previous.table.calls(id).len(), 1);
        r.stores
            .postgres
            .start_replay(&ReplayTrigger::Session {
                tenant_id: tenant,
                harness: harness.def().kind.clone(),
                session_id: id,
            })
            .await
            .expect("queues replay");
        r.replay(&runner(&harness).with_counters(&app.counters))
            .await;
        let replayed = inputs.tick(&app, tenant).await;
        assert!(replayed.number > previous.number);
        assert_eq!(replayed.table, previous.table);
        reference = Some(previous);

        let price = r#"{"model":"claude-opus-5-5","bucket":"output","speed":"standard","service_tier":"","region":"","prompt_tier":"base","effective_from":null,"nano_usd_per_mtok":123}"#;
        assert_eq!(
            send(&app, "POST", "/api/v0/prices", Some(price)).await.0,
            StatusCode::CREATED
        );
        let edited = inputs.tick(&app, tenant).await;
        assert!(edited.number > replayed.number);
        let (_, _, latest) = send(&app, "GET", RANGE, None).await;
        assert_eq!(latest["total"]["cost_usd"], "0.000032000000615");
        let pinned = format!("{RANGE}&table={}", replayed.number);
        assert_eq!(
            send(&app, "GET", &pinned, None).await.2["total"],
            answer["total"]
        );
    }
}
