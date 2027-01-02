//! Purge's invariants against the dev stores: a purged session leaves no row anywhere, a purged
//! secret no byte anywhere, a failed purge retries whole, a reader sees a secret's session missing
//! only during a swap, a purge goes ahead of a failing replay of its session without the replay's
//! retry restoring what it deleted, and a purge never interleaves with a scan pass's saved plan.
//! Every secret is a fake one built at run time.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use scry_sanitizer::TaggedField;
use scry_schema::MonitorRunRow;
use scry_store::server::monitors::MatchRunStatus;
use scry_store::server::purge::{RawScan, RecordTextView, ScannedRecord};
use scry_store::test_util::{add_tenant, kept_match_sessions, match_run};

use super::slow_thresholds::{queued_days, write_a_recent_call_line};
use super::*;
use crate::fixtures::secret_tag;
use crate::monitors::match_history::CERTIFICATES;
use crate::purge::scan_table;
use crate::scan::{PassBlocks, PassRead, read_pass};
use crate::session_index::session_blocks;

/// The rule of every fake secret's tag; no sanitizer rule is named so.
const RULE: &str = "test-purge";

/// The stream of the logs no harness reads.
const UNREAD: &str = "test-purge.unread";

/// The stream of the spans, which no harness reads.
const SPANS: &str = "test-purge.spans";

/// A fake secret no other test writes.
fn fake_secret() -> String {
    format!("tok{}{}", hex(), hex())
}

/// The attribute tagging the first `secret` in `text`, the text of `field`, as the agent tags
/// one.
fn tag(text: &str, field: TaggedField<'_>, secret: &str) -> (String, String) {
    let start = text.find(secret).expect("the text holds the secret");
    secret_tag(RULE, start..start + secret.len(), field)
}

/// The API over `r`'s stores for its tenant, with `harnesses` running.
pub(super) fn app(r: &Replaying, harnesses: &[&Arc<dyn Harness>]) -> Arc<App> {
    let app = app_on(Arc::clone(&r.stores), TenantId::from_uuid(r.tenant));
    let mut app = Arc::into_inner(app).expect("the only reference");
    app.harnesses = harnesses
        .iter()
        .map(|harness| Arc::clone(harness))
        .collect();
    Arc::new(app)
}

/// The id of a purge the API answered with.
fn purge_id(purge: &serde_json::Value) -> String {
    purge["id"].as_str().expect("an id").to_owned()
}

/// One log of the tenant to insert.
struct Log {
    /// Its day, such as `2026-01-02`.
    day: &'static str,
    stream: String,
    body: String,
    attributes: Vec<(String, String)>,
}

impl Log {
    /// A log on [`EventsHarness`]'s stream on 2026-01-02, tagged as holding `secret` in its body
    /// where it does.
    fn tagged(body: String, secret: &str) -> Self {
        let attributes = if body.contains(secret) {
            vec![tag(&body, TaggedField::Body, secret)]
        } else {
            Vec::new()
        };
        Self {
            day: "2026-01-02",
            stream: EventsHarness::stream().to_string(),
            body,
            attributes,
        }
    }
}

/// One span of the tenant to insert, on [`SPANS`], with its attributes and its events'.
struct Span {
    /// Its trace id, which the exporter writes empty for an all-zero one.
    trace_id: &'static str,
    attributes: Vec<(String, String)>,
    events: Vec<Vec<(String, String)>>,
}

/// Each span's events' keys, or values.
type EventColumn = Vec<Vec<Vec<String>>>;

/// `pairs`' keys and values, as two arrays.
fn keys_and_values(pairs: &[(String, String)]) -> (Vec<String>, Vec<String>) {
    pairs.iter().cloned().unzip()
}

impl Replaying {
    /// Inserts `logs`, of the tenant, as one block.
    async fn insert_logs(&self, logs: &[Log]) {
        let days: Vec<&str> = logs.iter().map(|log| log.day).collect();
        let streams: Vec<&str> = logs.iter().map(|log| log.stream.as_str()).collect();
        let bodies: Vec<&str> = logs.iter().map(|log| log.body.as_str()).collect();
        let (keys, values): (Vec<Vec<String>>, Vec<Vec<String>>) = logs
            .iter()
            .map(|log| keys_and_values(&log.attributes))
            .unzip();
        client_on(&self.database)
            .query(
                "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body, LogAttributes) \
                 SELECT toDateTime64(concat(record.1, ' 03:04:05'), 9), \
                   map('scry.tenant_id', {tenant:String}, 'scry.stream', record.2), record.3, \
                   mapFromArrays(record.4, record.5) \
                 FROM (SELECT arrayJoin(arrayZip({days:Array(String)}, {streams:Array(String)}, \
                   {bodies:Array(String)}, {keys:Array(Array(String))}, \
                   {values:Array(Array(String))})) AS record)",
            )
            .param("tenant", self.tenant.to_string())
            .param("days", &days)
            .param("streams", &streams)
            .param("bodies", &bodies)
            .param("keys", &keys)
            .param("values", &values)
            .execute()
            .await
            .expect("inserts logs");
    }

    /// Inserts one log per body, of the tenant on [`EventsHarness`]'s stream, as one block, each
    /// tagged as holding `secret` where it does.
    async fn insert_tagged(&self, bodies: &[String], secret: &str) {
        let logs: Vec<Log> = bodies
            .iter()
            .map(|body| Log::tagged(body.clone(), secret))
            .collect();
        self.insert_logs(&logs).await;
    }

    /// Inserts `spans`, of the tenant on [`SPANS`] on 2026-01-02, as one block.
    async fn insert_spans(&self, spans: &[Span]) {
        let trace_ids: Vec<&str> = spans.iter().map(|span| span.trace_id).collect();
        let (keys, values): (Vec<Vec<String>>, Vec<Vec<String>>) = spans
            .iter()
            .map(|span| keys_and_values(&span.attributes))
            .unzip();
        let (event_keys, event_values): (EventColumn, EventColumn) = spans
            .iter()
            .map(|span| {
                span.events
                    .iter()
                    .map(|event| keys_and_values(event))
                    .unzip()
            })
            .unzip();
        client_on(&self.database)
            .query(
                "INSERT INTO raw_otel_traces (Timestamp, TraceId, SpanId, SpanName, \
                   ResourceAttributes, SpanAttributes, `Events.Timestamp`, `Events.Name`, \
                   `Events.Attributes`) \
                 SELECT toDateTime64('2026-01-02 03:04:05', 9), span.1, 'b7ad6b7169203331', \
                   'test.span', map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}), \
                   mapFromArrays(span.2, span.3), \
                   arrayMap(k -> toDateTime64('2026-01-02 03:04:05', 9), span.4), \
                   arrayMap(k -> 'test.event', span.4), \
                   arrayMap((k, v) -> mapFromArrays(k, v), span.4, span.5) \
                 FROM (SELECT arrayJoin(arrayZip({trace_ids:Array(String)}, \
                   {keys:Array(Array(String))}, {values:Array(Array(String))}, \
                   {event_keys:Array(Array(Array(String)))}, \
                   {event_values:Array(Array(Array(String)))})) AS span)",
            )
            .param("tenant", self.tenant.to_string())
            .param("stream", SPANS)
            .param("trace_ids", &trace_ids)
            .param("keys", &keys)
            .param("values", &values)
            .param("event_keys", &event_keys)
            .param("event_values", &event_values)
            .execute()
            .await
            .expect("inserts spans");
    }

    /// The rows of the tenant's session `native` per table, among every table of the database
    /// that can hold one: the logs by their bodies, the links by `units`, and every other core,
    /// content, index and staging table by the session's id. With `physical`, the read
    /// sees past patches and deleted masks, as the bytes on disk are. Fails on a table it
    /// doesn't know how to read, and on a row of [`EventsHarness`]'s stream in a raw table whose
    /// records its ids place in no session, so a new table can't hold a purged session unseen.
    pub(super) async fn session_rows(
        &self,
        native: &str,
        units: &[EventId],
        physical: bool,
    ) -> BTreeMap<String, u64> {
        let client = client_on(&self.database);
        let tables: Vec<String> = client
            .query(
                "SELECT name FROM system.tables WHERE database = currentDatabase() \
                 AND engine LIKE '%MergeTree' ORDER BY name",
            )
            .fetch_all()
            .await
            .expect("lists the tables");
        let session = EventsHarness::session(native).to_string();
        let units: Vec<String> = units.iter().map(ToString::to_string).collect();
        let mut rows = BTreeMap::new();
        for table in tables {
            let core = table.strip_prefix("staging_").unwrap_or(&table);
            // [`EventsHarness`]'s ids name a session only for a log on its stream.
            let is_sessionless_raw = core != "raw_otel_logs" && core.starts_with("raw_");
            let condition = match core {
                "raw_otel_logs" => {
                    "stream = {stream:String} AND startsWith(Body, {prefix:String})".to_owned()
                }
                _ if is_sessionless_raw => "stream = {stream:String}".to_owned(),
                "core_link" => {
                    "unit IN (SELECT unhex(arrayJoin({units:Array(String)})))".to_owned()
                }
                "core_session_block" | "core_llm_call_line" | "core_session_fact"
                | "core_session_step" => "session_id = unhex({session:String})".to_owned(),
                // A slow threshold holds a day's p95, no session's row: a purge's end queues every
                // day again instead.
                "core_pipeline_range"
                | "core_people"
                | "core_monitor_run"
                | "core_slow_threshold"
                | "migrations"
                | "install" => {
                    continue;
                }
                _ => {
                    let core: CoreTable = core.parse().expect("a core table");
                    format!(
                        "{} = unhex({{session:String}})",
                        core.session_column().name()
                    )
                }
            };
            let hidden = u8::from(!physical);
            let sql = format!(
                "SELECT count() FROM {table} WHERE tenant_id = {{tenant:UUID}} AND {condition} \
                 SETTINGS apply_patch_parts = {hidden}, apply_deleted_mask = {hidden}"
            );
            let count: u64 = client
                .query(&sql)
                .param("tenant", self.tenant.to_string())
                .param("stream", EventsHarness::stream().as_str())
                .param("prefix", format!("{native}:"))
                .param("session", session.as_str())
                .param("units", &units)
                .fetch_one()
                .await
                .expect("counts");
            if is_sessionless_raw {
                assert_eq!(
                    count, 0,
                    "{table} holds records whose session this can't read"
                );
                continue;
            }
            if count > 0 {
                rows.insert(table, count);
            }
        }
        rows
    }

    /// [`Self::session_rows`] but the staging tables, whose copies of a session's rows move
    /// with each step.
    pub(super) async fn stored_session_rows(
        &self,
        native: &str,
        units: &[EventId],
    ) -> BTreeMap<String, u64> {
        let mut rows = self.session_rows(native, units, false).await;
        rows.retain(|table, _| !table.starts_with("staging_"));
        rows
    }

    /// Every table of the database any of whose rows, read past patches and deleted masks as
    /// the bytes on disk are, holds `needle`. The query names `needle` by its hex alone, so the
    /// query log never holds it.
    pub(super) async fn tables_holding(&self, needle: &str) -> Vec<String> {
        let client = client_on(&self.database);
        let tables: Vec<String> = client
            .query(
                "SELECT name FROM system.tables WHERE database = currentDatabase() \
                 AND engine LIKE '%MergeTree' ORDER BY name",
            )
            .fetch_all()
            .await
            .expect("lists the tables");
        let mut holding = Vec::new();
        for table in tables {
            let sql = format!(
                "SELECT count() FROM {table} \
                 WHERE position(formatRow('TSV', *), unhex({{needle:String}})) > 0 \
                 SETTINGS apply_patch_parts = 0, apply_deleted_mask = 0"
            );
            let count: u64 = client
                .query(&sql)
                .param("needle", hex_of(needle))
                .fetch_one()
                .await
                .expect("searches");
            if count > 0 {
                holding.push(table);
            }
        }
        holding
    }

    /// The tenant's session `native`'s units: the session and each turn its events name.
    async fn units(&self, native: &str) -> Vec<EventId> {
        let session = EventsHarness::session(native);
        let turns = self
            .stores
            .clickhouse
            .read_session_turns(
                TenantId::from_uuid(self.tenant),
                &[session],
                &[CoreTable::SessionEvent],
            )
            .await
            .expect("reads the turns")
            .remove(&session)
            .unwrap_or_default();
        std::iter::once(Unit::Session(session))
            .chain(turns.into_iter().map(|turn| Unit::Turn { session, turn }))
            .map(Unit::id)
            .collect()
    }

    /// The units of the tenant's call lines' queue entries, settled or not.
    async fn queued_call_lines(&self) -> Vec<Unit> {
        let tenant = TenantId::from_uuid(self.tenant);
        call_lines_queue(&self.stores.postgres)
            .await
            .into_iter()
            .filter(|entry| entry.tenant_id() == tenant)
            .map(|entry| entry.unit())
            .collect()
    }

    /// The units of the tenant's session steps' queue entries, settled or not.
    async fn queued_session_steps(&self) -> Vec<Unit> {
        let tenant = TenantId::from_uuid(self.tenant);
        session_steps_queue(&self.stores.postgres)
            .await
            .into_iter()
            .filter(|entry| entry.tenant_id() == tenant)
            .map(|entry| entry.unit())
            .collect()
    }

    /// Writes a stored hook step `step` of `session` running `command`, in the batch of
    /// `generation`, as the `core.session_steps` consumer would.
    async fn write_hook_step(
        &self,
        session: SessionId,
        step: EventId,
        generation: u64,
        command: &str,
    ) {
        client_on(&self.database)
            .query(
                "INSERT INTO core_session_step \
                    (tenant_id, session_id, event_id, generation, kind, command) \
                 SELECT {tenant:UUID}, toFixedString(unhex({session:String}), 16), \
                    toFixedString(unhex({step:String}), 16), {generation:UInt64}, 'hook_run', \
                    {command:String}",
            )
            .param("tenant", self.tenant.to_string())
            .param("session", session.to_string())
            .param("step", step.to_string())
            .param("generation", generation)
            .param("command", command)
            .execute()
            .await
            .expect("writes a step");
    }

    /// The link queue's entries of `linker` for the tenant's `units`, settled or not.
    async fn queued(&self, linker: &LinkerId, units: &[EventId]) -> usize {
        let tenant = TenantId::from_uuid(self.tenant);
        self.stores
            .postgres
            .due(
                linker,
                1,
                later(),
                SettleRule::Idle(Duration::ZERO),
                usize::MAX,
                100,
            )
            .await
            .expect("reads the queue")
            .into_iter()
            .filter(|entry| entry.tenant_id() == tenant && units.contains(&entry.unit().id()))
            .count()
    }
}

/// `text`'s bytes as hex.
fn hex_of(text: &str) -> String {
    text.bytes().fold(String::new(), |mut hex, b| {
        write!(hex, "{b:02x}").expect("writes to a string");
        hex
    })
}

/// A list of `{ table, row_count }` as a map.
fn table_counts(counts: &serde_json::Value) -> BTreeMap<String, u64> {
    counts
        .as_array()
        .expect("row counts")
        .iter()
        .map(|count| {
            (
                count["table"].as_str().expect("a table").to_owned(),
                count["row_count"].as_u64().expect("a count"),
            )
        })
        .collect()
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_purged_session_leaves_no_row_in_any_table_and_its_audit_counts_what_it_deleted() {
    let r = Replaying::new("purge-session").await;
    let v1: Arc<dyn Harness> = Arc::new(with_turns(1));
    let linking = link_sessions_and_turns(&r.stores).await;
    r.insert(&["a:t1.1:x", "a:t2.1:y", "a:end:done", "b:t3.1:z"])
        .await;
    // Another owner's row under the session, which a purge takes too.
    let trace: TraceId = "0af7651916cd43dd8448eb211c80319c"
        .parse()
        .expect("a valid id");
    r.write_foreign([foreign_span(&r, "a", "t1", &trace)]).await;
    r.normalize(&v1).await;
    for linker in &linking {
        linker.link(&r.stores).await;
    }
    // A replay of the session leaves its rows in staging until the next step.
    r.start_session(&v1, "a").await;
    r.replay(&runner(&v1)).await;
    for linker in &linking {
        linker.link(&r.stores).await;
    }
    // A stored call line, facts row and step, a queued link entry no pass has settled, and a
    // record past where the scan stands.
    let session = EventsHarness::session("a");
    let [call, step] = [random(), random()].map(|id| EventId::from_bytes(id.to_be_bytes()));
    r.write_call_line(session, call, 1, 1, "").await;
    r.write_session_fact_titled(session, 1, "").await;
    r.write_hook_step(session, step, 1, "").await;
    let units = r.units("a").await;
    let queue: LinkerId = "test-purge.queued".parse().expect("a valid id");
    let entry = Enqueue {
        tenant_id: TenantId::from_uuid(r.tenant),
        unit: Unit::Session(EventsHarness::session("a")),
        seen_at: at(0),
        ended: false,
    };
    r.stores
        .postgres
        .enqueue(&queue, 1, CursorPass::Live, &[entry])
        .await
        .expect("queues");
    assert_eq!(r.queued(&queue, &units).await, 1);
    r.insert(&["a:t9.1:late"]).await;
    let before = r.session_rows("a", &units, false).await;
    for table in [
        "raw_otel_logs",
        "core_session_event",
        "core_session_end",
        "core_codex_llm_call_span",
        "core_session_block",
        "core_link",
        "core_llm_call_line",
        "core_session_fact",
        "core_session_step",
        "staging_core_session_event",
    ] {
        assert!(
            before.contains_key(table),
            "{table} holds the session: {before:?}"
        );
    }
    assert_eq!(before["raw_otel_logs"], 4, "the late record too");

    // Another session's call, whose slow thresholds the purge's end queues.
    let tenant = TenantId::from_uuid(r.tenant);
    let every_day = write_a_recent_call_line(&client_on(&r.database), tenant).await;

    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "session_id": EventsHarness::session("a") }).to_string();
    let (status, _, started) = send(&api, "POST", "/api/v0/purges/sessions", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    assert_eq!(started["target"]["kind"], "session");
    assert_eq!(started["steps_total"], 1);
    assert_eq!(started["target"]["deleted"], serde_json::json!([]));
    let id = purge_id(&started);
    // The step deletes; the purge ends once the next pass has rewritten the partitions.
    let purging = runner(&v1);
    let ran = purging.pass(&r.stores).await.expect("purges");
    assert_eq!(ran, Progress::Advanced);
    let (_, _, deleted) = send(&api, "GET", &format!("/api/v0/purges/{id}"), None).await;
    assert_eq!(deleted["steps_done"], 1);
    assert!(deleted["ended_at"].is_null(), "{deleted}");
    assert!(!r.session_rows("a", &units, true).await.is_empty());
    let lag = lag_of(&r.stores, r.tenant).await;
    assert_eq!(lag["replays"][0]["id"], id.as_str(), "lag lists it: {lag}");
    r.replay(&purging).await;

    assert_eq!(
        r.session_rows("a", &units, true).await,
        BTreeMap::new(),
        "no table holds the session, on disk either"
    );
    assert_eq!(r.queued(&queue, &units).await, 0, "no queued link entry");
    assert_eq!(r.titles("b").await, ["v1:z"], "the other session stays");
    let (status, _, purge) = send(&api, "GET", &format!("/api/v0/purges/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{purge}");
    assert!(purge["ended_at"].is_string(), "{purge}");
    assert_eq!(purge["requested_by"], "local");
    assert_eq!(queued_days(&r.stores.postgres, tenant).await, every_day);
    // Staging held copies of rows the purge counts in their core tables.
    let deleted: BTreeMap<String, u64> = before
        .into_iter()
        .filter(|(table, _)| !table.starts_with("staging_"))
        .collect();
    assert_eq!(table_counts(&purge["target"]["deleted"]), deleted);
    let (_, _, page) = send(&api, "GET", "/api/v0/purges", None).await;
    assert_eq!(page["items"][0]["id"], id.as_str());
    assert_eq!(
        lag_of(&r.stores, r.tenant).await["replays"],
        serde_json::json!([])
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_from_a_page_that_rebound_its_name_is_refused() {
    let r = Replaying::new("purge-host").await;
    let api = app(&r, &[]);
    let body = serde_json::json!({ "session_id": EventsHarness::session("a") }).to_string();
    let status = |host: &'static str| {
        let request = Request::post("/api/v0/purges/sessions")
            .header(header::HOST, host)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.clone()))
            .expect("a valid request");
        let api = Arc::clone(&api);
        async move {
            router(api)
                .oneshot(request)
                .await
                .expect("the router is infallible")
                .status()
        }
    };
    assert_eq!(
        status("rebind.attacker.example:8080").await,
        StatusCode::BAD_REQUEST
    );
    // A loopback name reaches the handler, which finds no such session.
    assert_eq!(status("localhost:8080").await, StatusCode::NOT_FOUND);
}

/// [`EventsHarness`]'s session linker and [`with_turns`]' turn linker, their cursors opened
/// together, so neither's opening retires the other's.
async fn link_sessions_and_turns(stores: &Stores) -> [EventsLinking; 2] {
    let consumers = [
        Box::new(EmptyBatchLinker::sessions(
            "test-replay.events".parse().expect("a valid id"),
        )) as Box<dyn scry_pipeline::Linker>,
        Box::new(EmptyBatchLinker::turns(turn_linker_id())),
    ]
    .map(|linker| {
        Arc::new(LinkConsumer::Linker {
            linker: Arc::from(linker),
            owner: ExtId::from(&EventsHarness::kind()),
        })
    });
    let cursors = consumers
        .each_ref()
        .map(|consumer| LinkCursor::for_consumer(consumer).collect::<Vec<_>>());
    let running: Vec<CursorKey> = cursors
        .iter()
        .flatten()
        .map(|cursor| cursor.key().clone())
        .collect();
    link::prepare(stores, &consumers, &running)
        .await
        .expect("opens the cursors");
    let [sessions, turns] = consumers;
    let [session_cursors, turn_cursors] = cursors;
    [
        EventsLinking {
            consumer: sessions,
            cursors: session_cursors,
        },
        EventsLinking {
            consumer: turns,
            cursors: turn_cursors,
        },
    ]
}

/// Inserts the copies of `secret` a secret purge must mask, each record but one tagged as the
/// agent tags one: in sessions `a`, `b` and `c`, in a record that names no session, on a stream
/// no harness reads, and in spans, beside the rows a purge keeps; and in session `d`, in a record
/// no tag names it in.
async fn insert_every_copy(r: &Replaying, secret: &str) {
    // Copies the sanitizer left untagged sit beside a tagged one, and more copies in one body
    // than one masking statement can name.
    let many = format!("_{secret}").repeat(1500);
    let bodies = [
        format!("a:1:keep_{secret}_one"),
        "a:2:plain_two".to_owned(),
        format!("a:3:also_{secret}_three"),
        format!("a:4:twice_{secret}_and_{secret}"),
        format!("a:5:many{many}"),
        format!("b:1:other_{secret}"),
        "c:1:untouched".to_owned(),
        format!("-:q1:quota_{secret}"),
    ];
    let mut logs: Vec<Log> = bodies
        .iter()
        .map(|body| Log::tagged(body.clone(), secret))
        .collect();
    logs.push(Log {
        attributes: Vec::new(),
        ..Log::tagged(format!("d:1:untagged_{secret}"), secret)
    });
    // A log no harness reads, on a day of its own, so the find reads two raw partitions, and
    // one whose body is plain and whose attribute keyed `Body` holds the secret amid other text,
    // which the agent tags as it tags a body.
    let attribute = format!("key={secret};");
    logs.push(Log {
        day: "2026-01-05",
        stream: UNREAD.to_owned(),
        ..Log::tagged(format!("unread_{secret}"), secret)
    });
    logs.push(Log {
        attributes: vec![
            ("Body".to_owned(), attribute.clone()),
            tag(&attribute, TaggedField::Attribute("Body"), secret),
        ],
        ..Log::tagged("c:2:plain_body".to_owned(), secret)
    });
    r.insert_logs(&logs).await;
    // A span tagged in an attribute and in its second event, and one whose trace id the
    // exporter wrote empty, which no harness could replay.
    let input = format!("run {secret}");
    let detail = format!("{secret} leaked");
    r.insert_spans(&[
        Span {
            trace_id: "5b8efff798038103d269b633813fc60c",
            attributes: vec![
                ("tool.input".to_owned(), input.clone()),
                tag(&input, TaggedField::Attribute("tool.input"), secret),
            ],
            events: vec![
                vec![("detail".to_owned(), "nothing".to_owned())],
                vec![
                    ("detail".to_owned(), detail.clone()),
                    tag(&detail, TaggedField::Attribute("detail"), secret),
                ],
            ],
        },
        Span {
            trace_id: "",
            attributes: vec![
                ("tool.input".to_owned(), input.clone()),
                tag(&input, TaggedField::Attribute("tool.input"), secret),
            ],
            events: Vec::new(),
        },
    ])
    .await;
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_purged_secret_survives_in_no_stored_row_log_or_trace_and_the_rest_stays() {
    let r = Replaying::new("purge-secret").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    insert_every_copy(&r, &secret).await;
    r.normalize(&v1).await;
    // A replay of the session leaves its unmasked rows in staging until the next step.
    r.start_session(&v1, "a").await;
    r.replay(&runner(&v1)).await;
    let before = every_sessions_rows(&r).await;
    assert!(
        r.tables_holding(&secret).await.len() >= 5,
        "raw, core, quota and staging hold it"
    );

    // Everything scry logs and every query ClickHouse logs from here on.
    let since = clickhouse_now(&r.database).await;
    let (captured, traced) = capture_trace();

    let api = app(&r, &[&v1]);
    let request = |value: &str| serde_json::json!({ "rule": RULE, "value": value }).to_string();
    for (value, refusal) in [
        ("", StatusCode::UNPROCESSABLE_ENTITY),
        ("tok-unknown", StatusCode::NOT_FOUND),
    ] {
        let (status, _, refused) = send(
            &api,
            "POST",
            "/api/v0/purges/secrets",
            Some(&request(value)),
        )
        .await;
        assert_eq!(status, refusal, "{refused}");
    }
    // The 8 logs and 2 spans [`insert_every_copy`] tags.
    let untagged = refuse_an_untagged_secret(&r, &api, 10).await;
    let (status, _, started) = send(
        &api,
        "POST",
        "/api/v0/purges/secrets",
        Some(&request(&secret)),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    let target = &started["target"];
    assert_eq!(target["kind"], "secret");
    assert_eq!(target["rule"], RULE);
    assert_eq!(target["session_count"], 4);
    // 1,500 copies in one body, two in another, two in the first span, and one in each of the
    // other eight records.
    assert_eq!(target["masked_span_count"], 1500 + 2 + 2 + 8);
    assert_eq!(started["steps_total"], serde_json::Value::Null);
    let id = purge_id(&started);
    r.replay(&runner(&v1)).await;
    drop(traced);

    let masked = "*".repeat(secret.len());
    let mut a = vec![
        format!("v1:also_{masked}_three"),
        format!("v1:keep_{masked}_one"),
        format!("v1:many{}", format!("_{masked}").repeat(1500)),
        "v1:plain_two".to_owned(),
        format!("v1:twice_{masked}_and_{masked}"),
    ];
    a.sort();
    assert_eq!(r.titles("a").await, a);
    assert_eq!(r.titles("b").await, [format!("v1:other_{masked}")]);
    assert_eq!(r.titles("c").await, ["v1:plain_body", "v1:untouched"]);
    assert_eq!(r.titles("d").await, [format!("v1:untagged_{masked}")]);
    assert_eq!(r.accounts().await, [format!("v1:quota_{masked}")]);
    assert_attributes_masked(&r, &masked).await;
    assert_eq!(every_sessions_rows(&r).await, before, "every row stays");
    assert_eq!(
        r.tables_holding(&secret).await,
        Vec::<String>::new(),
        "no stored row holds the secret, on disk either"
    );
    assert_eq!(
        r.tables_holding(&untagged).await,
        ["raw_otel_logs"],
        "the refused value's record keeps it"
    );

    assert_no_log_holds(&r.database, since, &captured, &secret).await;

    let (_, _, purge) = send(&api, "GET", &format!("/api/v0/purges/{id}"), None).await;
    assert!(purge["ended_at"].is_string(), "{purge}");
    assert_eq!(
        purge["steps_done"], 5,
        "one step per session, and one for the records that name none"
    );
    assert_eq!(
        table_counts(&purge["target"]["masked"]),
        BTreeMap::from([
            ("raw_otel_logs".to_owned(), 9),
            ("raw_otel_traces".to_owned(), 2)
        ]),
        "the records masked"
    );
    assert!(!purge.to_string().contains(&secret));
}

/// The gate reads the traces as it reads the logs: a secret whose only tag is on a span is a
/// secret, and its untagged copy in a log is masked too.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_tagged_only_in_a_span_is_purged_with_its_untagged_copies() {
    let r = Replaying::new("purge-span-tag").await;
    let secret = fake_secret();
    r.insert_logs(&[Log {
        stream: UNREAD.to_owned(),
        attributes: Vec::new(),
        ..Log::tagged(format!("unread_{secret}"), &secret)
    }])
    .await;
    let input = format!("run {secret}");
    r.insert_spans(&[Span {
        trace_id: "5b8efff798038103d269b633813fc60c",
        attributes: vec![
            ("tool.input".to_owned(), input.clone()),
            tag(&input, TaggedField::Attribute("tool.input"), &secret),
        ],
        // An insert of spans whose events are all empty can't type the events' column.
        events: vec![vec![("detail".to_owned(), "nothing".to_owned())]],
    }])
    .await;

    let request = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, started) = send(
        &app(&r, &[]),
        "POST",
        "/api/v0/purges/secrets",
        Some(&request),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    assert_eq!(
        started["target"]["masked_span_count"], 2,
        "the span's copy and the log's"
    );
}

/// A tag on a record's resource proves the secret too. Its copies in logs and spans are masked and
/// the resource's own stays, so a purge of what is left is refused rather than started for nothing.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_tagged_only_in_a_resource_is_masked_everywhere_else() {
    let r = Replaying::new("purge-resource-tag").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    let (tag_key, tagged) = tag(&secret, TaggedField::Attribute("process.command"), &secret);
    client_on(&r.database)
        .query(
            "INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes, Body) \
             SELECT toDateTime64('2026-01-02 03:04:05', 9), \
               map('scry.tenant_id', {tenant:String}, 'scry.stream', {stream:String}, \
                 'process.command', {secret:String}, {tag_key:String}, {tagged:String}), 'plain'",
        )
        .param("tenant", r.tenant.to_string())
        .param("stream", UNREAD)
        .param("secret", &secret)
        .param("tag_key", &tag_key)
        .param("tagged", &tagged)
        .execute()
        .await
        .expect("inserts a log tagged in its resource alone");
    r.insert_logs(&[Log {
        attributes: Vec::new(),
        ..Log::tagged(format!("a:1:keep_{secret}"), &secret)
    }])
    .await;
    r.normalize(&v1).await;

    let api = app(&r, &[&v1]);
    let request = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let purge = async || send(&api, "POST", "/api/v0/purges/secrets", Some(&request)).await;
    let (status, _, started) = purge().await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    assert_eq!(started["target"]["masked_span_count"], 1, "the body's copy");
    r.replay(&runner(&v1)).await;
    let masked = "*".repeat(secret.len());
    assert_eq!(r.titles("a").await, [format!("v1:keep_{masked}")]);
    assert_eq!(r.tables_holding(&secret).await, ["raw_otel_logs"]);

    let (status, _, refused) = purge().await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");
    let detail = refused["detail"].as_str().expect("a reason");
    assert!(detail.contains("resource"), "{detail}");
}

/// Inserts a fake secret only an untagged record holds, on a stream no harness reads, and checks
/// that `api` refuses its purge, since no tag proves it a secret, from the `tagged_count` records
/// of `r` carrying a tag of the rule alone: its raw reads return those and no other record.
/// Returns the secret.
async fn refuse_an_untagged_secret(r: &Replaying, api: &Arc<App>, tagged_count: u64) -> String {
    let value = fake_secret();
    r.insert_logs(&[Log {
        stream: UNREAD.to_owned(),
        attributes: Vec::new(),
        ..Log::tagged(format!("unread_{value}"), &value)
    }])
    .await;
    let since = clickhouse_now(&r.database).await;
    let request = serde_json::json!({ "rule": RULE, "value": value }).to_string();
    let (status, _, refused) = send(api, "POST", "/api/v0/purges/secrets", Some(&request)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{refused}");
    let returned: u64 = query_log_since(
        &r.database,
        since,
        "sum(result_rows)",
        "type = 'QueryFinish' AND query_kind = 'Select' \
         AND hasAny(tables, [concat(currentDatabase(), '.raw_otel_logs'), \
           concat(currentDatabase(), '.raw_otel_traces')])",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(
        returned, tagged_count,
        "the refusal read the tagged records alone"
    );
    value
}

/// The rows of each session [`insert_every_copy`] writes, per table.
async fn every_sessions_rows(r: &Replaying) -> Vec<BTreeMap<String, u64>> {
    let mut rows = Vec::new();
    for session in ["a", "b", "c", "d"] {
        rows.push(r.stored_session_rows(session, &[]).await);
    }
    rows
}

/// Checks that each attribute [`insert_every_copy`] tagged reads with its copy of the secret as
/// `masked` and every other byte kept; a span with no second event reads it empty.
async fn assert_attributes_masked(r: &Replaying, masked: &str) {
    let client = client_on(&r.database);
    let attributes: Vec<String> = client
        .query(
            "SELECT LogAttributes['Body'] FROM raw_otel_logs \
             WHERE Body = 'c:2:plain_body'",
        )
        .fetch_all()
        .await
        .expect("reads the log");
    assert_eq!(attributes, [format!("key={masked};")]);
    let spans: Vec<(String, String)> = client
        .query(
            "SELECT SpanAttributes['tool.input'], \
               `Events.Attributes`[2]['detail'] \
             FROM raw_otel_traces WHERE stream = {stream:String} ORDER BY TraceId",
        )
        .param("stream", SPANS)
        .fetch_all()
        .await
        .expect("reads the spans");
    assert_eq!(
        spans,
        [
            (format!("run {masked}"), String::new()),
            (format!("run {masked}"), format!("{masked} leaked")),
        ]
    );
}

/// The server's trace from here on, at `TRACE` level, until the guard drops.
fn capture_trace() -> (Captured, tracing::subscriber::DefaultGuard) {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    (captured, tracing::subscriber::set_default(subscriber))
}

/// ClickHouse's clock, in microseconds since the epoch, from which [`query_log_since`] reads.
async fn clickhouse_now(database: &DatabaseName) -> i64 {
    client_on(database)
        .query("SELECT toUnixTimestamp64Micro(now64(6))")
        .fetch_one()
        .await
        .expect("reads the time")
}

/// [`query_log`] of `database`'s own queries logged at or after `since`, a [`clickhouse_now`]
/// reading, that match `filter`, with `since` bound.
async fn query_log_since(
    database: &DatabaseName,
    since: i64,
    columns: &str,
    filter: &str,
) -> clickhouse::query::Query {
    query_log(
        &client_on(database),
        OwnQueries::InDatabase(database),
        columns,
        &format!(
            "event_time_microseconds >= fromUnixTimestamp64Micro({{since:Int64}}) AND ({filter})"
        ),
    )
    .await
    .param("since", since)
}

/// Checks that neither ClickHouse's query log of `database` since `since`, a [`clickhouse_now`]
/// reading, nor the server's trace `captured` holds `secret`.
async fn assert_no_log_holds(
    database: &DatabaseName,
    since: i64,
    captured: &Captured,
    secret: &str,
) {
    let logged: u64 = query_log_since(
        database,
        since,
        "count()",
        "position(concat(query, toString(Settings)), unhex({needle:String})) > 0",
    )
    .await
    .param("needle", hex_of(secret))
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(logged, 0, "ClickHouse's query log holds the secret");
    let traces =
        String::from_utf8(captured.0.lock().expect("no writer panicked").clone()).expect("text");
    assert!(
        traces.contains("secret purge started"),
        "the trace was captured"
    );
    assert!(
        !traces.contains(secret),
        "the server's trace holds the secret"
    );
}

// A secret purge's find reads every raw block of the tenant once, however many reads its budget
// splits the blocks into.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_find_past_its_budget_reads_every_block_once_in_smaller_ranges() {
    let r = Replaying::new("purge-scan").await;
    let mut bodies = ["a:1:one", "a:2:two", "a:3:three", "a:4:four", "a:5:five"];
    for body in bodies {
        r.insert_logs(&[Log::tagged(body.to_owned(), "absent")])
            .await;
    }
    let body = |record: ScannedRecord| match record.text() {
        RecordTextView::Log { body, .. } => Some(body.to_owned()),
        RecordTextView::Span { .. } | RecordTextView::Metric { .. } => None,
    };
    let since = clickhouse_now(&r.database).await;

    // No range of two or more blocks fits a budget of 0 bytes.
    let tenant = TenantId::from_uuid(r.tenant);
    let mut kept = scan_table(
        &r.stores.clickhouse,
        RawTable::Logs,
        tenant,
        RawScan::Every,
        &body,
        0,
    )
    .await
    .expect("scans");
    kept.sort();
    bodies.sort_unstable();
    assert_eq!(kept, bodies);

    // The find halved its reads down to each block alone, so it read at least once per block.
    let reads: u64 = query_log_since(
        &r.database,
        since,
        "count()",
        "type = 'QueryFinish' AND query_kind = 'Select' \
         AND has(tables, concat(currentDatabase(), '.raw_otel_logs'))",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert!(reads >= 5, "{reads} reads");
}

// A secret purge's tag check reads its tagged records in the find's block ranges and stops at the
// first range holding one, without reading the rest.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_tag_check_past_its_budget_stops_at_the_first_range_holding_a_tagged_record() {
    let r = Replaying::new("purge-tag-stop").await;
    let secret = fake_secret();
    let bodies: Vec<String> = (1..=5).map(|n| format!("a:{n}:{secret}")).collect();
    for body in &bodies {
        r.insert_logs(&[Log::tagged(body.clone(), &secret)]).await;
    }
    let body = |record: ScannedRecord| match record.text() {
        RecordTextView::Log { body, .. } => Some(body.to_owned()),
        RecordTextView::Span { .. } | RecordTextView::Metric { .. } => None,
    };

    // No range of two or more blocks fits a budget of 0 bytes, so the first range that fits is
    // the first block alone.
    let kept = scan_table(
        &r.stores.clickhouse,
        RawTable::Logs,
        TenantId::from_uuid(r.tenant),
        RawScan::TaggedBy(RULE),
        &body,
        0,
    )
    .await
    .expect("scans");
    assert_eq!(kept, bodies[..1]);
}

// A tag check's streamed bytes don't measure what ClickHouse reads to filter its range, so after a
// range is refused the ranges after it never grow back into a refusal.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_tag_check_refused_past_its_budget_reads_the_ranges_after_it_without_a_refusal() {
    let r = Replaying::new("purge-tag-shrink").await;
    for n in 1..=8 {
        r.insert_logs(&[Log {
            day: "2026-01-02",
            stream: EventsHarness::stream().to_string(),
            body: format!("a:{n}:large"),
            attributes: vec![("detail".to_owned(), "x".repeat(4000))],
        }])
        .await;
    }
    let since = clickhouse_now(&r.database).await;

    // No range of two of the 8 blocks fits 4,000 bytes, so the first range halves to one block,
    // refused at 8, 4 and 2 blocks, and every range after it is one block, which fits.
    let kept = scan_table(
        &r.stores.clickhouse,
        RawTable::Logs,
        TenantId::from_uuid(r.tenant),
        RawScan::TaggedBy(RULE),
        &|_| Some(()),
        4000,
    )
    .await
    .expect("scans");
    assert_eq!(kept, []);
    let refusals: u64 = query_log_since(
        &r.database,
        since,
        "count()",
        "errorCodeToName(exception_code) = 'TOO_MANY_BYTES' \
         AND has(tables, concat(currentDatabase(), '.raw_otel_logs'))",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(refusals, 3);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_purge_that_fails_partway_retries_to_a_whole_purge_with_its_first_counts() {
    let r = Replaying::new("purge-retry").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "a:2:y", "a:end:done", "b:1:z"]).await;
    r.normalize(&v1).await;
    // The runner's first pass rebuilds the session index, as on a server's first start, and
    // the index rows it adds are the purge's to delete and count too.
    let failing = runner(&v1);
    r.replay(&failing).await;
    let units = r.units("a").await;
    let before = r.session_rows("a", &units, false).await;

    // A lightweight delete of a table with a projection fails, so the purge stops after
    // `core_session_end`, which comes before `core_session_event`.
    let client = client_on(&r.database);
    client
        .query("ALTER TABLE core_session_event ADD PROJECTION refuse (SELECT * ORDER BY title)")
        .execute()
        .await
        .expect("adds the projection");
    let started = r
        .stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "local",
        )
        .await
        .expect("starts the purge");
    let error = failing
        .pass(&r.stores)
        .await
        .expect_err("the purge fails at core_session_event");
    assert!(
        matches!(error, replay::ReplayError::DeleteRows(_)),
        "{error:?}"
    );
    assert_eq!(
        r.ends("a").await,
        Vec::<String>::new(),
        "deleted before the failure"
    );
    assert_eq!(r.titles("a").await, ["v1:x", "v1:y"], "left for the retry");
    let lag = lag_of(&r.stores, r.tenant).await;
    assert_eq!(lag["replays"][0]["trigger"], "purge_session");
    assert_eq!(lag["replays"][0]["stall"]["kind"], "failing");

    // A record of the session lands in another day's raw partition before the retry.
    r.insert_logs(&[Log {
        day: "2026-01-09",
        ..Log::tagged("a:3:late".to_owned(), "no secret")
    }])
    .await;
    client
        .query("ALTER TABLE core_session_event DROP PROJECTION refuse")
        .execute()
        .await
        .expect("drops the projection");
    r.replay(&failing).await;
    assert_eq!(r.session_rows("a", &units, true).await, BTreeMap::new());
    assert_eq!(r.titles("b").await, ["v1:z"]);
    let purge = r
        .stores
        .postgres
        .read_purge(TenantId::from_uuid(r.tenant), started.key)
        .await
        .expect("reads")
        .expect("the purge");
    assert!(purge.ended_at.is_some());
    let scry_store::server::purge::PurgeTarget::Session { deleted, .. } = purge.target else {
        panic!("a session purge: {:?}", purge.target);
    };
    let deleted: BTreeMap<String, u64> = deleted
        .into_iter()
        .map(|count| (count.table.to_string(), count.row_count))
        .collect();
    assert_eq!(deleted, before);
}

/// Deletes one session's log in an unmerged part, leaving its purge's rewrite for the next pass.
async fn delete_log(r: &Replaying, harness: &Arc<dyn Harness>, secret: &str, native: &str) {
    client_on(&r.database)
        .query("SYSTEM STOP TTL MERGES raw_otel_logs")
        .execute()
        .await
        .expect("keeps the old test day from merging before the purge");
    r.insert_tagged(
        &[
            "a:1:first".to_owned(),
            format!("b:1:{secret}"),
            format!("c:1:{}", "k".repeat(secret.len())),
        ],
        secret,
    )
    .await;
    r.normalize(harness).await;
    r.stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session(native),
            "local",
        )
        .await
        .expect("starts the purge");
    let progress = runner(harness).pass(&r.stores).await.expect("deletes");
    assert_eq!(progress, Progress::Advanced);
}

/// Applies `rewrite` to the logs' day as a mutation and waits for it.
async fn mutate_logs(r: &Replaying, rewrite: &str) {
    client_on(&r.database)
        .query(&format!(
            "ALTER TABLE raw_otel_logs {rewrite} IN PARTITION ID '20260102'"
        ))
        .with_setting("mutations_sync", "1")
        .execute()
        .await
        .expect("rewrites the day");
}

/// Every log on disk, including deleted rows and unmasked text under patches.
async fn physical_logs(r: &Replaying) -> Vec<(u64, u64, String)> {
    client_on(&r.database)
        .query(
            "SELECT _block_number, _block_offset, Body FROM raw_otel_logs \
             WHERE tenant_id = {tenant:UUID} ORDER BY _block_number, _block_offset \
             SETTINGS apply_patch_parts = 0, apply_deleted_mask = 0",
        )
        .param("tenant", r.tenant.to_string())
        .fetch_all()
        .await
        .expect("reads every log")
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_keeps_the_raw_position_of_each_surviving_log() {
    let r = Replaying::new("purge-positions").await;
    let v1 = events_harness(1);
    delete_log(&r, &v1, &fake_secret(), "a").await;
    let before = physical_logs(&r).await;
    assert_eq!(before.len(), 3);
    assert_eq!(before[0].2, "a:1:first");
    r.replay(&runner(&v1)).await;
    assert_eq!(physical_logs(&r).await, before[1..]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_removing_only_the_last_log_needs_no_partition_merge() {
    let r = Replaying::new("purge-last").await;
    let v1 = events_harness(1);
    delete_log(&r, &v1, &fake_secret(), "c").await;
    let before = physical_logs(&r).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(physical_logs(&r).await, before[..2]);
    let level: u32 = client_on(&r.database)
        .query(
            "SELECT level FROM system.parts WHERE database = currentDatabase() AND active \
             AND table = 'raw_otel_logs' AND partition_id = '20260102'",
        )
        .fetch_one()
        .await
        .expect("reads the surviving part");
    assert_eq!(level, 0, "a mutation removes the last row without a merge");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_restart_cancels_a_pending_rewrite_that_would_move_raw_positions() {
    let r = Replaying::new("purge-restart-positions").await;
    let v1 = events_harness(1);
    delete_log(&r, &v1, &fake_secret(), "a").await;
    let before = physical_logs(&r).await;
    mutate_logs(&r, "APPLY PATCHES").await;
    let tables = ["raw_otel_logs"];
    super::compaction::set_merges(&r, "STOP", &tables).await;
    client_on(&r.database)
        .query("ALTER TABLE raw_otel_logs APPLY DELETED MASK IN PARTITION ID '20260102'")
        .execute()
        .await
        .expect("leaves the old rewrite pending");
    let pending =
        || super::compaction::mutation_count(&r, "table = 'raw_otel_logs' AND NOT is_done");
    let start = async || {
        let harnesses = std::slice::from_ref(&v1);
        let started = crate::start_scans(&r.stores, harnesses, &[]);
        tokio::time::timeout(Duration::from_secs(60), started)
            .await
            .expect("a running server's pass doesn't hold up a start")
            .expect("prepares the scans");
    };
    let held = r.stores.postgres.lock_replay_pass().await.expect("holds");
    start().await;
    assert_eq!(pending().await, 1, "the running server waits for it");
    held.release().await.expect("releases");
    start().await;
    assert_eq!(pending().await, 0);
    super::compaction::set_merges(&r, "START", &tables).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(physical_logs(&r).await, before[1..]);
}

// A purge ends with its rows masked when the disk has no room to merge their day.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_without_a_run_removes_the_masked_logs_an_ended_purge_left() {
    let r = Replaying::new("purge-left-masked").await;
    let v1 = events_harness(1);
    delete_log(&r, &v1, &fake_secret(), "a").await;
    let before = physical_logs(&r).await;
    mutate_logs(&r, "APPLY PATCHES").await;
    let postgres = &r.stores.postgres;
    let [purge] = &*postgres.read_unrewritten_purges().await.expect("reads") else {
        panic!("one purge");
    };
    postgres.end_purge(purge.replay).await.expect("ends");
    assert_eq!(physical_logs(&r).await, before);

    r.replay(&runner(&v1)).await;
    assert_eq!(physical_logs(&r).await, before[1..]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_update_replays_every_stream_once_where_a_purge_moved_logs() {
    let migration = include_str!(
        "../../../store/migrations/postgres/20270102142354_replay_moved_raw_references.sql"
    );
    let r = Replaying::new("purge-moved-references").await;
    let v1 = events_harness(1);
    r.start(&v1).await;
    r.replay(&runner(&v1)).await;
    let update = async || {
        execute_as_owner(&r.stores.postgres, migration).await;
        r.start_owners(std::slice::from_ref(&v1), &[]).await.len()
    };
    assert_eq!(update().await, 0, "no purge moved a log");

    delete_log(&r, &v1, &fake_secret(), "a").await;
    mutate_logs(&r, "APPLY PATCHES").await;
    mutate_logs(&r, "APPLY DELETED MASK").await;
    r.replay(&runner(&v1)).await;
    // The events whose reference names their own log.
    let referenced = async || -> Vec<String> {
        client_on(&r.database)
            .query(
                "SELECT assumeNotNull(e.title) AS title FROM core_session_event AS e \
                 JOIN raw_otel_logs AS l \
                   ON l._block_number = e.raw_ref.block AND l._block_offset = e.raw_ref.offset \
                 WHERE endsWith(l.Body, splitByChar(':', assumeNotNull(e.title))[-1]) ORDER BY title",
            )
            .fetch_all()
            .await
            .expect("follows the references")
    };
    let mut titles = [r.titles("b").await, r.titles("c").await].concat();
    titles.sort();
    assert_eq!(titles.len(), 2);
    assert_eq!(referenced().await, Vec::<String>::new());

    assert_eq!(update().await, 1);
    r.replay(&runner(&v1)).await;
    assert_eq!(referenced().await, titles);
    assert_eq!(r.start_owners(std::slice::from_ref(&v1), &[]).await, []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_masks_only_the_log_it_found_before_a_rewrite() {
    let r = Replaying::new("purge-before-rewrite").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    delete_log(&r, &v1, &secret, "a").await;
    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);

    // The next pass rewrites the session purge's partition before it masks the saved matches.
    r.replay(&runner(&v1)).await;
    let logs = physical_logs(&r).await;
    assert_eq!(logs.len(), 2);
    assert_eq!(logs[0].2, format!("b:1:{}", "*".repeat(secret.len())));
    assert_eq!(logs[1].2, format!("c:1:{}", "k".repeat(secret.len())));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_waits_for_a_pending_rewrite_before_masking_raw() {
    let r = Replaying::new("purge-before-mask").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    let log = format!("a:1:{secret}");
    r.insert_tagged(std::slice::from_ref(&log), &secret).await;
    r.normalize(&v1).await;
    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let client = client_on(&r.database);
    let tables = ["raw_otel_logs"];
    super::compaction::set_merges(&r, "STOP", &tables).await;
    client
        .query("ALTER TABLE raw_otel_logs APPLY DELETED MASK IN PARTITION ID '20260102'")
        .execute()
        .await
        .expect("submits the rewrite");
    let runner = runner(&v1);
    let mut pass = std::pin::pin!(runner.pass(&r.stores));
    let passed = tokio::time::timeout(Duration::from_secs(1), &mut pass).await;
    assert!(passed.is_err(), "the purge waits: {passed:?}");
    let read = async || {
        client
            .query("SELECT Body FROM raw_otel_logs WHERE tenant_id = {tenant:UUID}")
            .param("tenant", r.tenant.to_string())
            .fetch_one::<String>()
            .await
            .expect("reads the log")
    };
    assert_eq!(read().await, log);
    super::compaction::set_merges(&r, "START", &tables).await;
    pass.await.expect("masks raw");
    assert!(!read().await.contains(&secret));
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_that_fails_partway_retries_until_no_row_holds_the_secret() {
    let r = Replaying::new("purge-secret-retry").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    r.insert_tagged(
        &[format!("a:1:keep_{secret}"), "a:2:plain".to_owned()],
        &secret,
    )
    .await;
    r.normalize(&v1).await;

    // The session's swap refuses its masked row, after raw is masked and the old rows deleted.
    let masked = format!("v1:keep_{}", "*".repeat(secret.len()));
    let client = client_on(&r.database);
    client
        .query(&format!(
            "ALTER TABLE core_session_event ADD CONSTRAINT refuse CHECK title != '{masked}'"
        ))
        .execute()
        .await
        .expect("adds the constraint");
    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let failing = runner(&v1);
    loop {
        match failing.pass(&r.stores).await {
            Ok(Progress::Advanced) => {}
            Ok(Progress::Idle | Progress::Behind(_)) => panic!("the swap fails"),
            Err(error) => {
                assert!(matches!(error, replay::ReplayError::Swap(_)), "{error:?}");
                break;
            }
        }
    }
    // Raw is masked and the old row is gone from reads; the bytes of both stay in their parts
    // until the purge's last step is done and its partitions are rewritten.
    assert_eq!(
        r.tables_holding(&secret).await,
        ["core_session_event", "raw_otel_logs"]
    );
    assert_eq!(
        r.titles("a").await,
        Vec::<String>::new(),
        "missing until retried"
    );

    client
        .query("ALTER TABLE core_session_event DROP CONSTRAINT refuse")
        .execute()
        .await
        .expect("drops the constraint");
    r.replay(&failing).await;
    assert_eq!(r.titles("a").await, [masked, "v1:plain".to_owned()]);
    assert_eq!(r.tables_holding(&secret).await, Vec::<String>::new());
}

// A secret purge lists a replay step of each connector whose normalizers read a masked record, so
// a secret in a connector's row, as in a T3 Code thread title, is in no stored row once the purge
// ends, and the row and its session's stored facts come back with the secret masked.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_rederives_the_rows_of_a_connectors_masked_record() {
    let r = Replaying::new("purge-secret-connector").await;
    let tenant = TenantId::from_uuid(r.tenant);
    let harness = events_harness(1);
    let secret = fake_secret();
    let session = EventsHarness::session("a");
    let origin = RowOrigin {
        tenant_id: tenant,
        harness: EventsHarness::kind(),
        ts: later(),
    };
    r.write_foreign([origin.session(session, None)]).await;
    // Masking hides a tagged secret in a title, so the connector's copy is one the sanitizer left
    // untagged, beside a tagged one elsewhere.
    r.insert_logs(&[
        Log {
            stream: EventsConnector::stream().to_string(),
            attributes: Vec::new(),
            ..Log::tagged(format!("a:9:title_{secret}"), &secret)
        },
        Log::tagged(format!("b:1:tagged_{secret}"), &secret),
    ])
    .await;
    r.normalize_connector(&EventsConnector::new(1)).await;
    assert_eq!(r.titles("a").await, [format!("v1:title_{secret}")]);
    // The connector's title reaches the session's stored facts, which hold the secret too.
    store_session_facts_on(&r.stores, tenant, &[&session.to_string()]).await;
    assert!(
        r.tables_holding(&secret)
            .await
            .contains(&"core_session_fact".to_owned()),
        "the facts row holds the secret"
    );

    let mut api = Arc::into_inner(app(&r, &[&harness])).expect("the only reference");
    api.connectors = [Box::new(EventsConnector::new(1)) as Box<dyn Connector>].into();
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(
        &Arc::new(api),
        "POST",
        "/api/v0/purges/secrets",
        Some(&body),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let runner = Runner::new(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(1))],
        &replay_config(),
    );
    r.replay(&runner).await;

    let masked = format!("v1:title_{}", "*".repeat(secret.len()));
    assert_eq!(r.titles("a").await, std::slice::from_ref(&masked));
    assert_eq!(r.tables_holding(&secret).await, Vec::<String>::new());
    settle_facts_after_inputs(
        &r.stores,
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(1))],
    )
    .await;
    assert_eq!(
        r.read_stored_titles(tenant).await.get(&session),
        Some(&masked),
        "the facts row is stored again with the secret masked"
    );
    assert_eq!(r.tables_holding(&secret).await, Vec::<String>::new());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_rewrites_the_partitions_of_the_rows_its_swap_deleted() {
    let r = Replaying::new("purge-secret-gone").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    // Version 2 stops writing the session's one row, so its replay writes nothing in the month
    // the old row holding the secret sits in.
    r.insert_tagged(&[format!("g:1:gone_{secret}")], &secret)
        .await;
    r.normalize(&v1).await;
    assert_eq!(r.titles("g").await, [format!("v1:gone_{secret}")]);

    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let v2 = events_harness(2);
    r.start(&v2).await;
    replay_uncompacted(&r, &runner(&v2)).await;

    assert_eq!(r.titles("g").await, Vec::<String>::new());
    assert_eq!(
        r.tables_holding(&secret).await,
        Vec::<String>::new(),
        "the deleted row's bytes are rewritten"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_leaves_no_stored_call_line_of_its_session_on_disk() {
    let r = Replaying::new("purge-secret-lines").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    r.insert_tagged(&[format!("a:1:keep_{secret}")], &secret)
        .await;
    r.normalize(&v1).await;
    // Two batches of the session's lines, as two settles stored them: the newer replaces the
    // older's first line and drops its second, so no merge would ever replace that one.
    let session = EventsHarness::session("a");
    let call = EventId::from_bytes(random().to_be_bytes());
    for (generation, line) in [(1, 1), (1, 2), (2, 1)] {
        r.write_call_line(session, call, line, generation, &secret)
            .await;
    }

    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    r.replay(&runner(&v1)).await;
    assert_eq!(
        r.tables_holding(&secret).await,
        Vec::<String>::new(),
        "no stored line holds the secret, on disk either"
    );

    // The step queued the session for its harness's session linker, whose batch queues the
    // session's call lines, for the consumer to store again from its masked rows.
    for linker in v1.linkers() {
        Arc::new(LinkConsumer::Linker {
            linker: Arc::from(linker),
            owner: ExtId::from(&EventsHarness::kind()),
        })
        .settle(&r.stores, &settle_at_once())
        .await
        .expect("settles");
    }
    assert_eq!(r.queued_call_lines().await, [Unit::Session(session)]);
}

// A hook's command can hold a secret, and a session's stored steps keep an older batch's rows on
// disk until a merge: a secret purge deletes the session's stored steps, so neither batch keeps
// the secret, and queues the session's steps to be stored again from its masked rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_leaves_no_stored_step_of_its_session_on_disk() {
    let r = Replaying::new("purge-secret-steps").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    r.insert_tagged(&[format!("a:1:keep_{secret}")], &secret)
        .await;
    r.normalize(&v1).await;
    // Two batches of the session's steps: the newer rewrites the older's first step and drops
    // its second, so no merge would ever replace that one.
    let session = EventsHarness::session("a");
    let (kept, dropped) = (
        EventId::from_bytes(random().to_be_bytes()),
        EventId::from_bytes(random().to_be_bytes()),
    );
    for (step, generation) in [(kept, 1), (dropped, 1), (kept, 2)] {
        r.write_hook_step(session, step, generation, &format!("deploy {secret}"))
            .await;
    }

    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    r.replay(&runner(&v1)).await;
    assert_eq!(
        r.tables_holding(&secret).await,
        Vec::<String>::new(),
        "no stored step holds the secret, on disk either"
    );

    // The step queued the session for its harness's session linker, whose batch queues the
    // session's steps, for the consumer to store again from its masked rows.
    for linker in v1.linkers() {
        Arc::new(LinkConsumer::Linker {
            linker: Arc::from(linker),
            owner: ExtId::from(&EventsHarness::kind()),
        })
        .settle(&r.stores, &settle_at_once())
        .await
        .expect("settles");
    }
    assert_eq!(r.queued_session_steps().await, [Unit::Session(session)]);
}

// A session's stored facts copy its title, which can hold the secret: a secret purge leaves no
// version of the row on disk, and the session's linker batch queues it to be stored again.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_leaves_no_stored_facts_row_of_its_session_on_disk() {
    let r = Replaying::new("purge-secret-facts").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    r.insert_tagged(&[format!("a:1:keep_{secret}")], &secret)
        .await;
    r.normalize(&v1).await;
    // Two versions of the session's row, as two settles stored them before a merge.
    let session = EventsHarness::session("a");
    for generation in [1, 2] {
        r.write_session_fact_titled(session, generation, &format!("Fix {secret}"))
            .await;
    }

    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    r.replay(&runner(&v1)).await;
    assert_eq!(
        r.tables_holding(&secret).await,
        Vec::<String>::new(),
        "no stored facts row holds the secret, on disk either"
    );

    for linker in v1.linkers() {
        Arc::new(LinkConsumer::Linker {
            linker: Arc::from(linker),
            owner: ExtId::from(&EventsHarness::kind()),
        })
        .settle(&r.stores, &settle_at_once())
        .await
        .expect("settles");
    }
    let tenant = TenantId::from_uuid(r.tenant);
    let queued: Vec<Unit> = super::session_facts_queue(&r.stores.postgres)
        .await
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.unit())
        .collect();
    assert_eq!(queued, [Unit::Session(session)]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn one_secret_in_a_shared_reply_replays_both_sessions() {
    let r = Replaying::new("purge-shared-copy").await;
    let harness: Arc<dyn Harness> = Arc::new(scry_harness_claude_code::ClaudeCode::default());
    let secret = fake_secret();
    let reply = super::copies::reply("fork", Some("original")).replace("claude-opus-5-5", &secret);
    r.insert_logs(&[Log {
        stream: "claude-code.transcript".to_owned(),
        ..Log::tagged(reply, &secret)
    }])
    .await;
    r.normalize(&harness).await;
    let api = app(&r, &[&harness]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, started) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    assert_eq!(started["target"]["session_count"], 2);
    r.replay(&runner(&harness)).await;
    assert_eq!(r.tables_holding(&secret).await, Vec::<String>::new());
}

// A secret in two sessions replays them in one batch, which deletes the stored call lines of each.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_of_a_batch_leaves_no_stored_call_line_of_any_of_its_sessions_on_disk() {
    let r = Replaying::new("purge-secret-batch").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    r.insert_tagged(
        &[format!("a:1:keep_{secret}"), format!("c:1:keep_{secret}")],
        &secret,
    )
    .await;
    r.normalize(&v1).await;
    let sessions = [EventsHarness::session("a"), EventsHarness::session("c")];
    for session in sessions {
        let call = EventId::from_bytes(random().to_be_bytes());
        r.write_call_line(session, call, 1, 1, &secret).await;
    }

    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    r.replay(&runner(&v1)).await;
    assert_eq!(
        r.tables_holding(&secret).await,
        Vec::<String>::new(),
        "no stored line of either session holds the secret, on disk either"
    );

    for linker in v1.linkers() {
        Arc::new(LinkConsumer::Linker {
            linker: Arc::from(linker),
            owner: ExtId::from(&EventsHarness::kind()),
        })
        .settle(&r.stores, &settle_at_once())
        .await
        .expect("settles");
    }
    let mut queued = r.queued_call_lines().await;
    queued.sort();
    let mut expected = sessions.map(Unit::Session);
    expected.sort();
    assert_eq!(queued, expected);

    // The batch deletes its sessions' stored call lines in one statement, not one per session.
    let deletes: u64 = query_log(
        &client_on(&r.database),
        OwnQueries::InDatabase(&r.database),
        "count()",
        "type = 'QueryFinish' AND query_kind = 'Delete' \
         AND startsWith(query, 'DELETE FROM core_llm_call_line ')",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(deletes, 1);
}

// A Claude Code call and its OTel facet share an `event_id` but can sit in two sessions, and the
// call's session's stored lines read the facet: a secret purge of the facet's session deletes
// those lines too, and queues the call's session to be stored again.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_leaves_no_stored_call_line_of_a_session_sharing_a_call_on_disk() {
    let r = Replaying::new("purge-secret-shared").await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    r.insert_tagged(&[format!("a:1:keep_{secret}")], &secret)
        .await;
    r.normalize(&v1).await;
    // The facet sits in the secret's session and its call in another, whose line of the call
    // holds what it read from the facet.
    let (facet_session, call_session) = (EventsHarness::session("a"), EventsHarness::session("b"));
    let call = EventId::from_bytes(random().to_be_bytes());
    for (table, session) in [
        ("core_llm_call_otel", facet_session),
        ("core_llm_call", call_session),
    ] {
        client_on(&r.database)
            .query(&format!(
                "INSERT INTO {table} (tenant_id, event_id, ts, stream, session_id) \
                 SELECT {{tenant:UUID}}, toFixedString(unhex({{call:String}}), 16), now64(9), \
                    'test-purge.calls', toFixedString(unhex({{session:String}}), 16)"
            ))
            .param("tenant", r.tenant.to_string())
            .param("call", call.to_string())
            .param("session", session.to_string())
            .execute()
            .await
            .expect("writes the call's half");
    }
    r.write_call_line(call_session, call, 1, 1, &secret).await;

    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    r.replay(&runner(&v1)).await;

    assert_eq!(
        r.tables_holding(&secret).await,
        Vec::<String>::new(),
        "no stored line of the call's session holds the secret, on disk either"
    );
    assert_eq!(r.queued_call_lines().await, [Unit::Session(call_session)]);
}

/// Runs `runner`'s passes until one is idle, as [`Replaying::replay`] does, marking each run but a
/// purge's compacted once it ends, so only a purge's own rewrite removes the bytes deletes left.
async fn replay_uncompacted(r: &Replaying, runner: &Runner) {
    let postgres = &r.stores.postgres;
    while runner.pass(&r.stores).await.expect("replays") == Progress::Advanced {
        let ended = postgres
            .read_uncompacted_replays()
            .await
            .expect("reads the runs");
        postgres
            .mark_replays_compacted(&ended)
            .await
            .expect("marks the runs compacted");
    }
}

/// A session `g` whose one row, holding `secret`, a version 2 replay deleted before any purge:
/// the row is gone from reads and its bytes stay in its part, since the replay's passes run with
/// [`replay_uncompacted`], so only a purge's rewrite removes them. Returns version 2.
async fn replayed_away(r: &Replaying, secret: &str) -> Arc<dyn Harness> {
    let v1 = events_harness(1);
    r.insert_tagged(&[format!("g:1:gone_{secret}")], secret)
        .await;
    r.normalize(&v1).await;
    let v2 = events_harness(2);
    r.start(&v2).await;
    replay_uncompacted(r, &runner(&v2)).await;
    assert_eq!(r.titles("g").await, Vec::<String>::new());
    assert_eq!(
        r.tables_holding(secret).await,
        ["core_session_event", "raw_otel_logs"]
    );
    v2
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_rewrites_the_partitions_of_rows_an_earlier_replay_deleted() {
    let r = Replaying::new("purge-secret-hidden").await;
    let secret = fake_secret();
    let v2 = replayed_away(&r, &secret).await;

    let api = app(&r, &[&v2]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, started) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    r.replay(&runner(&v2)).await;

    let id = purge_id(&started);
    let (_, _, purge) = send(&api, "GET", &format!("/api/v0/purges/{id}"), None).await;
    assert!(purge["ended_at"].is_string(), "{purge}");
    assert_eq!(
        r.tables_holding(&secret).await,
        Vec::<String>::new(),
        "the hidden row's bytes are rewritten"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_purge_rewrites_the_partitions_of_rows_an_earlier_replay_deleted() {
    let r = Replaying::new("purge-session-hidden").await;
    let secret = fake_secret();
    let v2 = replayed_away(&r, &secret).await;

    let api = app(&r, &[&v2]);
    let body = serde_json::json!({ "session_id": EventsHarness::session("g") }).to_string();
    let (status, _, started) = send(&api, "POST", "/api/v0/purges/sessions", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    r.replay(&runner(&v2)).await;

    let id = purge_id(&started);
    let (_, _, purge) = send(&api, "GET", &format!("/api/v0/purges/{id}"), None).await;
    assert!(purge["ended_at"].is_string(), "{purge}");
    assert_eq!(
        r.tables_holding(&secret).await,
        Vec::<String>::new(),
        "the hidden row's bytes are rewritten"
    );
    assert_eq!(r.session_rows("g", &[], true).await, BTreeMap::new());
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_purge_runs_while_clickhouse_lacks_the_disk_headroom_a_replay_waits_for() {
    let r = Replaying::new("purge-low-disk").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.normalize(&v1).await;
    let v2 = events_harness(2);
    r.start(&v2).await;
    let api = app(&r, &[&v2]);
    let body = serde_json::json!({ "session_id": EventsHarness::session("a") }).to_string();
    let (status, _, started) = send(&api, "POST", "/api/v0/purges/sessions", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");

    // No disk has this much free, so the replay waits and the purge alone runs.
    let short = Runner::new(
        &[Arc::clone(&v2)],
        &[],
        &ServerConfig {
            replay_disk_headroom_mib: u64::MAX,
            ..replay_config()
        },
    );
    assert_eq!(
        short.pass(&r.stores).await.expect("purges"),
        Progress::Advanced
    );
    assert_eq!(short.pass(&r.stores).await.expect("passes"), Progress::Idle);

    let id = purge_id(&started);
    let (_, _, purge) = send(&api, "GET", &format!("/api/v0/purges/{id}"), None).await;
    assert!(purge["ended_at"].is_string(), "{purge}");
    assert_eq!(purge["stall"], serde_json::Value::Null, "{purge}");
    assert_eq!(r.titles("a").await, Vec::<String>::new());
    assert_eq!(r.titles("b").await, ["v1:z"], "the replay waits");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_purge_waits_for_the_saved_plan_of_a_live_pass_to_finish() {
    let r = Replaying::new("purge-plan").await;
    let v1 = events_harness(1);
    // Each row is about 450 kB, so a chunk holds two.
    r.insert(&[
        &format!("s:1:{}", large("s1")),
        &format!("b:1:{}", large("b1")),
        &format!("b:2:{}", large("b2")),
        &format!("b:3:{}", large("b3")),
    ])
    .await;
    // The live pass lands its first chunk, `s1` and `b1`, and fails, keeping its plan.
    r.fail_after_one_chunk(&v1, &BTreeSet::new()).await;

    let started = r
        .stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("s"),
            "local",
        )
        .await
        .expect("starts the purge");
    r.replay(&runner(&v1)).await;
    let purge = r
        .stores
        .postgres
        .read_purge(TenantId::from_uuid(r.tenant), started.key)
        .await
        .expect("reads")
        .expect("the purge");
    assert_eq!(purge.steps_done, 0, "the purge waits");
    assert_eq!(
        r.stores
            .postgres
            .read_replaying_sessions(&EventsHarness::kind())
            .await
            .expect("reads"),
        BTreeSet::from([(TenantId::from_uuid(r.tenant), EventsHarness::session("s"))]),
        "the session stays marked"
    );
    let stall = purge.stall.expect("a waiting stall");
    assert!(
        stall
            .reason
            .contains("the scan test-replay/scan raw_otel_logs live"),
        "{}",
        stall.reason
    );

    // The live pass reruns its plan over the same records, then the purge goes on.
    r.normalize(&v1).await;
    r.replay(&runner(&v1)).await;
    assert_eq!(
        title_prefixes(r.titles("b").await),
        ["v1:b1", "v1:b2", "v1:b3"]
    );
    assert_eq!(r.session_rows("s", &[], true).await, BTreeMap::new());
}

// A session purge deletes connector rows too, so it holds every connector's scan and waits out a
// connector pass's saved plan, whatever sessions its rows name, and its stall names that cursor.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_purge_waits_for_the_saved_plan_of_a_connectors_live_pass_to_finish() {
    let r = Replaying::new("purge-connector-plan").await;
    let v1 = events_harness(1);
    let connector = EventsConnector::new(1);
    r.insert(&["s:1:x", "b:1:z"]).await;
    r.normalize(&v1).await;
    // The connector's live pass lands its rows and fails, keeping its plan.
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "b:9:conn")])
        .await;
    r.fail_connector_after_one_chunk(&connector).await;

    let tenant = TenantId::from_uuid(r.tenant);
    let started = r
        .stores
        .postgres
        .start_session_purge(
            tenant,
            &EventsHarness::kind(),
            EventsHarness::session("s"),
            "local",
        )
        .await
        .expect("starts the purge");
    let runner = Runner::new(
        &[Arc::clone(&v1)],
        &[Box::new(EventsConnector::new(1))],
        &replay_config(),
    );
    r.replay(&runner).await;
    let purge = r
        .stores
        .postgres
        .read_purge(tenant, started.key)
        .await
        .expect("reads")
        .expect("the purge");
    assert_eq!(purge.steps_done, 0, "the purge waits");
    let stall = purge.stall.expect("a waiting stall");
    assert!(
        stall
            .reason
            .contains("the scan test-connector/scan raw_otel_logs live"),
        "{}",
        stall.reason
    );
    assert_eq!(r.titles("s").await, ["v1:x"], "nothing is deleted yet");

    // The connector's pass reruns its plan, then the purge goes on.
    r.normalize_connector(&connector).await;
    r.replay(&runner).await;
    let purge = r
        .stores
        .postgres
        .read_purge(tenant, started.key)
        .await
        .expect("reads")
        .expect("the purge");
    assert_eq!(purge.steps_done, 1, "the purge ran");
    assert_eq!(r.session_rows("s", &[], true).await, BTreeMap::new());
    assert_eq!(r.titles("b").await, ["v1:conn", "v1:z"]);
}

// The purge runs on its own task while the test holds a scan pass's cursor.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn a_session_purge_waits_for_a_scan_pass_and_leaves_no_index_row() {
    let r = Arc::new(Replaying::new("purge-index").await);
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.normalize(&v1).await;
    r.insert(&["a:2:y"]).await;

    // A scan pass reading the new record holds its cursor, and indexes the record as it does.
    let key = LiveCursorKey::scan(ExtId::from(&EventsHarness::kind()), RawTable::Logs);
    let PassRead { plan, records } = read_pass(
        &r.stores,
        &r.heads,
        &key,
        RawTable::Logs,
        &[EventsHarness::stream()],
        &PassBlocks::new(blocks(8)),
    )
    .await
    .expect("reads")
    .expect("a range to index");
    let rows = session_blocks(&*v1, RawTable::Logs, &records);

    r.stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "local",
        )
        .await
        .expect("starts the purge");
    let (purging, harness) = (Arc::clone(&r), Arc::clone(&v1));
    let mut purge = tokio::spawn(async move { runner(&harness).pass(&purging.stores).await });
    assert!(
        tokio::time::timeout(Duration::from_secs(5), &mut purge)
            .await
            .is_err(),
        "the purge waits for the scan pass"
    );

    r.stores
        .clickhouse
        .insert_session_blocks(&rows, &plan)
        .await
        .expect("indexes");
    plan.finish()
        .await
        .expect("finishes")
        .release()
        .await
        .expect("releases");
    assert_eq!(
        purge.await.expect("the purge runs").expect("purges"),
        Progress::Advanced
    );
    r.replay(&runner(&v1)).await;
    assert_eq!(r.session_rows("a", &[], true).await, BTreeMap::new());
    assert_eq!(r.titles("b").await, ["v1:z"]);
}

// The purge runs on its own task, so a reader can watch it, and the test can hold its map.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn a_reader_sees_a_secrets_session_whole_and_missing_only_during_its_swap() {
    let r = Arc::new(Replaying::new("purge-read").await);
    let v1 = with_turns(1);
    let park = Arc::clone(&v1.map_park);
    let v1: Arc<dyn Harness> = Arc::new(v1);
    let secret = fake_secret();
    // Several blocks, so the step stages over several reads.
    for block in 0..4 {
        let bodies: Vec<String> = (block * 10..block * 10 + 10)
            .map(|n| format!("a:{n:02}:{n:02}_{secret}"))
            .collect();
        r.insert_tagged(&bodies, &secret).await;
    }
    r.normalize(&v1).await;
    let old: Vec<String> = (0..40).map(|n| format!("v1:{n:02}_{secret}")).collect();
    let masked = "*".repeat(secret.len());
    let new: Vec<String> = (0..40).map(|n| format!("v1:{n:02}_{masked}")).collect();
    assert_eq!(r.titles("a").await, old);

    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);

    // The pass masks raw, lists the session's step and stages it, and parks there.
    let (parked, release) = park.arm();
    let (purging, harness) = (Arc::clone(&r), Arc::clone(&v1));
    let pass = tokio::spawn(async move { runner(&harness).pass(&purging.stores).await });
    parked.await.expect("the replay maps");
    assert_eq!(
        r.titles("a").await,
        old,
        "the old rows stay while it stages"
    );

    let reading = CancellationToken::new();
    let (latest, mut observed) = watch::channel(Vec::new());
    let reader = tokio::spawn(read_until(Arc::clone(&r), "a", latest, reading.clone()));
    observed
        .wait_for(|titles| *titles == old)
        .await
        .expect("the reader reads the old session");
    release.send(()).expect("the map waits");
    assert_eq!(
        pass.await.expect("the pass runs").expect("replays"),
        Progress::Advanced
    );
    tokio::time::timeout(
        Duration::from_secs(10),
        observed.wait_for(|titles| *titles == new),
    )
    .await
    .expect("the reader reads the masked session within the deadline")
    .expect("the reader runs");
    reading.cancel();
    let seen = reader.await.expect("the reader runs");
    assert_missing_only_during_swap(&r.database, &seen, &old, &new).await;
}

// A replay of a session that keeps failing holds back no purge of it, and the purge ends the
// replay's step of the session, so no retry replays it or queues its link unit again.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_ends_a_failing_replay_of_its_session_before_its_retry() {
    let r = Replaying::new("purge-order").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "a:2:y", "b:1:z"]).await;
    r.normalize(&v1).await;

    // A version bump's replay of `a` that keeps failing, and a purge of `a` queued once it has
    // failed.
    let client = client_on(&r.database);
    client
        .query("ALTER TABLE core_session_event ADD CONSTRAINT refuse CHECK title != 'v2:x'")
        .execute()
        .await
        .expect("adds the constraint");
    let v2 = events_harness(2);
    r.start(&v2).await;
    let failing = runner(&v2);
    loop {
        match failing.pass(&r.stores).await {
            Ok(Progress::Advanced) => {}
            Ok(Progress::Idle | Progress::Behind(_)) => panic!("the replay of `a` fails"),
            Err(error) => {
                assert!(matches!(error, replay::ReplayError::Swap(_)), "{error:?}");
                break;
            }
        }
    }
    let started = r
        .stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "local",
        )
        .await
        .expect("starts the purge");

    // The purge runs and ends the replay's step of `a`, so nothing replays or relinks it.
    replay_uncompacted(&r, &failing).await;
    let purge = r
        .stores
        .postgres
        .read_purge(TenantId::from_uuid(r.tenant), started.key)
        .await
        .expect("reads")
        .expect("the purge");
    assert_eq!((purge.steps_done, purge.stall), (1, None));
    assert_eq!(
        lag_of(&r.stores, r.tenant).await["replays"],
        serde_json::json!([])
    );
    let linker: LinkerId = "test-replay.events".parse().expect("a valid id");
    let unit = Unit::Session(EventsHarness::session("a")).id();
    assert_eq!(r.queued(&linker, &[unit]).await, 0, "no link entry of `a`");
    assert_eq!(r.session_rows("a", &[], true).await, BTreeMap::new());
    assert_eq!(r.titles("b").await, ["v2:z"]);
}

// A purge ends another run's step of its session that no try has begun, so that run replays
// nothing of the session and queues no link unit of it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_ends_a_replay_step_of_its_session_that_no_try_has_begun() {
    let r = Replaying::new("purge-unbegun").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "a:2:y", "b:1:z"]).await;
    r.normalize(&v1).await;

    // A purge of `a`, then a version bump whose run lists `a` on the runner's next pass; the
    // purge's step, older, begins first.
    let started = r
        .stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "local",
        )
        .await
        .expect("starts the purge");
    let v2 = events_harness(2);
    r.start(&v2).await;
    replay_uncompacted(&r, &runner(&v2)).await;

    let purge = r
        .stores
        .postgres
        .read_purge(TenantId::from_uuid(r.tenant), started.key)
        .await
        .expect("reads")
        .expect("the purge");
    assert_eq!((purge.steps_done, purge.stall), (1, None));
    assert_eq!(
        lag_of(&r.stores, r.tenant).await["replays"],
        serde_json::json!([])
    );
    let linker: LinkerId = "test-replay.events".parse().expect("a valid id");
    let unit = Unit::Session(EventsHarness::session("a")).id();
    assert_eq!(r.queued(&linker, &[unit]).await, 0, "no link entry of `a`");
    assert_eq!(r.session_rows("a", &[], true).await, BTreeMap::new());
    assert_eq!(r.titles("b").await, ["v2:z"]);
}

// A replay of a session listed after its purge ended, such as one requested around the purge's
// end, finds no rows of it, so it queues no link unit of it.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_replay_listed_after_a_purge_of_its_session_queues_no_link_of_it() {
    let r = Replaying::new("purge-relink").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.normalize(&v1).await;
    r.stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "local",
        )
        .await
        .expect("starts the purge");
    let replaying = runner(&v1);
    r.replay(&replaying).await;

    r.start_session(&v1, "a").await;
    r.replay(&replaying).await;

    let linker: LinkerId = "test-replay.events".parse().expect("a valid id");
    let unit = Unit::Session(EventsHarness::session("a")).id();
    assert_eq!(r.queued(&linker, &[unit]).await, 0, "no link entry of `a`");
    assert_eq!(r.session_rows("a", &[], true).await, BTreeMap::new());
    assert_eq!(r.titles("b").await, ["v1:z"]);
}

// A session purge keeps a connector's raw records, one of which may name several sessions, so a
// connector's replay leaves out the rows of the purged session: neither a run of the connector
// whose step of the session's record waits behind the purge nor one started after it brings the
// session back.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_replay_brings_back_no_row_of_a_purged_session() {
    let r = Replaying::new("purge-connector").await;
    let harness = events_harness(1);
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.normalize(&harness).await;
    r.insert_on(
        &EventsConnector::stream(),
        &[(r.tenant, "a:9:conn"), (r.tenant, "b:9:conn")],
    )
    .await;
    // Newer blocks, so the record of `a` lists in the run's second step.
    r.fill_connector_step().await;
    r.normalize_connector(&EventsConnector::new(1)).await;
    assert_eq!(r.titles("a").await, ["v1:conn", "v1:x"]);

    let runner = Runner::new(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(1))],
        &replay_config(),
    );
    r.start_owner(&EventsConnector::ext_id()).await;
    r.stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "local",
        )
        .await
        .expect("starts the purge");
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, Vec::<String>::new());
    assert_eq!(r.titles("b").await, ["v1:conn", "v1:z"]);

    r.start_owner(&EventsConnector::ext_id()).await;
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, Vec::<String>::new());
    assert_eq!(r.titles("b").await, ["v1:conn", "v1:z"]);
}

// A session purge holds every connector's scan and stores the raw heads it read under them, so a
// connector scan that lags the head when the purge runs writes no row of the purged session from
// a record up to there, in its next pass or in a replay after it, and writes the row of a record
// after it again, a re-sent copy of a purged event included. The record whose row it leaves out
// counts as mapped, as a pass that wrote the row would have counted it, and a replay counts it the
// same. Another tenant's session of the same native id keeps its rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_lagging_connector_scan_writes_no_row_of_a_session_purged_before_it_caught_up() {
    let r = Replaying::new("purge-connector-lag").await;
    let other = Uuid::from_u128(random());
    let harness = events_harness(1);
    let connector = EventsConnector::new(1);
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.normalize(&harness).await;
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "b:9:conn")])
        .await;
    r.normalize_connector(&connector).await;
    r.insert_on(
        &EventsConnector::stream(),
        &[
            (r.tenant, "a:7:lagged"),
            (r.tenant, "b:8:lagged"),
            (other, "a:7:lagged"),
        ],
    )
    .await;

    let runner = Runner::new(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(1))],
        &replay_config(),
    );
    r.stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "local",
        )
        .await
        .expect("starts the purge");
    r.replay(&runner).await;

    // One pass reads the lagged block and a later one, which re-sends the lagged event: the
    // purged copy is left out before the pass keeps each event's first, as a replay does.
    r.insert_on(
        &EventsConnector::stream(),
        &[(r.tenant, "a:7:resent"), (r.tenant, "a:8:after")],
    )
    .await;
    r.normalize_connector(&connector).await;
    assert_eq!(r.titles("a").await, ["v1:after", "v1:resent"]);
    assert_eq!(r.titles("b").await, ["v1:conn", "v1:lagged", "v1:z"]);
    assert_eq!(
        r.mapped_and_duplicate_of("test-connector.events").await,
        (5, 0)
    );
    assert_eq!(r.titles_of(other, "a").await, ["v1:lagged"]);
    assert_eq!(
        r.mapped_and_duplicate_in(other, "test-connector.events")
            .await,
        (1, 0)
    );

    r.start_owner(&EventsConnector::ext_id()).await;
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, ["v1:after", "v1:resent"]);
    assert_eq!(r.titles("b").await, ["v1:conn", "v1:lagged", "v1:z"]);
    assert_eq!(
        r.mapped_and_duplicate_of("test-connector.events").await,
        (5, 0)
    );
    assert_eq!(r.titles_of(other, "a").await, ["v1:lagged"]);
    assert_eq!(
        r.mapped_and_duplicate_in(other, "test-connector.events")
            .await,
        (1, 0)
    );
}

// A session purge reaches the raw records up to each table's head when it ran, so a connector's
// replay after it stages again the rows of the session's records that arrived later, which a live
// pass wrote, and none of a record before. Each record counts as the live pass counted it, though
// the purge removed its rows: the first of its event mapped, a later one a duplicate.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_replay_keeps_the_rows_a_purged_session_received_after_its_purge() {
    let r = Replaying::new("purge-connector-after").await;
    let harness = events_harness(1);
    let connector = EventsConnector::new(1);
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.normalize(&harness).await;
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:9:conn")])
        .await;
    r.normalize_connector(&connector).await;
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:9:again")])
        .await;
    r.normalize_connector(&connector).await;
    assert_eq!(
        r.mapped_and_duplicate_of("test-connector.events").await,
        (1, 1)
    );
    let runner = Runner::new(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(1))],
        &replay_config(),
    );
    r.stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "local",
        )
        .await
        .expect("starts the purge");
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, Vec::<String>::new());

    r.insert(&["a:2:y"]).await;
    r.normalize(&harness).await;
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:9:after")])
        .await;
    r.normalize_connector(&connector).await;
    assert_eq!(r.titles("a").await, ["v1:after", "v1:y"]);

    r.start_owner(&EventsConnector::ext_id()).await;
    r.replay(&runner).await;
    assert_eq!(r.titles("a").await, ["v1:after", "v1:y"]);
    assert_eq!(
        r.mapped_and_duplicate_of("test-connector.events").await,
        (2, 1)
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_connector_replay_after_raw_recreation_keeps_new_records_of_a_purged_session() {
    let r = Replaying::new("purge-raw-identity").await;
    let harness = events_harness(1);
    r.insert(&["a:1:old"]).await;
    r.normalize(&harness).await;
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:9:old")])
        .await;
    r.normalize_connector(&EventsConnector::new(1)).await;
    let before = head(&r.stores.clickhouse, LOGS).await;
    let make_runner = |version| {
        Runner::new(
            &[Arc::clone(&harness)],
            &[Box::new(EventsConnector::new(version))],
            &replay_config(),
        )
    };
    r.stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(r.tenant),
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "local",
        )
        .await
        .expect("starts the old-identity purge");
    r.replay(&make_runner(1)).await;
    r.start_owner(&EventsConnector::ext_id()).await;
    r.replay(&make_runner(1)).await;
    assert!(
        r.titles("a").await.is_empty(),
        "same-identity raw stays purged"
    );

    let client = client_on(&r.database);
    client
        .query("RENAME TABLE raw_otel_logs TO raw_otel_logs_before")
        .execute()
        .await
        .expect("keeps the old table");
    client
        .query("CREATE TABLE raw_otel_logs AS raw_otel_logs_before")
        .execute()
        .await
        .expect("recreates the raw table");
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:9:legitimate")])
        .await;
    let after = head(&r.stores.clickhouse, LOGS).await;
    assert_ne!(before.uuid, after.uuid);
    assert!(
        after.block_max <= before.block_max,
        "the new record has a low block number"
    );
    r.normalize_connector(&EventsConnector::new(1)).await;
    assert_eq!(r.titles("a").await, ["v1:legitimate"]);

    r.start_owner(&EventsConnector::ext_id()).await;
    r.replay(&make_runner(1)).await;
    assert_eq!(
        r.titles("a").await,
        ["v1:legitimate"],
        "old UUID purge reach must not delete the new UUID's record"
    );
    r.start_owners(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(2))],
    )
    .await;
    r.replay(&make_runner(2)).await;
    assert_eq!(r.titles("a").await, ["v2:legitimate"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs the services"]
async fn a_block_replay_refuses_a_raw_identity_change_before_swap_and_on_retry() {
    for is_after_mapping in [false, true] {
        let r = Arc::new(Replaying::new("replay-raw-change").await);
        let original = events_harness(1);
        r.insert(&["-:1:original"]).await;
        r.normalize(&original).await;
        let before = head(&r.stores.clickhouse, LOGS).await;
        let replaying = Extended::new(2, Vec::new, Vec::new);
        let park = Arc::clone(&replaying.map_park);
        let replaying: Arc<dyn Harness> = Arc::new(replaying);
        r.start(&replaying).await;
        let (parked, release) = park.arm();
        let (stores, harness) = (Arc::clone(&r.stores), Arc::clone(&replaying));
        let pass = tokio::spawn(async move { runner(&harness).pass(&stores).await });
        parked.await.expect("the step read the original raw table");
        let held = if is_after_mapping {
            let held = r
                .stores
                .postgres
                .lock_cursors(&[logs_scan(&replaying)])
                .await
                .expect("holds the final swap");
            release.send(()).expect("the map waits");
            wait_for_blocked_advisory_lock(&r.stores.postgres).await;
            Some(held)
        } else {
            None
        };
        let client = client_on(&r.database);
        client
            .query("RENAME TABLE raw_otel_logs TO raw_otel_logs_before")
            .execute()
            .await
            .expect("keeps the old table");
        client
            .query("CREATE TABLE raw_otel_logs AS raw_otel_logs_before")
            .execute()
            .await
            .expect("recreates the raw table");
        if let Some(held) = held {
            held.release()
                .await
                .expect("the map has finished before recreation");
        } else {
            release.send(()).expect("the map waits");
        }
        let error = pass
            .await
            .expect("the pass runs")
            .expect_err("refuses the swap");
        assert!(
            matches!(error, replay::ReplayError::RawTableChanged { expected, .. } if expected == before.uuid),
            "{error:?}"
        );
        assert_eq!(r.accounts().await, ["v1:original"], "no destructive swap");

        let error = runner(&replaying)
            .pass(&r.stores)
            .await
            .expect_err("the retry cannot retarget the step");
        assert!(
            matches!(error, replay::ReplayError::RawTableChanged { expected, .. } if expected == before.uuid),
            "{error:?}"
        );
        assert_eq!(r.accounts().await, ["v1:original"]);
        assert_ne!(
            r.stores
                .postgres
                .read_unfinished_replays()
                .await
                .expect("reads the unfinished obligation"),
            []
        );

        client.query("RENAME TABLE raw_otel_logs TO raw_otel_logs_recreated, raw_otel_logs_before TO raw_otel_logs")
        .execute().await.expect("restores the original incarnation");
        assert_eq!(head(&r.stores.clickhouse, LOGS).await.uuid, before.uuid);
        r.replay(&runner(&replaying)).await;
        assert_eq!(r.accounts().await, ["v2:original"]);
        assert_eq!(
            r.stores
                .postgres
                .read_unfinished_replays()
                .await
                .expect("reads"),
            []
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_block_step_retries_a_transient_failure_before_its_source_is_pinned() {
    let r = Replaying::new("prepin-retry").await;
    let harness = events_harness(1);
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:9:original")])
        .await;
    r.normalize_connector(&EventsConnector::new(1)).await;
    r.start_owners(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(2))],
    )
    .await;
    execute_as_owner(
        &r.stores.postgres,
        "ALTER TABLE replay_steps ADD CONSTRAINT refuse_pin CHECK (source_table_uuid IS NULL)",
    )
    .await;
    let make_runner = || {
        Runner::new(
            &[Arc::clone(&harness)],
            &[Box::new(EventsConnector::new(2))],
            &replay_config(),
        )
    };
    let error = make_runner()
        .pass(&r.stores)
        .await
        .expect_err("the first pin write fails");
    assert!(
        matches!(error, replay::ReplayError::PinBlockSource(_)),
        "{error:?}"
    );
    assert_eq!(r.titles("a").await, ["v1:original"]);
    execute_as_owner(
        &r.stores.postgres,
        "ALTER TABLE replay_steps DROP CONSTRAINT refuse_pin",
    )
    .await;

    let retried = make_runner().pass(&r.stores).await;
    assert!(
        matches!(retried, Ok(Progress::Advanced)),
        "a transient failure before pinning must complete on retry: {retried:?}"
    );
    assert_eq!(r.titles("a").await, ["v2:original"]);
    assert_eq!(
        r.stores
            .postgres
            .read_unfinished_replays()
            .await
            .expect("reads completed obligations"),
        []
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn an_unpinned_earlier_block_attempt_cannot_reuse_or_replace_its_staged_rows() {
    let r = Replaying::new("unknown-block-source").await;
    let harness = events_harness(1);
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:9:original")])
        .await;
    r.normalize_connector(&EventsConnector::new(1)).await;
    r.start_owners(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(2))],
    )
    .await;
    execute_as_owner(
        &r.stores.postgres,
        "ALTER TABLE replay_steps ADD CONSTRAINT refuse_done CHECK (state <> 'done')",
    )
    .await;
    let make_runner = || {
        Runner::new(
            &[Arc::clone(&harness)],
            &[Box::new(EventsConnector::new(2))],
            &replay_config(),
        )
    };
    let error = make_runner()
        .pass(&r.stores)
        .await
        .expect_err("completion fails after staging and swap");
    assert!(
        matches!(error, replay::ReplayError::FinishStep(_)),
        "{error:?}"
    );
    assert_eq!(r.titles("a").await, ["v2:original"]);
    let client = client_on(&r.database);
    let staged = || {
        client
            .query("SELECT title FROM staging_core_session_event ORDER BY title")
            .fetch_all::<Option<String>>()
    };
    assert_eq!(
        staged().await.expect("reads staging"),
        [Some("v2:original".to_owned())]
    );

    execute_as_owner(
        &r.stores.postgres,
        "ALTER TABLE replay_steps DROP CONSTRAINT refuse_done",
    )
    .await;
    execute_as_owner(
        &r.stores.postgres,
        "UPDATE replay_steps SET source_table_uuid = NULL, source_is_unread = false WHERE attempt > 0",
    )
    .await;
    let error = make_runner()
        .pass(&r.stores)
        .await
        .expect_err("historical staging has unknown identity");
    assert!(
        matches!(
            error,
            replay::ReplayError::UnknownRawIdentity(RawTable::Logs)
        ),
        "{error:?}"
    );
    assert_eq!(
        staged().await.expect("keeps unattributed staging"),
        [Some("v2:original".to_owned())]
    );
    assert_eq!(r.titles("a").await, ["v2:original"]);
    let session = EventsHarness::session("a");
    assert!(
        r.stores
            .postgres
            .lock_bulk_sessions(TenantId::from_uuid(r.tenant), &[session])
            .await
            .expect("checks the saved refresh obligation")
            .is_none()
    );
}

// A connector's step that runs before a purge's step of the session it names stages the
// session's rows again, so the purge counts each row it deletes.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_counts_the_rows_a_connector_step_before_it_staged() {
    let r = Replaying::new("purge-after-connector").await;
    let harness = events_harness(1);
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.normalize(&harness).await;
    r.insert_on(&EventsConnector::stream(), &[(r.tenant, "a:9:conn")])
        .await;
    r.normalize_connector(&EventsConnector::new(1)).await;
    let runner = Runner::new(
        &[Arc::clone(&harness)],
        &[Box::new(EventsConnector::new(1))],
        &replay_config(),
    );
    r.start_owner(&EventsConnector::ext_id()).await;
    let api = app(&r, &[&harness]);
    let body = serde_json::json!({ "session_id": EventsHarness::session("a") }).to_string();
    let (status, _, started) = send(&api, "POST", "/api/v0/purges/sessions", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    r.replay(&runner).await;

    let id = purge_id(&started);
    let (status, _, purge) = send(&api, "GET", &format!("/api/v0/purges/{id}"), None).await;
    assert_eq!(status, StatusCode::OK, "{purge}");
    assert_eq!(
        table_counts(&purge["target"]["deleted"]).get("core_session_event"),
        Some(&2),
        "{purge}"
    );
    assert_eq!(r.titles("a").await, Vec::<String>::new());
}

// A purge leaves another purge's step of its session to that purge, which counts and deletes
// what it finds itself: here a record of the session that arrived after the first ran.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_second_purge_of_a_session_counts_what_it_deletes() {
    let r = Replaying::new("purge-twice").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.normalize(&v1).await;
    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "session_id": EventsHarness::session("a") }).to_string();
    let mut ids = Vec::new();
    for _ in 0..2 {
        let (status, _, started) = send(&api, "POST", "/api/v0/purges/sessions", Some(&body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        ids.push(purge_id(&started));
    }

    // The list pages newest first, and its last page names no next though it is exactly full.
    let (_, _, newest) = send(&api, "GET", "/api/v0/purges?limit=1", None).await;
    assert_eq!(newest["items"][0]["id"], ids[1].as_str(), "{newest}");
    let token = newest["next_page_token"].as_str().expect("a next page");
    let uri = format!("/api/v0/purges?limit=1&page_token={token}");
    let (_, _, oldest) = send(&api, "GET", &uri, None).await;
    assert_eq!(oldest["items"][0]["id"], ids[0].as_str(), "{oldest}");
    assert_eq!(
        oldest["next_page_token"],
        serde_json::Value::Null,
        "{oldest}"
    );

    // The first purge runs, then a record of `a` arrives before the second does.
    let purging = runner(&v1);
    let ran = purging.pass(&r.stores).await.expect("purges");
    assert_eq!(ran, Progress::Advanced);
    r.insert(&["a:2:late"]).await;
    r.replay(&purging).await;

    let mut deleted = Vec::new();
    for id in &ids {
        let (status, _, purge) = send(&api, "GET", &format!("/api/v0/purges/{id}"), None).await;
        assert_eq!(status, StatusCode::OK, "{purge}");
        assert!(purge["ended_at"].is_string(), "{purge}");
        deleted.push(table_counts(&purge["target"]["deleted"]));
    }
    assert!(!deleted[0].is_empty(), "the first counts what it deletes");
    assert_eq!(
        deleted[1],
        BTreeMap::from([("raw_otel_logs".to_owned(), 1)])
    );
    assert_eq!(r.session_rows("a", &[], true).await, BTreeMap::new());
    assert_eq!(r.titles("b").await, ["v1:z"]);
}

impl Replaying {
    /// Keeps, as the tenant's run of the built-in loop monitor due `minute` minutes into
    /// 2026-01-02, one row of each of `sessions`, its query begun now, then records the run in
    /// the run log, as run now, as the runner does.
    async fn keep_matches(&self, minute: i64, sessions: &[SessionId]) -> MatchRunStatus {
        let postgres = &self.stores.postgres;
        let began = postgres
            .take_fence_generation()
            .await
            .expect("takes a generation");
        let [looping, ..] = &CERTIFICATES;
        let tenant = TenantId::from_uuid(self.tenant);
        let due = at(0) + chrono::TimeDelta::minutes(minute);
        let run = match_run(
            tenant,
            looping.monitor_id,
            looping.sql_sha256,
            due,
            began,
            sessions,
        );
        let status = postgres.keep_match_run(&run).await.expect("writes");

        // The run log drops a run past its 7 days as it lands, so it runs now.
        #[expect(
            clippy::disallowed_methods,
            reason = "the run log keeps only recent runs"
        )]
        let ran_at = chrono::Utc::now();
        let logged = MonitorRunRow {
            tenant_id: tenant,
            run_id: Uuid::from_u128(random()),
            monitor_id: looping.monitor_id,
            scheduled_at: due,
            ran_at,
            range_start: due,
            range_end: due,
            status: "ok".to_owned(),
            groups_returned: u32::try_from(sessions.len()).expect("a few"),
            crossing: "[]".to_owned(),
            alert_ids: Vec::new(),
            read: None,
            error: String::new(),
        };
        assert!(
            self.stores
                .clickhouse
                .insert_monitor_run(&logged)
                .await
                .expect("records the run")
        );
        status
    }

    /// The sessions of the tenant's kept match rows, in order.
    async fn kept_match_sessions(&self) -> Vec<SessionId> {
        kept_match_sessions(&self.stores.postgres, TenantId::from_uuid(self.tenant)).await
    }

    /// Writes a call's row of `session` in `table` under `event`, as a harness writes one.
    async fn write_call_row(&self, table: &str, session: SessionId, event: EventId) {
        client_on(&self.database)
            .query(&format!(
                "INSERT INTO {table} (tenant_id, event_id, ts, stream, session_id) \
                 SELECT {{tenant:UUID}}, toFixedString(unhex({{event:String}}), 16), \
                   toDateTime64('2026-01-02 03:04:05', 9), 'claude-code.transcript', \
                   toFixedString(unhex({{session:String}}), 16)"
            ))
            .param("tenant", self.tenant.to_string())
            .param("event", event.to_string())
            .param("session", session.to_string())
            .execute()
            .await
            .expect("inserts the call row");
    }
}

// A session purge deletes the kept match rows of its session and of each session sharing one of
// its calls' `event_id` in a certified plan's input table, whose views read the purged session's
// row, as it ends; another session's rows stay.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_session_purge_deletes_the_match_rows_of_its_session_and_of_each_sharing_a_call() {
    let r = Replaying::new("purge-matches").await;
    let tenant = TenantId::from_uuid(r.tenant);
    add_tenant(&r.stores.postgres, tenant).await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.normalize(&v1).await;
    let purged = EventsHarness::session("a");
    let session = || SessionId::from_bytes(random().to_be_bytes());
    let event = || EventId::from_bytes(random().to_be_bytes());
    // The purged session's call, and its end, which a Codex fork's session holds too.
    let (fork, call) = (session(), event());
    r.write_call_row("core_tool_call", purged, call).await;
    r.write_call_row("core_tool_call_end", fork, call).await;
    // A row of the purged session's in each input table, which another session's row there
    // shares.
    let mut sessions = vec![purged, fork];
    for table in [
        "core_tool_call",
        "core_tool_call_end",
        "core_codex_tool_call_item",
        "core_codex_tool_call_cell",
        "core_llm_call",
        "core_llm_call_otel",
        "core_claude_code_llm_call_end",
    ] {
        let (sharing, shared) = (session(), event());
        r.write_call_row(table, purged, shared).await;
        r.write_call_row(table, sharing, shared).await;
        sessions.push(sharing);
    }
    let other = session();
    sessions.push(other);
    assert_eq!(r.keep_matches(0, &sessions).await, MatchRunStatus::Kept);

    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "session_id": purged }).to_string();
    let (status, _, started) = send(&api, "POST", "/api/v0/purges/sessions", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{started}");
    r.replay(&runner(&v1)).await;
    let (_, _, purge) = send(
        &api,
        "GET",
        &format!("/api/v0/purges/{}", purge_id(&started)),
        None,
    )
    .await;
    assert!(purge["ended_at"].is_string(), "{purge}");

    assert_eq!(r.kept_match_sessions().await, [other]);
    let [looping, ..] = &CERTIFICATES;
    let uri = format!("/api/v0/monitors/{}/matches", looping.monitor_id);
    // Its readers read the tenant's run log, as an install's read its tenant's.
    let reader = app_reading((*r.database).clone(), tenant).await;
    let (status, _, kept) = send(&reader, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    let retention = &kept["runs"][0]["retention"];
    assert_eq!(retention["row_count"], 10, "{kept}");
    assert_eq!(retention["rows_kept"], 10);
    let [row] = retention["rows"].as_array().expect("a list").as_slice() else {
        panic!("one row left: {kept}");
    };
    assert_eq!(row["cells"][0], other.to_string());
}

// A purge records the sessions sharing its session's calls before its deletes, so a retry still
// deletes their kept match rows after a merge has dropped the purged session's deleted rows, from
// which no read finds them any more.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_purge_retried_after_a_merge_still_deletes_the_match_rows_of_a_session_sharing_a_call() {
    let r = Replaying::new("purge-matches-merged").await;
    let tenant = TenantId::from_uuid(r.tenant);
    add_tenant(&r.stores.postgres, tenant).await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "b:1:z"]).await;
    r.normalize(&v1).await;
    let purged = EventsHarness::session("a");
    let fork = SessionId::from_bytes(random().to_be_bytes());
    let call = EventId::from_bytes(random().to_be_bytes());
    r.write_call_row("core_tool_call", purged, call).await;
    r.write_call_row("core_tool_call_end", fork, call).await;
    assert_eq!(
        r.keep_matches(0, &[purged, fork]).await,
        MatchRunStatus::Kept
    );

    // A lightweight delete of a table with a projection fails, so the first try stops at the
    // last table it deletes from, after the call tables.
    let client = client_on(&r.database);
    client
        .query("ALTER TABLE core_session_step ADD PROJECTION refuse (SELECT * ORDER BY session_id)")
        .execute()
        .await
        .expect("adds the projection");
    r.stores
        .postgres
        .start_session_purge(tenant, &EventsHarness::kind(), purged, "local")
        .await
        .expect("starts the purge");
    let failing = runner(&v1);
    failing
        .pass(&r.stores)
        .await
        .expect_err("the purge fails at core_session_step");
    client
        .query("OPTIMIZE TABLE core_tool_call FINAL")
        .execute()
        .await
        .expect("merges");
    assert_eq!(
        r.stores
            .clickhouse
            .read_sessions_sharing_monitor_match_inputs(tenant, &[purged])
            .await
            .expect("reads"),
        [],
        "the merge dropped the purged session's call"
    );

    client
        .query("ALTER TABLE core_session_step DROP PROJECTION refuse")
        .execute()
        .await
        .expect("drops the projection");
    r.replay(&failing).await;
    assert_eq!(r.kept_match_sessions().await, []);
}

// A run whose query began while a purge ran keeps no rows, also while the purge fails and once it
// ends; a run begun after the end keeps them again.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_failing_purge_withholds_match_rows_until_it_ends_and_runs_keep_them_after() {
    let r = Replaying::new("purge-matches-retry").await;
    let tenant = TenantId::from_uuid(r.tenant);
    add_tenant(&r.stores.postgres, tenant).await;
    let v1 = events_harness(1);
    r.insert(&["a:1:x", "a:end:done", "b:1:z"]).await;
    r.normalize(&v1).await;
    let failing = runner(&v1);
    r.replay(&failing).await;
    let other = EventsHarness::session("b");

    // A lightweight delete of a table with a projection fails, so the purge stops partway.
    let client = client_on(&r.database);
    client
        .query("ALTER TABLE core_session_event ADD PROJECTION refuse (SELECT * ORDER BY title)")
        .execute()
        .await
        .expect("adds the projection");
    let started = r
        .stores
        .postgres
        .start_session_purge(
            tenant,
            &EventsHarness::kind(),
            EventsHarness::session("a"),
            "local",
        )
        .await
        .expect("starts the purge");
    failing
        .pass(&r.stores)
        .await
        .expect_err("the purge fails at core_session_event");
    let MatchRunStatus::Withheld { since } = r.keep_matches(0, &[other]).await else {
        panic!("a run during the purge keeps no rows");
    };
    let purge = r
        .stores
        .postgres
        .read_purge(tenant, started.key)
        .await
        .expect("reads")
        .expect("the purge");
    assert_eq!(since, purge.requested_at);
    assert_eq!(r.kept_match_sessions().await, []);

    client
        .query("ALTER TABLE core_session_event DROP PROJECTION refuse")
        .execute()
        .await
        .expect("drops the projection");
    r.replay(&failing).await;
    assert_eq!(r.keep_matches(1, &[other]).await, MatchRunStatus::Kept);
    assert_eq!(r.kept_match_sessions().await, [other]);
}

// A secret purge deletes the kept match rows of the session it re-derives, whose rows held what
// the masked record said, and keeps another session's.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_secret_purge_deletes_the_match_rows_of_the_session_it_rederives() {
    let r = Replaying::new("purge-secret-matches").await;
    let tenant = TenantId::from_uuid(r.tenant);
    add_tenant(&r.stores.postgres, tenant).await;
    let v1 = events_harness(1);
    let secret = fake_secret();
    r.insert_tagged(&[format!("a:1:keep_{secret}"), "b:1:z".to_owned()], &secret)
        .await;
    r.normalize(&v1).await;
    let (masked, other) = (EventsHarness::session("a"), EventsHarness::session("b"));
    assert_eq!(
        r.keep_matches(0, &[masked, other]).await,
        MatchRunStatus::Kept
    );

    let api = app(&r, &[&v1]);
    let body = serde_json::json!({ "rule": RULE, "value": secret }).to_string();
    let (status, _, _) = send(&api, "POST", "/api/v0/purges/secrets", Some(&body)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    r.replay(&runner(&v1)).await;
    assert_eq!(r.kept_match_sessions().await, [other]);
}
