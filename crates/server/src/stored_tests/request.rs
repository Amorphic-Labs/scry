//! What a Claude Code model call sent, end to end against the dev stores: a synthetic session's
//! transcript lines normalized and run-hash linked as a pass and a settle write them, then read
//! through `GET /api/v0/sessions/{session_id}/llm-calls/{call_id}/request`.

use scry_sanitizer::TaggedField;
use scry_schema::LlmCallId;
use serde_json::{Value, json};

use super::*;
use crate::fixtures::secret_tag;

/// The session: three recorded requests, each keeping its predecessor's messages, a call whose
/// response names no request and one whose request Claude Code never wrote. Its messages are text
/// alone, with only `role` and `content`, so the messages API's blocks rebuild them exactly, and
/// its first two requests hold no thinking signature or secret, which stored content drops and
/// masks. The third request's blob holds a secret. Each `requestDigest` is SHA-256 of the canonical
/// JSON of the body written out literally when the fixture was made, by Claude Code's rule, which
/// `request_digest` implements.
const TRANSCRIPT: &str = include_str!("../../tests/fixtures/claude-code-request-replay.jsonl");

/// A subagent's file of the session's second prompt: its lines carry that prompt, so its turn, and
/// its one request names its prompt's run.
const SUBAGENT: &str =
    include_str!("../../tests/fixtures/claude-code-request-replay-subagent.jsonl");

/// The secret the third request's blob holds.
const SECRET: &str = "tok-synthetic-request-secret";

/// The id Claude Code's normalizer gives an entity of native id `native`.
fn claude_code_id<E: scry_schema::Entity>(native: &str) -> scry_schema::EventId<E> {
    let native: NativeId = native.parse().expect("a native id");
    scry_schema::EventId::derive(Owner::Harness(&HarnessKind::ClaudeCode), &[&native])
}

/// Writes [`TRANSCRIPT`] and [`SUBAGENT`] to the raw logs as the agent forwards them, each line
/// at its byte offset in its file and its prompt's turn, the secret tagged; normalizes them with the
/// Claude Code harness's normalizers; and settles their turns with the run-hash linker.
async fn store_transcript(linking: &Linking, database: &DatabaseName) {
    let (mut lines, mut files, mut offsets, mut prompts, mut tags) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (file, text) in [("main.jsonl", TRANSCRIPT), ("agent.jsonl", SUBAGENT)] {
        let (mut offset, mut prompt) = (0, String::new());
        for line in text.lines() {
            let body: Value = serde_json::from_str(line).expect("a JSON line");
            if let Some(id) = body["promptId"].as_str() {
                id.clone_into(&mut prompt);
            }
            lines.push(line);
            files.push(file);
            offsets.push(offset.to_string());
            prompts.push(prompt.clone());
            tags.push(line.find(SECRET).map_or_default(|start| {
                secret_tag("test-rule", start..start + SECRET.len(), TaggedField::Body).1
            }));
            offset += line.len() + 1;
        }
    }
    client_on(database)
        .query(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, LogAttributes, Body) \
             SELECT toDateTime64('2026-11-02 17:00:00', 9), \
                map('scry.tenant_id', {tenant:String}, 'scry.stream', 'claude-code.transcript', \
                    'claude-code.prompt_id', {prompts:Array(String)}[line]), \
                if({tags:Array(String)}[line] = '', \
                    map('scry.file', {files:Array(String)}[line], \
                        'scry.offset', {offsets:Array(String)}[line]), \
                    map('scry.file', {files:Array(String)}[line], \
                        'scry.offset', {offsets:Array(String)}[line], \
                        'scry.secret.0', {tags:Array(String)}[line])), \
                {bodies:Array(String)}[line] \
             FROM (SELECT arrayJoin(arrayEnumerate({bodies:Array(String)})) AS line) \
             ORDER BY line",
        )
        .param("tenant", linking.origin.tenant_id.to_string())
        .param("prompts", &prompts)
        .param("files", &files)
        .param("tags", &tags)
        .param("offsets", &offsets)
        .param("bodies", &lines)
        .execute()
        .await
        .expect("inserts the transcript");
    normalize_and_settle(linking).await;
}

/// Normalizes every Claude Code transcript record in the raw logs with the Claude Code harness's
/// normalizers, and settles their turns with the run-hash linker.
async fn normalize_and_settle(linking: &Linking) {
    let clickhouse = &linking.stores.clickhouse;
    let stream: StreamName = "claude-code.transcript".parse().expect("a valid stream");
    let blocks = BlockRange::new(0, block_max(clickhouse, LOGS).await).expect("a block range");
    let records = clickhouse
        .read_raw(RawTable::Logs, blocks, &[stream], &|_| true, usize::MAX)
        .await
        .expect("reads the transcript")
        .expect("an unbounded read fits")
        .records;
    let harness = scry_harness_claude_code::ClaudeCode::default();
    let normalizers: Vec<Arc<dyn Normalizer>> = harness
        .storage_normalizers()
        .into_iter()
        .map(Arc::from)
        .collect();
    let mapped = MappedRange::from_records(
        &normalizers,
        Some(&harness),
        &records,
        &PurgeReach::default(),
    );
    let rows = mapped
        .tables
        .into_iter()
        .flat_map(|table| table.into_rows().into_vec())
        .collect();
    linking.write(rows).await;
    linking.link(&settle_at_once()).await;
    assert_eq!(linking.queued().await, 0, "every turn settles");
}

/// A session whose file opens with `opening`, a line that writes no message row, sent in a read
/// pass of its own a second before the rest: a prompt, the request that names `tail`, and its
/// answer.
async fn store_opened_session(
    linking: &Linking,
    database: &DatabaseName,
    opening: &str,
    tail: &str,
) {
    const SESSION: &str = "5e55a0e1-0000-4000-8000-0000000000bb";
    let lines = [
        opening.to_owned(),
        format!(
            r#"{{"cwd":"/work/demo","isSidechain":false,"sessionId":"{SESSION}","version":"2.1.325","type":"user","uuid":"00000000-0000-4000-8000-0000000000d1","parentUuid":null,"promptId":"f1a7c000-0000-4000-8000-0000000000d1","timestamp":"2026-11-02T17:00:01.000Z","message":{{"role":"user","content":"Rename the helper."}}}}"#
        ),
        format!(
            r#"{{"type":"api-request","id":"apireq-open","sessionId":"{SESSION}","timestamp":"2026-11-02T17:00:02.000Z","keep":0,"tail":["{tail}"],"params":{{"model":"claude-opus-5-5","max_tokens":32000}},"querySource":"repl_main_thread","version":"2.1.325"}}"#
        ),
        format!(
            r#"{{"cwd":"/work/demo","isSidechain":false,"sessionId":"{SESSION}","version":"2.1.325","type":"assistant","uuid":"00000000-0000-4000-8000-0000000000d2","parentUuid":"00000000-0000-4000-8000-0000000000d1","timestamp":"2026-11-02T17:00:03.000Z","requestId":"req_open","message":{{"id":"msg_open","model":"claude-opus-5-5","role":"assistant","type":"message","content":[{{"type":"text","text":"Renamed it."}}],"stop_reason":"end_turn","stop_sequence":null,"usage":{{"cache_creation_input_tokens":0,"cache_read_input_tokens":0,"input_tokens":3,"output_tokens":5,"service_tier":"standard"}}}},"requestRef":"apireq-open"}}"#
        ),
    ];
    let offsets: Vec<String> = line_offsets(lines.iter().map(String::as_str))
        .iter()
        .map(ToString::to_string)
        .collect();
    // The opening line in an insert of its own, so a block and a read time before the rest.
    for (lines, offsets, second) in [
        (&lines[..1], &offsets[..1], 0),
        (&lines[1..], &offsets[1..], 1),
    ] {
        client_on(database)
            .query(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, LogAttributes, Body) \
                 SELECT toDateTime64('2026-11-02 17:00:00', 9) + toIntervalSecond({second:Int64}), \
                    map('scry.tenant_id', {tenant:String}, 'scry.stream', 'claude-code.transcript', \
                        'claude-code.prompt_id', 'f1a7c000-0000-4000-8000-0000000000d1'), \
                    map('scry.file', 'open.jsonl', 'scry.offset', {offsets:Array(String)}[line]), \
                    {bodies:Array(String)}[line] \
                 FROM (SELECT arrayJoin(arrayEnumerate({bodies:Array(String)})) AS line) \
                 ORDER BY line",
            )
            .param("second", second)
            .param("tenant", linking.origin.tenant_id.to_string())
            .param("offsets", offsets)
            .param("bodies", lines)
            .execute()
            .await
            .expect("inserts the session's lines");
    }
    normalize_and_settle(linking).await;
}

// A tail hash is a content hash, so a line the raw read misses at a file's start can only leave a
// message unmatched, never show the wrong lines. With a skipped kind first, which changes no run,
// the request's prompt resolves to Claude Code's own hash of it. With a user line that writes no
// row first, Claude Code's run holds both lines, so the request names the hash of both: it reads
// not found, and never as the prompt's run alone, whose hash the link stores.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_line_missed_at_a_files_start_leaves_a_message_unmatched_never_wrong() {
    // Claude Code's hashes of the prompt alone and of the run of both user lines.
    const PROMPT: &str = "ca3ea30dccb5d1f0f2221bee374ce33f265d8490f29b4950b2954ad3e38754ed";
    const BOTH: &str = "cb0d7e4f68e4afed6db9ddfb3963b2a099bf094660b5e0b1e01fe7e29f453873";
    let snapshot = r#"{"type":"file-history-snapshot","messageId":"m-0","snapshot":{},"isSnapshotUpdate":false}"#;
    let user = r#"{"type":"user","sessionId":"5e55a0e1-0000-4000-8000-0000000000bb","message":{"role":"user","content":"Earlier."}}"#;
    for (case, opening, tail, item) in [
        (
            "a skipped kind",
            snapshot,
            PROMPT,
            (json!("transcript"), Value::Null),
        ),
        (
            "a user line with no row",
            user,
            BOTH,
            (json!("unresolved"), json!("not_found")),
        ),
    ] {
        let database = DedicatedDatabase::new("call-request-opening");
        let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
        let app = app_reading((*database).clone(), tenant).await;
        let linking = run_hash_linking_on(Arc::clone(&app.stores), tenant).await;
        store_opened_session(&linking, &database, opening, tail).await;

        let page = session_request_page(
            &app,
            "5e55a0e1-0000-4000-8000-0000000000bb",
            "req_open",
            "limit=200",
        )
        .await;
        let items = page["items"].as_array().expect("items");
        let kinds: Vec<(Value, Value)> = items
            .iter()
            .map(|item| (item["kind"].clone(), item["reason"].clone()))
            .collect();
        assert_eq!(kinds, [item], "{case}");
        // The link stores the prompt's run alone, which the request in the second case doesn't name.
        let stored: Vec<String> = client_on(&database)
            .query(
                "SELECT lower(hex(assumeNotNull(hash))) FROM core_link \
                 WHERE tenant_id = {tenant:UUID} AND kind = 'run_hash' ORDER BY hash",
            )
            .param("tenant", tenant.to_string())
            .fetch_all()
            .await
            .expect("reads the run hashes");
        assert!(stored.contains(&PROMPT.to_owned()), "{case}: {stored:?}");
        assert!(!stored.contains(&BOTH.to_owned()), "{case}: {stored:?}");
        if let [only] = items.as_slice()
            && only["kind"] == "transcript"
        {
            let texts: Vec<&Value> = only["messages"]
                .as_array()
                .expect("messages")
                .iter()
                .flat_map(|message| message["content"]["blocks"].as_array().expect("blocks"))
                .map(|block| &block["text"])
                .collect();
            assert_eq!(texts, [&json!("Rename the helper.")], "{case}");
        }
    }
}

/// The request page of call `request_id` of the session, at `query`.
async fn request_page(app: &Arc<App>, request_id: &str, query: &str) -> Value {
    session_request_page(
        app,
        "5e55a0e1-0000-4000-8000-0000000000aa",
        request_id,
        query,
    )
    .await
}

/// The request page of call `request_id` of the session whose own id is `session`, at `query`.
async fn session_request_page(
    app: &Arc<App>,
    session: &str,
    request_id: &str,
    query: &str,
) -> Value {
    let session: SessionId = claude_code_id(session);
    let call: LlmCallId = claude_code_id(request_id);
    let uri = format!("/api/v0/sessions/{session}/llm-calls/{call}/request?{query}");
    let (status, _, page) = send(app, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{uri}: {page}");
    page
}

/// A request read a page at a time ([`paged_items`]).
struct PagedRequest {
    /// Every item, in order.
    items: Vec<Value>,
    /// Each page's own fields but its items.
    pages: Vec<Value>,
}

/// Every item of call `request_id`'s request, read `limit` at a time, with each page's own
/// fields but its items.
async fn paged_items(app: &Arc<App>, request_id: &str, limit: u32) -> PagedRequest {
    let (mut items, mut pages) = (Vec::new(), Vec::new());
    let mut query = format!("limit={limit}");
    loop {
        let mut page = request_page(app, request_id, &query).await;
        items.extend(page["items"].as_array().expect("items").iter().cloned());
        page.as_object_mut().expect("a page").remove("items");
        let next = page["next_start"].as_u64();
        pages.push(page);
        let Some(next) = next else {
            return PagedRequest { items, pages };
        };
        query = format!("limit={limit}&start={next}");
    }
}

/// The body a request page sent, rebuilt from its items and head, as Claude Code's
/// `requestDigest` reads it: each message's text blocks and role, the system prompt and tools,
/// the other fields, and each `cache_control` put back at its path.
fn rebuilt_body(page: &Value) -> Value {
    let text_blocks = |content: &Value| -> Vec<Value> {
        content["blocks"]
            .as_array()
            .expect("blocks")
            .iter()
            .map(|block| {
                assert_eq!(block["type"], "text", "a text-only fixture");
                json!({ "type": "text", "text": block["text"] })
            })
            .collect()
    };
    let messages: Vec<Value> = page["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            let content: Vec<Value> = match item["kind"].as_str() {
                Some("transcript") => item["messages"]
                    .as_array()
                    .expect("messages")
                    .iter()
                    .flat_map(|message| text_blocks(&message["content"]))
                    .collect(),
                Some("blob") => text_blocks(item),
                _ => panic!("an unresolved message: {item}"),
            };
            json!({ "role": item["role"], "content": content })
        })
        .collect();
    let json_text = |value: &Value| -> Value {
        serde_json::from_str(value.as_str().expect("JSON text")).expect("JSON")
    };
    let head = &page["head"];
    let mut body = json_text(&head["settings"]["params"]);
    body["system"] = json_text(&head["shape"]["system"]);
    body["tools"] = json_text(&head["shape"]["tools"]);
    body["messages"] = Value::Array(messages);
    // A request that recorded no `cache_control` puts none back.
    let cache_control = match &head["settings"]["cache_control"] {
        Value::Null => json!([]),
        paths => json_text(paths),
    };
    for entry in cache_control.as_array().expect("paths") {
        let mut at = &mut body;
        for step in entry["path"].as_array().expect("a path") {
            at = match step {
                Value::String(key) => &mut at[key.as_str()],
                Value::Number(index) => {
                    &mut at[usize::try_from(index.as_u64().expect("an index")).expect("an index")]
                }
                _ => panic!("a path step: {step}"),
            };
        }
        at["cache_control"] = entry["value"].clone();
    }
    body
}

/// The `requestDigest` the transcript's `api-request` line `id` recorded.
fn recorded_digest(id: &str) -> String {
    TRANSCRIPT
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a JSON line"))
        .find(|line| line["type"] == "api-request" && line["id"] == id)
        .and_then(|line| line["requestDigest"].as_str().map(str::to_owned))
        .expect("the request's line")
}

// A synthetic Claude Code session, normalized and linked end to end, reads through the endpoint:
// pages of any size concatenate to the whole request; its messages, system prompt, tools and
// settings rebuild the body Claude Code digested; a call without a written request reads why;
// and a stored part's secret reveals at its revision only.
#[tokio::test]
#[ignore = "needs the services"]
#[expect(
    clippy::too_many_lines,
    reason = "one session read through each of the endpoint's cases"
)]
async fn a_model_calls_request_reads_page_by_page_and_rebuilds_the_body_claude_code_sent() {
    let database = DedicatedDatabase::new("call-request");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let linking = run_hash_linking_on(Arc::clone(&app.stores), tenant).await;
    store_transcript(&linking, &database).await;

    // The second request keeps the first's prompt, then adds the assistant run of two lines, a
    // blob and the next prompt.
    let whole = request_page(&app, "req_0002", "limit=200").await;
    assert_eq!(whole["status"], "recorded", "{whole}");
    assert_eq!(
        (&whole["total"], &whole["own_from"]),
        (&json!(4), &json!(1))
    );
    let shape: Vec<(&Value, &Value, usize)> = whole["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            let lines = item["messages"].as_array().map_or(0, Vec::len);
            (&item["kind"], &item["role"], lines)
        })
        .collect();
    assert_eq!(
        shape,
        [
            (&json!("transcript"), &json!("user"), 1),
            (&json!("transcript"), &json!("assistant"), 2),
            (&json!("blob"), &json!("user"), 0),
            (&json!("transcript"), &json!("user"), 1),
        ]
    );

    // (a) Pages of one and of three hold every index once, in order, and only the first carries
    // the head of shape, settings and withheld fields; a later page omits it.
    for limit in [1, 3] {
        let PagedRequest { items, pages } = paged_items(&app, "req_0002", limit).await;
        assert_eq!(items, *whole["items"].as_array().expect("items"), "{limit}");
        let indexes: Vec<u64> = items
            .iter()
            .map(|item| item["index"].as_u64().expect("an index"))
            .collect();
        assert_eq!(indexes, [0, 1, 2, 3]);
        let head = &pages[0]["head"];
        assert!(head["shape"].is_object() && head["settings"].is_object());
        assert_eq!(head["withheld"], json!([]));
        for later in &pages[1..] {
            assert_eq!(later.get("head"), None, "{later}");
        }
    }
    // A page that starts at message 0 carries its head whether or not it names its start.
    assert_eq!(
        request_page(&app, "req_0002", "start=0&limit=1").await,
        request_page(&app, "req_0002", "limit=1").await
    );

    // (b) The first two requests' bodies rebuild to the digests their lines recorded.
    for (request_id, attempt) in [("req_0001", "apireq-0001"), ("req_0002", "apireq-0002")] {
        let page = request_page(&app, request_id, "limit=200").await;
        assert_eq!(
            scry_harness_claude_code::request_digest(&rebuilt_body(&page)),
            recorded_digest(attempt),
            "{request_id}: {page}"
        );
    }

    // (c) A response that names no request record, and one whose record was never written.
    for (request_id, reason) in [("req_0004", "no_record"), ("req_0005", "not_written")] {
        assert_eq!(
            request_page(&app, request_id, "").await,
            json!({ "status": "not_recorded", "reason": reason })
        );
    }

    // (d) The third request's blob shows its secret masked, which reveals at the part's revision
    // and refuses another.
    let third = request_page(&app, "req_0003", "").await;
    assert_eq!(
        (&third["total"], &third["own_from"]),
        (&json!(6), &json!(4))
    );
    let blob = &third["items"][5];
    assert_eq!(blob["kind"], "blob", "{third}");
    assert_eq!(blob["blocks"][0]["text"], "Use token [secret:test-rule:0].");
    let session: SessionId = claude_code_id("5e55a0e1-0000-4000-8000-0000000000aa");
    let revision = &blob["revision"];
    let reveal = |content_hash: &str| {
        format!(
            "/api/v0/sessions/{session}/secrets/request_part/{}?normalizer_version={}&content_hash={content_hash}",
            blob["part_id"].as_str().expect("a part id"),
            revision["normalizer_version"],
        )
    };
    let shown = revision["content_hash"].as_str().expect("a decimal hash");
    let (status, _, body) = send(&app, "GET", &reveal(shown), None).await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({ "secrets": [SECRET] }))
    );
    let other = (shown.parse::<u64>().expect("a decimal hash") ^ 1).to_string();
    assert_eq!(
        send(&app, "GET", &reveal(&other), None).await.0,
        StatusCode::CONFLICT
    );

    // The settings reveal through their own source, which masked nothing here.
    let settings = &third["head"]["settings"];
    let uri = format!(
        "/api/v0/sessions/{session}/secrets/request_settings/{}?normalizer_version={}&content_hash={}",
        settings["attempt_id"].as_str().expect("an attempt id"),
        settings["revision"]["normalizer_version"],
        settings["revision"]["content_hash"]
            .as_str()
            .expect("a decimal hash"),
    );
    assert_eq!(
        send(&app, "GET", &uri, None).await,
        (StatusCode::OK, None, json!({ "secrets": [] }))
    );

    // (e) The subagent's request names its prompt's run in its own file, which its parent's turn
    // links with the parent's lines.
    let subagent = session_request_page(&app, "a5b0c1d2", "req_sub_0001", "").await;
    let items = subagent["items"].as_array().expect("items");
    assert_eq!(
        (&subagent["total"], items.len()),
        (&json!(1), 1),
        "{subagent}"
    );
    assert_eq!(
        (&items[0]["kind"], &items[0]["role"]),
        (&json!("transcript"), &json!("user")),
        "{subagent}"
    );
    assert_eq!(
        scry_harness_claude_code::request_digest(&rebuilt_body(&subagent)),
        "6cd5f5d8e1ba15cd85d04f7bb1f25fc0d3c4d645fdcb0c05426071c886571979"
    );
}

/// The tail hashes the transcript's `api-request` line `id` recorded.
fn recorded_tail(id: &str) -> Vec<String> {
    TRANSCRIPT
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a JSON line"))
        .find(|line| line["type"] == "api-request" && line["id"] == id)
        .and_then(|line| {
            line["tail"].as_array().map(|tail| {
                tail.iter()
                    .filter_map(|hash| hash.as_str().map(str::to_owned))
                    .collect()
            })
        })
        .expect("the request's line")
}

/// Each item of call `request_id`'s request as (`kind`, `reason`), the reason null on a resolved
/// item.
async fn item_kinds(app: &Arc<App>, request_id: &str) -> Vec<(Value, Value)> {
    request_page(app, request_id, "limit=200").await["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| (item["kind"].clone(), item["reason"].clone()))
        .collect()
}

// A hash whose turn is still to be linked reads pending while that turn comes before the
// request, and resolves once it settles; a hash nothing holds reads not found when every turn
// before its request is linked, though a later one isn't.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_hash_of_a_turn_still_to_be_linked_reads_pending_until_it_settles() {
    let database = DedicatedDatabase::new("call-request-pending");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let linking = run_hash_linking_on(Arc::clone(&app.stores), tenant).await;
    store_transcript(&linking, &database).await;
    let client = client_on(&database);
    let run = async |sql: &str, hash: &str| {
        client
            .query(sql)
            .param("tenant", tenant.to_string())
            .param("hash", hash)
            .execute()
            .await
            .expect("runs");
    };

    // The second prompt's turn, whose answer the third request's tail names first, as if its
    // batch were still to come: its links are held aside.
    let answer = &recorded_tail("apireq-0003")[0];
    run(
        "CREATE TABLE held AS core_link ENGINE = MergeTree ORDER BY tuple()",
        answer,
    )
    .await;
    let turn = "unit IN (SELECT unit FROM core_link WHERE tenant_id = {tenant:UUID} \
                AND kind = 'run_hash' AND hash = unhex({hash:String}))";
    run(
        &format!(
            "INSERT INTO held SELECT * FROM core_link WHERE tenant_id = {{tenant:UUID}} AND {turn}"
        ),
        answer,
    )
    .await;
    run(
        &format!("DELETE FROM core_link WHERE tenant_id = {{tenant:UUID}} AND {turn}"),
        answer,
    )
    .await;
    // The first prompt's run hash, which the first request names, gone from its linked turn.
    let first_prompt = &recorded_tail("apireq-0001")[0];
    run(
        "DELETE FROM core_link WHERE tenant_id = {tenant:UUID} AND kind = 'run_hash' \
         AND hash = unhex({hash:String})",
        first_prompt,
    )
    .await;

    let (transcript, blob) = (json!("transcript"), json!("blob"));
    let unresolved = |reason: &str| (json!("unresolved"), json!(reason));
    // The first request comes before the unlinked turn's first line.
    assert_eq!(
        item_kinds(&app, "req_0001").await,
        [unresolved("not_found")]
    );
    // The third keeps the second prompt and adds its answer, both lines of the unlinked turn.
    let pending = [
        unresolved("pending"),
        (transcript.clone(), Value::Null),
        (blob.clone(), Value::Null),
        unresolved("pending"),
        unresolved("pending"),
        (blob.clone(), Value::Null),
    ];
    assert_eq!(item_kinds(&app, "req_0003").await, pending);

    // Once the turn's batch lands, its lines resolve.
    run("INSERT INTO core_link SELECT * FROM held", answer).await;
    let settled = [
        unresolved("not_found"),
        (transcript.clone(), Value::Null),
        (blob.clone(), Value::Null),
        (transcript.clone(), Value::Null),
        (transcript, Value::Null),
        (blob, Value::Null),
    ];
    assert_eq!(item_kinds(&app, "req_0003").await, settled);
}

// A line of a turn still to be linked between two lines of a linked run, as when its unit failed
// a pass and waits: the run's start and its last line are linked, but the reader can't show the
// run whole, so the request's message reads pending, never the run without the line.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_run_split_by_a_line_still_to_be_linked_reads_pending() {
    let database = DedicatedDatabase::new("call-request-split-run");
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let app = app_reading((*database).clone(), tenant).await;
    let linking = run_hash_linking_on(Arc::clone(&app.stores), tenant).await;
    store_transcript(&linking, &database).await;

    // The assistant run the second request names is the transcript's 4th and 5th lines.
    let offsets = line_offsets(TRANSCRIPT.lines());
    let mut header = linking.origin.header(EventId::from_bytes([77; 16]));
    header.stream = "claude-code.transcript".parse().expect("a valid stream");
    linking
        .write(vec![CoreRow::Message(Box::new(transcript_message(
            header,
            claude_code_id("5e55a0e1-0000-4000-8000-0000000000aa"),
            Some(TurnId::from_bytes([77; 16])),
            scry_schema::MessageRole::Assistant,
            "unlinked-line",
            offsets[3] + 1,
        )))])
        .await;

    assert_eq!(
        item_kinds(&app, "req_0002").await,
        [
            (json!("transcript"), Value::Null),
            (json!("unresolved"), json!("pending")),
            (json!("blob"), Value::Null),
            (json!("transcript"), Value::Null),
        ]
    );
}
