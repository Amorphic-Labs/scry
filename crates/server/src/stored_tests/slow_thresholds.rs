//! The stored slow thresholds against the dev stores: which days a stored batch queues, how a
//! day's batches replace each other, and when every day is queued. Each test has a database of its
//! own, since the consumer's first pass queues every day of every tenant.

use chrono::NaiveDate;
use scry_query::{SLOW_THRESHOLD_WINDOW_DAYS, SLOW_THRESHOLDS_VERSION};

use super::*;
use crate::link::{SLOW_THRESHOLDS_ID, StoreBulkError, queue_every_day};

fn day(text: &str) -> NaiveDate {
    text.parse().expect("a date")
}

/// The days `first` through `last`, both included.
fn days(first: &str, last: &str) -> Vec<NaiveDate> {
    day(first)
        .iter_days()
        .take_while(|&next| next <= day(last))
        .collect()
}

/// `tenant`'s days queued for the slow thresholds, due or not, in order.
pub(super) async fn queued_days(postgres: &Postgres, tenant: TenantId) -> Vec<NaiveDate> {
    let mut queued: Vec<NaiveDate> = postgres
        .due_days(
            &SLOW_THRESHOLDS_ID,
            SLOW_THRESHOLDS_VERSION,
            later(),
            SettleRule::Idle(Duration::ZERO),
            usize::MAX,
        )
        .await
        .expect("reads the queue")
        .into_iter()
        .filter(|entry| entry.tenant_id() == tenant)
        .map(|entry| entry.day())
        .collect();
    queued.sort_unstable();
    queued
}

/// Writes `count` calls of `tenant`'s `session` of model `m` at `ts`, each timed at 100 ms by its
/// OTel facet.
async fn write_timed_calls(
    client: &clickhouse::Client,
    tenant: TenantId,
    session: SessionId,
    ts: &str,
    count: u64,
) {
    // Both rows of a call share its id, so the facet times the call.
    let first = u64::try_from(random() >> 64).expect("the high half fits u64");
    for table in [
        "core_llm_call (tenant_id, event_id, ts, start_time, stream, session_id, served_model) \
         SELECT {tenant:UUID}, call, {ts:DateTime64(9)}, {ts:DateTime64(9)}, \
            'claude-code.transcript', unhex({session:String}), 'm'",
        "core_llm_call_otel (tenant_id, event_id, ts, stream, session_id, duration_ms) \
         SELECT {tenant:UUID}, call, {ts:DateTime64(9)}, 'claude-code.otel', \
            unhex({session:String}), 100",
    ] {
        client
            .query(&format!(
                "INSERT INTO {table} FROM (SELECT toFixedString(unhex(leftPad(hex( \
                    number + {{first:UInt64}}), 32, '0')), 16) AS call \
                 FROM numbers({{count:UInt64}}))"
            ))
            .param("tenant", tenant.to_string())
            .param("session", session.to_string())
            .param("ts", ts)
            .param("first", first)
            .param("count", count)
            .execute()
            .await
            .expect("writes the calls");
    }
}

/// Writes a tool call of `tenant`'s `session` at `ts` and its end a second later, so it is timed.
async fn write_timed_tool_call(
    client: &clickhouse::Client,
    tenant: TenantId,
    session: SessionId,
    ts: &str,
) {
    // Both rows of a call share its id, so the end times the call.
    let call = format!("{:032x}", random());
    for insert in [
        "INSERT INTO core_tool_call (tenant_id, event_id, ts, stream, session_id, start_time, \
           name, kind, status) \
         SELECT {tenant:UUID}, unhex({call:String}), {ts:DateTime64(9)}, \
           'claude-code.transcript', unhex({session:String}), {ts:DateTime64(9)}, 'Read', \
           'builtin', 'unknown'",
        "INSERT INTO core_tool_call_end (tenant_id, event_id, ts, stream, session_id, end_time, \
           status, result_size_bytes) \
         SELECT {tenant:UUID}, unhex({call:String}), {ts:DateTime64(9)} + INTERVAL 1 SECOND, \
           'claude-code.transcript', unhex({session:String}), \
           {ts:DateTime64(9)} + INTERVAL 1 SECOND, 'ok', 100",
    ] {
        client
            .query(insert)
            .param("tenant", tenant.to_string())
            .param("call", &call)
            .param("session", session.to_string())
            .param("ts", ts)
            .execute()
            .await
            .expect("writes the tool call");
    }
}

/// Stores the call lines of `tenant`'s `session` as one statement of the consumer, and returns
/// the days the store found its rows cover.
async fn store_call_lines(
    stores: &Stores,
    tenant: TenantId,
    session: SessionId,
) -> BTreeSet<NaiveDate> {
    let consumer = LinkConsumer::call_lines();
    let storage = consumer.storage().expect("the call lines store sessions");
    let batch = stores
        .postgres
        .draw_consumer_batch(
            tenant,
            consumer.id().clone(),
            consumer.version(),
            Box::new([session]),
        )
        .await
        .expect("draws");
    let mut covered = BTreeSet::new();
    stores
        .clickhouse
        .store_sessions(&batch, &storage.rule(), async |days| {
            covered.clone_from(days);
            Ok(())
        })
        .await
        .expect("stores the call lines");
    covered
}

/// `tenant`'s stored thresholds of `day`, of every batch, as `samples` and the batch's
/// generation, and the day's batch headers.
async fn stored_day(
    client: &clickhouse::Client,
    tenant: TenantId,
    day: NaiveDate,
) -> (Vec<(u64, u64)>, u64) {
    let rows: Vec<(u64, u64)> = client
        .query(
            "SELECT samples, generation FROM core_slow_threshold \
             WHERE tenant_id = {tenant:UUID} AND day = {day:Date} ORDER BY ALL",
        )
        .param("tenant", tenant.to_string())
        .param("day", day.to_string())
        .fetch_all()
        .await
        .expect("reads the thresholds");
    let headers: u64 = client
        .query(
            "SELECT count() FROM core_link WHERE tenant_id = {tenant:UUID} \
             AND linker = {linker:String} AND kind = 'batch' \
             AND unit = toFixedString({day:String}, 16)",
        )
        .param("tenant", tenant.to_string())
        .param("linker", SLOW_THRESHOLDS_ID.as_str())
        .param("day", day.to_string())
        .fetch_one()
        .await
        .expect("reads the headers");
    (rows, headers)
}

// A call on day D counts toward the thresholds of D+1 through D+7 alone, so its batch queues
// those, and they wait out the consumer's idle time.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_stored_call_queues_the_7_days_after_its_own_and_no_other() {
    let database = DedicatedDatabase::new("thresholds-queue");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random().to_be_bytes());
    write_timed_calls(
        &client_on(&database),
        tenant,
        session,
        "2026-11-01 12:00:00",
        1,
    )
    .await;

    let pass = settle_sessions(
        &stores,
        &Arc::new(LinkConsumer::call_lines()),
        tenant,
        &[session],
    )
    .await;
    assert_eq!(pass.expect("settles"), Progress::Idle);
    assert_eq!(
        queued_days(&stores.postgres, tenant).await,
        days("2026-11-02", "2026-11-08")
    );
    let due_now = stores
        .postgres
        .due_days(
            &SLOW_THRESHOLDS_ID,
            SLOW_THRESHOLDS_VERSION,
            link::now(),
            SettleRule::IdleCapped {
                idle: Duration::from_mins(5),
                wait_max: Duration::from_mins(30),
            },
            usize::MAX,
        )
        .await
        .expect("reads the due days");
    assert_eq!(due_now, [], "a batch's days wait out the idle time");
}

// A stored tool-call step counts as a call too, so a steps batch queues the 7 days after its tool
// call's day, as a call-lines batch does.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_stored_tool_call_step_queues_the_7_days_after_its_own() {
    let database = DedicatedDatabase::new("thresholds-steps");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random().to_be_bytes());
    write_timed_tool_call(&client, tenant, session, "2026-11-01 12:00:00").await;

    let pass = settle_sessions(
        &stores,
        &Arc::new(LinkConsumer::session_steps()),
        tenant,
        &[session],
    )
    .await;
    assert_eq!(pass.expect("settles"), Progress::Idle);
    assert_eq!(
        queued_days(&stores.postgres, tenant).await,
        days("2026-11-02", "2026-11-08")
    );
}

// A call a newer batch moves to another day, or removes, still counts its old day: the store
// reads the days of the batches it supersedes before it deletes them.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_moved_call_requeues_its_old_day() {
    let database = DedicatedDatabase::new("thresholds-moved");
    let stores = stores_on((*database).clone()).await;
    let client = client_on(&database);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random().to_be_bytes());
    write_timed_calls(&client, tenant, session, "2026-11-01 12:00:00", 1).await;
    assert_eq!(
        store_call_lines(&stores, tenant, session).await,
        [day("2026-11-01")].into()
    );

    move_calls(&client, tenant, session, "2026-11-20 12:00:00").await;
    assert_eq!(
        store_call_lines(&stores, tenant, session).await,
        [day("2026-11-01"), day("2026-11-20")].into(),
        "the superseded batch's day counts"
    );
    assert_eq!(
        store_call_lines(&stores, tenant, session).await,
        [day("2026-11-20")].into(),
        "the superseded batch is deleted"
    );
}

/// Moves the calls of `tenant`'s `session` to one timed call at `ts`, as a replay that rewrote
/// the call into another day leaves it: its row and its facet, which counts as a call on its own.
async fn move_calls(client: &clickhouse::Client, tenant: TenantId, session: SessionId, ts: &str) {
    for table in ["core_llm_call", "core_llm_call_otel"] {
        client
            .query(&format!(
                "DELETE FROM {table} WHERE tenant_id = {{tenant:UUID}} \
                 AND session_id = unhex({{session:String}})"
            ))
            .param("tenant", tenant.to_string())
            .param("session", session.to_string())
            .execute()
            .await
            .expect("deletes the call");
    }
    write_timed_calls(client, tenant, session, ts, 1).await;
}

/// Makes the link queue refuse every day entry, so each queue of a batch's days fails, until
/// `DROP TRIGGER refuse_days ON link_queue`.
async fn refuse_days(postgres: &Postgres) {
    execute_as_owner(
        postgres,
        "CREATE FUNCTION refuse_days() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF NEW.unit_kind = 'day' THEN RAISE EXCEPTION 'no day'; END IF; RETURN NEW; END $$",
    )
    .await;
    execute_as_owner(
        postgres,
        "CREATE TRIGGER refuse_days BEFORE INSERT ON link_queue FOR EACH ROW \
         EXECUTE FUNCTION refuse_days()",
    )
    .await;
}

// A failed queue of a batch's days leaves the batches it supersedes, since the store queues the
// days before it deletes them, so the retry's read finds a moved call's old day and queues it.
// Its own database, for the trigger that refuses the days.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_moved_call_requeues_its_old_day_after_its_queue_failed() {
    let database = DedicatedDatabase::new("thresholds-queue-fails");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random().to_be_bytes());
    write_timed_calls(&client, tenant, session, "2026-11-01 12:00:00", 1).await;
    store_call_lines(&stores, tenant, session).await;
    move_calls(&client, tenant, session, "2026-11-20 12:00:00").await;
    let line_days = async || -> Vec<NaiveDate> {
        let days: Vec<String> = client
            .query(
                "SELECT DISTINCT toString(toDate(ts, 'UTC')) FROM core_llm_call_line \
                 WHERE tenant_id = {tenant:UUID} ORDER BY ALL",
            )
            .param("tenant", tenant.to_string())
            .fetch_all()
            .await
            .expect("reads the lines");
        days.iter().map(|text| day(text)).collect()
    };

    refuse_days(&stores.postgres).await;
    let consumer = Arc::new(LinkConsumer::call_lines());
    let pass = settle_sessions(&stores, &consumer, tenant, &[session]).await;
    assert!(
        matches!(
            pass,
            Err(PassError::LinkUnits {
                last_error: LinkUnitError::StoreSessions(StoreSessionsError::QueueDays(_)),
                ..
            })
        ),
        "the days fail: {pass:?}"
    );
    assert_eq!(
        line_days().await,
        [day("2026-11-01"), day("2026-11-20")],
        "the superseded batch stays"
    );

    execute_as_owner(&stores.postgres, "DROP TRIGGER refuse_days ON link_queue").await;
    consumer
        .settle(&stores, &settle_at_once())
        .await
        .expect("settles");
    assert_eq!(
        queued_days(&stores.postgres, tenant).await,
        [
            days("2026-11-02", "2026-11-08"),
            days("2026-11-21", "2026-11-27")
        ]
        .concat()
    );
    assert_eq!(line_days().await, [day("2026-11-20")]);
}

// A bulk batch whose days fail to queue stores each of its sessions again alone, and the bulk
// fails with the queue's error once the rest are stored. No delete runs, so every batch stays,
// and the sessions' next batch reads their days and queues them.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_bulk_whose_days_fail_to_queue_keeps_its_batches_for_the_next() {
    let database = DedicatedDatabase::new("thresholds-bulk-fails");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let sessions = [(); 2].map(|()| SessionId::from_bytes(random().to_be_bytes()));
    for (session, ts) in sessions
        .into_iter()
        .zip(["2026-11-01 12:00:00", "2026-11-20 12:00:00"])
    {
        client
            .query(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness) \
                 SELECT {tenant:UUID}, unhex({session:String}), {ts:DateTime64(9)}, \
                    'claude-code.transcript', 'claude-code'",
            )
            .param("tenant", tenant.to_string())
            .param("session", session.to_string())
            .param("ts", ts)
            .execute()
            .await
            .expect("writes the session");
        write_timed_tool_call(&client, tenant, session, ts).await;
    }
    let generation_count = async || -> u64 {
        client
            .query(
                "SELECT uniqExact(generation) FROM core_session_step \
                 WHERE tenant_id = {tenant:UUID}",
            )
            .param("tenant", tenant.to_string())
            .fetch_one()
            .await
            .expect("reads the steps")
    };

    refuse_days(&stores.postgres).await;
    let steps = Arc::new(LinkConsumer::session_steps());
    let bulk = steps.store_in_bulk(&stores).await.ended;
    assert!(
        matches!(
            bulk,
            Err(StoreBulkError::Store {
                failed_count: 2,
                source: StoreSessionsError::QueueDays(_),
                ..
            })
        ),
        "each session fails alone: {bulk:?}"
    );
    assert_eq!(
        generation_count().await,
        3,
        "the two sessions' batch and each one's own stay"
    );

    execute_as_owner(&stores.postgres, "DROP TRIGGER refuse_days ON link_queue").await;
    let pass = settle_sessions(&stores, &steps, tenant, &sessions).await;
    assert_eq!(pass.expect("settles"), Progress::Idle);
    assert_eq!(
        queued_days(&stores.postgres, tenant).await,
        [
            days("2026-11-02", "2026-11-08"),
            days("2026-11-21", "2026-11-27")
        ]
        .concat()
    );
}

// The consumer's first pass of a UTC date queues every day from the day after the tenant's first
// call through tomorrow and stores them at once; a later pass that date queues none. A day's
// newer batch replaces the older one, and a day with fewer than 20 timed calls in its week stores
// a header with no row.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_first_pass_of_a_date_stores_every_day_and_a_newer_batch_replaces_a_days() {
    let database = DedicatedDatabase::new("thresholds-days");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random().to_be_bytes());
    // A week back, so the day after the calls' week is tomorrow, which every first pass queues.
    let today = link::now().date_naive();
    let first = today - TimeDelta::days(7);
    let first_ts = format!("{first} 12:00:00");
    write_timed_calls(&client, tenant, session, &first_ts, 20).await;
    store_call_lines(&stores, tenant, session).await;
    let consumer = Arc::new(LinkConsumer::slow_thresholds());
    let config = ServerConfig::default();

    assert_eq!(
        consumer.settle(&stores, &config).await.expect("settles"),
        Progress::Idle
    );
    let week: Vec<NaiveDate> = first
        .iter_days()
        .skip(1)
        .take(SLOW_THRESHOLD_WINDOW_DAYS)
        .collect();
    for &stored in &week {
        let (rows, headers) = stored_day(&client, tenant, stored).await;
        assert_eq!(headers, 1, "{stored} has a header");
        assert_eq!(rows.len(), 1, "{stored}: the 20 calls' threshold");
    }
    assert_eq!(queued_days(&stores.postgres, tenant).await, []);

    // A later pass that date queues no day, so it stores none.
    consumer.settle(&stores, &config).await.expect("settles");
    let next = first + TimeDelta::days(1);
    let (rows, headers) = stored_day(&client, tenant, next).await;
    assert_eq!((rows.len(), headers), (1, 1));

    // A 21st call's batch queues its days; once due, the newer batch replaces the older.
    write_timed_calls(&client, tenant, session, &first_ts, 1).await;
    let covered = store_call_lines(&stores, tenant, session).await;
    stores
        .postgres
        .enqueue_days(
            &SLOW_THRESHOLDS_ID,
            SLOW_THRESHOLDS_VERSION,
            tenant,
            &covered
                .iter()
                .map(|&covered| covered + TimeDelta::days(1))
                .collect(),
            link::now(),
            true,
        )
        .await
        .expect("queues the day");
    consumer.settle(&stores, &config).await.expect("settles");
    let (rows, headers) = stored_day(&client, tenant, next).await;
    assert_eq!(headers, 2);
    assert_eq!(
        rows.iter().map(|&(samples, _)| samples).collect::<Vec<_>>(),
        [21],
        "the older batch is deleted"
    );

    // The day after the week, tomorrow, holds a header and no threshold.
    assert_eq!(
        stored_day(&client, tenant, today + TimeDelta::days(1)).await,
        (Vec::new(), 1)
    );
    let thin = first;
    stores
        .postgres
        .enqueue_days(
            &SLOW_THRESHOLDS_ID,
            SLOW_THRESHOLDS_VERSION,
            tenant,
            &[thin].into(),
            link::now(),
            true,
        )
        .await
        .expect("queues the day");
    consumer.settle(&stores, &config).await.expect("settles");
    assert_eq!(
        stored_day(&client, tenant, thin).await,
        (Vec::new(), 1),
        "no call counts toward its own day"
    );
}

// A pass's days that lie far apart store in statements whose days each span under a month, so
// no statement reads the calls of the whole history between them: each run's days share the
// generation their statement drew. A run's last day lies 30 days after its first at most, so the
// next day after it starts a run of its own.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_stores_days_far_apart_by_one_statement_per_month_long_run() {
    let database = DedicatedDatabase::new("thresholds-runs");
    let stores = Arc::new(stores_on((*database).clone()).await);
    let client = client_on(&database);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let runs = [
        days("2026-01-01", "2026-01-03"),
        vec![day("2026-03-01"), day("2026-03-31")],
        vec![day("2026-04-01")],
    ];
    stores
        .postgres
        .enqueue_days(
            &SLOW_THRESHOLDS_ID,
            SLOW_THRESHOLDS_VERSION,
            tenant,
            &runs.concat().into_iter().collect(),
            link::now(),
            true,
        )
        .await
        .expect("queues the days");
    let consumer = Arc::new(LinkConsumer::slow_thresholds());
    assert_eq!(
        consumer
            .settle(&stores, &ServerConfig::default())
            .await
            .expect("settles"),
        Progress::Idle
    );

    let mut by_generation: BTreeMap<u64, Vec<NaiveDate>> = BTreeMap::new();
    for stored in runs.concat() {
        let generation: u64 = client
            .query(
                "SELECT generation FROM core_link WHERE tenant_id = {tenant:UUID} \
                 AND linker = {linker:String} AND kind = 'batch' \
                 AND unit = toFixedString({day:String}, 16)",
            )
            .param("tenant", tenant.to_string())
            .param("linker", SLOW_THRESHOLDS_ID.as_str())
            .param("day", stored.to_string())
            .fetch_one()
            .await
            .expect("reads the header");
        by_generation.entry(generation).or_default().push(stored);
    }
    assert_eq!(by_generation.into_values().collect::<Vec<_>>(), runs);
}

// The link queue keeps a day apart from the units: the linker path's due read never returns one,
// and the days' due read returns no unit, under the same consumer.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_day_entry_never_goes_down_the_linker_path() {
    let database = DedicatedDatabase::new("thresholds-apart");
    let stores = stores_on((*database).clone()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random().to_be_bytes());
    stores
        .postgres
        .enqueue_days(
            &SLOW_THRESHOLDS_ID,
            SLOW_THRESHOLDS_VERSION,
            tenant,
            &[day("2026-11-01")].into(),
            link::now(),
            true,
        )
        .await
        .expect("queues the day");
    let unit = Enqueue {
        tenant_id: tenant,
        unit: Unit::Session(session),
        seen_at: link::now(),
        ended: true,
    };
    stores
        .postgres
        .enqueue(
            &SLOW_THRESHOLDS_ID,
            SLOW_THRESHOLDS_VERSION,
            CursorPass::Live,
            &[unit],
        )
        .await
        .expect("queues the unit");

    let units: Vec<Unit> = queue(
        &stores.postgres,
        &SLOW_THRESHOLDS_ID,
        SLOW_THRESHOLDS_VERSION,
    )
    .await
    .into_iter()
    .map(|entry| entry.unit())
    .collect();
    assert_eq!(units, [Unit::Session(session)]);
    assert_eq!(
        queued_days(&stores.postgres, tenant).await,
        [day("2026-11-01")]
    );
}

/// Writes a stored call line of `tenant`, of a session of its own, 2 days before today, as the
/// call lines consumer would, and returns the days queuing every day queues for it: from the day
/// after it through tomorrow.
pub(super) async fn write_a_recent_call_line(
    client: &clickhouse::Client,
    tenant: TenantId,
) -> Vec<NaiveDate> {
    let today = link::now().date_naive();
    let day = today - TimeDelta::days(2);
    client
        .query(
            "INSERT INTO core_llm_call_line (tenant_id, session_id, llm_call_id, line, ts) \
             SELECT {tenant:UUID}, toFixedString(unhex({session:String}), 16), \
                toFixedString(unhex({call:String}), 16), 1, {day:Date}",
        )
        .param("tenant", tenant.to_string())
        .param("session", format!("{:032x}", random()))
        .param("call", format!("{:032x}", random()))
        .param("day", day.to_string())
        .execute()
        .await
        .expect("writes a call line");
    day.iter_days()
        .skip(1)
        .take_while(|&next| next <= today + TimeDelta::days(1))
        .collect()
}

// Every day of every tenant with a stored call is queued, as a purge or replay ends, from the
// day after its first call through tomorrow, each due at once.
#[tokio::test]
#[ignore = "needs the services"]
async fn queuing_every_day_spans_each_tenants_calls_through_tomorrow() {
    let database = DedicatedDatabase::new("thresholds-every-day");
    let stores = stores_on((*database).clone()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    let session = SessionId::from_bytes(random().to_be_bytes());
    write_timed_calls(
        &client_on(&database),
        tenant,
        session,
        "2026-11-01 12:00:00",
        1,
    )
    .await;
    store_call_lines(&stores, tenant, session).await;

    let now = Utc
        .with_ymd_and_hms(2026, 11, 5, 23, 0, 0)
        .single()
        .expect("a valid time");
    queue_every_day(&stores, now).await.expect("queues");
    assert_eq!(
        queued_days(&stores.postgres, tenant).await,
        days("2026-11-02", "2026-11-06")
    );
}

// A tenant whose only timed calls are tool-call steps has its days queued from them, as a
// tenant's call lines do.
#[tokio::test]
#[ignore = "needs the services"]
async fn queuing_every_day_spans_a_tenants_tool_call_steps() {
    let database = DedicatedDatabase::new("thresholds-step-days");
    let stores = stores_on((*database).clone()).await;
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    client_on(&database)
        .query(
            "INSERT INTO core_session_step (tenant_id, session_id, event_id, ts, kind) \
             SELECT {tenant:UUID}, unhex({session:String}), unhex({step:String}), \
               '2026-11-01 12:00:00', 'tool_call'",
        )
        .param("tenant", tenant.to_string())
        .param("session", format!("{:032x}", random()))
        .param("step", format!("{:032x}", random()))
        .execute()
        .await
        .expect("writes a tool-call step");

    let now = Utc
        .with_ymd_and_hms(2026, 11, 5, 23, 0, 0)
        .single()
        .expect("a valid time");
    queue_every_day(&stores, now).await.expect("queues");
    assert_eq!(
        queued_days(&stores.postgres, tenant).await,
        days("2026-11-02", "2026-11-06")
    );
}

// A stray call at the epoch queues its own week alone, not every day since, and a day that holds
// a stored threshold is queued though no call is left in its window, so its thresholds go too.
#[tokio::test]
#[ignore = "needs the services"]
async fn queuing_every_day_skips_the_days_no_call_or_threshold_reaches() {
    let database = DedicatedDatabase::new("thresholds-call-days");
    let stores = stores_on((*database).clone()).await;
    let client = client_on(&database);
    let tenant = TenantId::from_uuid(Uuid::from_u128(random()));
    for ts in ["1970-01-01 12:00:00", "2026-11-01 12:00:00"] {
        let session = SessionId::from_bytes(random().to_be_bytes());
        write_timed_calls(&client, tenant, session, ts, 1).await;
        store_call_lines(&stores, tenant, session).await;
    }
    client
        .query(
            "INSERT INTO core_slow_threshold (tenant_id, day, kind, name, p95_ms, samples) \
             VALUES ({tenant:UUID}, '2026-10-20', 'model', 'm', 100, 20)",
        )
        .param("tenant", tenant.to_string())
        .execute()
        .await
        .expect("writes a threshold");

    let now = Utc
        .with_ymd_and_hms(2026, 11, 5, 23, 0, 0)
        .single()
        .expect("a valid time");
    queue_every_day(&stores, now).await.expect("queues");
    let expected: Vec<NaiveDate> = [
        days("1970-01-02", "1970-01-08"),
        vec![day("2026-10-20")],
        days("2026-11-02", "2026-11-06"),
    ]
    .concat();
    assert_eq!(queued_days(&stores.postgres, tenant).await, expected);
}
