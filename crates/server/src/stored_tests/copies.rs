//! A fork can replay while the original still has only its seeded rows.
use super::*;
use scry_count::{CallKey, CallLine, CallList, Held, LineOrigin, ModelCallLine, PriceBook, Tokens};
use scry_schema::{CallCopyKind, CallCopyRow, CallOrigin, LlmCallId};

pub(super) fn reply(session: &str, requester: Option<&str>) -> String {
    serde_json::json!({
        "type": "assistant", "timestamp": "2026-01-02T03:04:05Z", "sessionId": session,
        "uuid": "answer", "requestId": "request", "requestSessionId": requester,
        "message": {
            "model": "claude-opus-5-5", "role": "assistant", "id": "message",
            "stop_reason": "end_turn", "content": [{"type": "text", "text": "Done."}],
            "usage": {"input_tokens": 8, "output_tokens": 5}
        }
    })
    .to_string()
}

impl Replaying {
    async fn seed_copies(&self) {
        let migration =
            include_str!("../../../store/migrations/clickhouse/20270101230356_call_copies.sql");
        client_on(&self.database)
            .query(migration.trim().trim_end_matches(';'))
            .execute()
            .await
            .expect("seeds the copy table");
    }

    async fn stored_request(&self, session: SessionId) -> CallCopyRow {
        let rows = self
            .stores
            .clickhouse
            .read_unit(
                TenantId::from_uuid(self.tenant),
                Unit::Session(session),
                &[CoreTable::CallCopy],
            )
            .await
            .expect("reads the session");
        let mut requests = rows.into_iter().filter_map(|row| match row {
            CoreRow::CallCopy(row) if row.kind == CallCopyKind::Request => Some(*row),
            _ => None,
        });
        let row = requests.next().expect("one request");
        assert!(requests.next().is_none(), "the swap removed the seed");
        row
    }

    async fn replay_holder(&self, harness: &Arc<dyn Harness>, session_id: SessionId) {
        self.stores
            .postgres
            .start_replay(&ReplayTrigger::Session {
                tenant_id: TenantId::from_uuid(self.tenant),
                harness: harness.def().kind.clone(),
                session_id,
            })
            .await
            .expect("starts the run");
        self.replay(&runner(harness)).await;
    }
}

fn request_list(row: CallCopyRow) -> Arc<CallList> {
    let mut list = CallList::new(row.session_id);
    let origin = match row.origin {
        CallOrigin::Own => LineOrigin::Own,
        CallOrigin::Copied => LineOrigin::Copied {
            from: row.copied_from,
            has_new_time: false,
        },
        _ => panic!("a transcript with original timestamps"),
    };
    assert_eq!((row.input_uncached, row.output), (Some(8), Some(5)));
    list.join([CallLine {
        at: row.header.ts,
        session: row.session_id,
        holds: Held::Model(ModelCallLine {
            position: None,
            id: CallKey::Request {
                call: LlmCallId::from_bytes(*row.call_id.expect("request id").as_bytes()),
                message: row.message_key,
            },
            model: row.model,
            tokens: Some(Tokens::from([8, 0, 0, 0, 5, 0])),
            reasoning: 0,
            parts: Box::default(),
            is_finished: row.is_finished,
            origin,
            source: row.source,
            speed: row.speed,
            service_tier: row.service_tier,
            region: row.region,
        }),
    }])
    .expect("one session");
    Arc::new(list)
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_refused_copy_insert_holds_the_cursor_and_live_progress_until_retry() {
    let r = Replaying::new("refused-copy").await;
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream = "claude-code.transcript".parse().expect("a valid stream");
    r.insert_on(&stream, &[(r.tenant, &reply("original", None))])
        .await;
    let client = client_on(&r.database);
    client
        .query("ALTER TABLE core_call_copy ADD CONSTRAINT refuse CHECK kind != 'request'")
        .execute()
        .await
        .expect("adds the constraint");
    let scan = Scan::for_harness(&harness, &r.live, blocks(8))
        .into_iter()
        .find(|scan| scan.key() == &logs_scan(&harness))
        .expect("a log scan");
    let events = r.live.subscribe();
    let error = scan
        .pass(&r.stores, &r.heads)
        .await
        .expect_err("the copy insert fails");
    assert!(matches!(
        error,
        PassError::InsertCore {
            table: CoreTable::CallCopy,
            ..
        }
    ));
    assert_eq!(r.done_hi(&harness).await.unwrap_or_default(), 0);
    assert!(events.is_empty());
    client
        .query("ALTER TABLE core_call_copy DROP CONSTRAINT refuse")
        .execute()
        .await
        .expect("drops the constraint");
    assert_eq!(
        scan.pass(&r.stores, &r.heads).await.expect("retries"),
        Progress::Advanced
    );
    assert!(r.done_hi(&harness).await.expect("a cursor") > 0);
    assert!(!events.is_empty());
    let session = SessionId::derive(
        Owner::Harness(&harness.def().kind),
        &[&"original".parse().expect("session")],
    );
    assert_eq!(r.stored_request(session).await.output, Some(5));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_replayed_fork_counts_with_the_seed_until_the_original_replays() {
    let r = Replaying::new("fork-before-seed").await;
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream = "claude-code.transcript".parse().expect("a valid stream");
    let session = |name: &str| {
        SessionId::derive(
            Owner::Harness(&harness.def().kind),
            &[&name.parse().expect("a valid session")],
        )
    };
    let (original, fork) = (session("original"), session("fork"));
    r.insert_on(
        &stream,
        &[
            (r.tenant, &reply("original", None)),
            (r.tenant, &reply("fork", Some("original"))),
        ],
    )
    .await;
    r.normalize(&harness).await;

    // Recreate the upgrade from the conversation rows in this test's own database.
    for _ in 0..2 {
        r.seed_copies().await;
    }
    r.replay_holder(&harness, fork).await;
    let seed = r.stored_request(original).await;
    let copy = r.stored_request(fork).await;
    assert_eq!((seed.header.normalizer_version, seed.message_key), (0, 0));
    assert_ne!(copy.message_key, 0);
    assert_eq!(copy.copied_from, Some(original));
    assert_eq!(copy.call_id, seed.call_id);
    assert_ne!(copy.source_id, seed.source_id);
    let counted = scry_count::count(
        &[request_list(seed), request_list(copy.clone())],
        PriceBook::built_in(),
    );
    assert_eq!(counted.calls(original).len(), 1);
    assert_eq!(counted.calls(fork), Vec::new());

    r.replay_holder(&harness, original).await;
    let replaced = r.stored_request(original).await;
    assert!(replaced.header.normalizer_version > 0);
    assert_eq!(replaced.message_key, copy.message_key);
    assert_eq!(r.stored_request(fork).await, copy);
    r.replay_holder(&harness, fork).await;
    assert_eq!(r.stored_request(fork).await, copy);
    assert_eq!(r.stored_request(original).await, replaced);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn replay_keeps_a_seed_when_its_raw_records_are_gone() {
    let r = Replaying::new("seed-without-raw").await;
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream = "claude-code.transcript".parse().expect("a valid stream");
    let session = SessionId::derive(
        Owner::Harness(&harness.def().kind),
        &[&"original".parse().expect("session")],
    );
    r.insert_on(&stream, &[(r.tenant, &reply("original", None))])
        .await;
    r.normalize(&harness).await;
    r.seed_copies().await;
    let seed = r.stored_request(session).await;
    assert_eq!(seed.header.normalizer_version, 0);
    client_on(&r.database)
        .query("DELETE FROM raw_otel_logs WHERE tenant_id = {tenant:UUID} SETTINGS lightweight_deletes_sync = 2")
        .param("tenant", r.tenant.to_string())
        .execute()
        .await
        .expect("deletes just the raw records");
    r.replay_holder(&harness, session).await;
    assert_eq!(r.stored_request(session).await, seed);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn adding_the_call_reader_replays_a_fork_with_no_own_lines() {
    let r = Replaying::new("added-copies").await;
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let stream = "claude-code.transcript".parse().expect("a valid stream");
    let kind = &harness.def().kind;
    // Give every scan a cursor so creating one cannot trigger the replay.
    r.start(&harness).await;
    r.replay(&runner(&harness)).await;
    r.insert_on(&stream, &[(r.tenant, &reply("fork", Some("original")))])
        .await;
    r.normalize(&harness).await;
    execute_as_owner(
        &r.stores.postgres,
        "DELETE FROM normalizer_versions WHERE normalizer = 'claude-code.calls'",
    )
    .await;
    client_on(&r.database)
        .query("TRUNCATE TABLE core_call_copy SYNC")
        .execute()
        .await
        .expect("removes the new reader's rows");
    assert_eq!(
        r.start_owners(std::slice::from_ref(&harness), &[])
            .await
            .len(),
        1
    );
    r.replay(&runner(&harness)).await;
    let fork = SessionId::derive(
        Owner::Harness(kind),
        &[&"fork".parse().expect("valid session")],
    );
    let copy = r.stored_request(fork).await;
    assert_eq!(copy.origin, CallOrigin::Copied);
    assert_eq!(copy.output, Some(5));
    assert_eq!(
        r.start_owners(std::slice::from_ref(&harness), &[]).await,
        Vec::new()
    );
}
