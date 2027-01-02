//! What a file written anew does to the records of its earlier content.

use scry_pipeline::{ClosedReading, LineFile, REPLACED_RULE, ReadingId, ReplacedReading, envelope};
use scry_store::{FileRange, RAW_READ_BUDGET_BYTES, ReadTimes};

use super::*;

const HOST: Uuid = Uuid::from_u128(7);
const FILE_ID: &str = "1:2:3";
const PATH: &str = "/work/a.jsonl";

/// The stores with the harness's scans and a runner that follow the same files, as a server's do.
struct Files {
    r: Replaying,
    harness: Arc<dyn Harness>,
    runner: Runner,
}

/// What an agent sent.
#[derive(Clone, Debug)]
enum Sent<'a> {
    /// Lines of the file, as one block: the reading they belong to, the second they were read at
    /// and each one's offset and body.
    Lines(Option<ReadingId>, i64, &'a [(u64, &'a str)]),
    Closed(ClosedReading),
}

const fn reading(id: u128) -> ReadingId {
    ReadingId::from_uuid(Uuid::from_u128(id))
}

/// The file's first reading, up to `end`.
fn first(end: u64) -> ReplacedReading {
    ReplacedReading {
        file: LineFile::FileId(FILE_ID.into()),
        reading: None,
        end,
    }
}

/// The reading `id`, begun at second `began`, of `lines` lines before `bytes`, in place of
/// `replaces`.
fn closed(
    id: u128,
    began: u64,
    (lines, bytes): (u64, u64),
    replaces: &[ReplacedReading],
) -> ClosedReading {
    ClosedReading {
        reading: reading(id),
        stream: EventsHarness::stream(),
        lines,
        bytes,
        began_unix_nanos: began * 1_000_000_000,
        replaces: replaces.into(),
    }
}

impl Files {
    async fn new(label: &str) -> Self {
        let r = Replaying::new(label).await;
        let harness = events_harness(1);
        r.start(&harness).await;
        let runner = runner(&harness);
        Self { r, harness, runner }
    }

    /// Stores what the agent sent.
    async fn store(&self, sent: &Sent<'_>) {
        let insert = "INSERT INTO raw_otel_logs \
            (Timestamp, EventName, ResourceAttributes, LogAttributes, Body) ";
        let client = client_on(&self.r.database);
        let (query, stream) = match sent {
            Sent::Lines(of, read_at, lines) => {
                let (offsets, bodies): (Vec<u64>, Vec<&str>) = lines.iter().copied().unzip();
                let query = client
                    .query(&format!(
                        "{insert} SELECT toDateTime64({{read_at:Int64}}, 9), '', \
                            map('scry.tenant_id', {{tenant:String}}, 'scry.host', {{host:String}}, \
                                'scry.stream', {{stream:String}}), \
                            mapFilter((k, v) -> v != '', map('scry.file', {{path:String}}, \
                                'scry.file_id', {{file_id:String}}, \
                                'scry.offset', toString(line.1), \
                                'scry.reading', {{reading:String}})), line.2 \
                         FROM (SELECT arrayJoin(arrayZip( \
                            {{offsets:Array(UInt64)}}, {{bodies:Array(String)}})) AS line)"
                    ))
                    .param("read_at", read_at)
                    .param("path", PATH)
                    .param("file_id", FILE_ID)
                    .param("reading", of.map_or_else(String::new, |id| id.to_string()))
                    .param("offsets", &offsets)
                    .param("bodies", &bodies);
                (query, EventsHarness::stream().to_string())
            }
            Sent::Closed(closed) => {
                let query = client
                    .query(&format!(
                        "{insert} SELECT now64(9), {{event:String}}, \
                            map('scry.tenant_id', {{tenant:String}}, 'scry.host', {{host:String}}, \
                                'scry.stream', {{stream:String}}), map(), {{body:String}}"
                    ))
                    .param("event", envelope::READING_CLOSED)
                    .param("body", serde_json::to_string(closed).expect("serializes"));
                (query, envelope::AGENT_STREAM.to_owned())
            }
        };
        query
            .param("tenant", self.r.tenant.to_string())
            .param("host", HOST.to_string())
            .param("stream", stream)
            .execute()
            .await
            .expect("inserts");
    }

    /// Runs the scans until each is idle.
    async fn scan(&self) {
        let scans: Vec<Scan> = Scan::for_harness(&self.harness, &self.r.live, blocks(8))
            .into_iter()
            .map(|scan| scan.with_readings(self.runner.readings()))
            .collect();
        self.r
            .run_scans(
                &scans,
                &ExtId::from(&self.harness.def().kind),
                &self.harness.storage_normalizers(),
            )
            .await;
    }

    /// Runs the runner until it finds nothing to do, files written anew included.
    async fn look(&self) {
        self.runner
            .replace_records(&self.r.stores)
            .await
            .expect("looks at the files");
        self.r.replay(&self.runner).await;
    }

    async fn take(&self, sent: &[Sent<'_>]) {
        for sent in sent {
            self.store(sent).await;
            self.scan().await;
            self.look().await;
        }
    }

    /// The bodies of the stored lines, each with the reading it is marked as replaced by.
    async fn stored(&self) -> Vec<(String, String)> {
        client_on(&self.r.database)
            .query(
                "SELECT Body, LogAttributes['scry.replaced'] FROM raw_otel_logs \
                 WHERE tenant_id = {tenant:UUID} AND stream = {stream:String} ORDER BY ALL",
            )
            .param("tenant", self.r.tenant.to_string())
            .param("stream", EventsHarness::stream().as_str())
            .fetch_all()
            .await
            .expect("reads raw")
    }

    /// How many records of session `name` its page says no longer count.
    async fn replaced_count(&self, name: &str) -> u64 {
        let (tenant, session) = (self.r.tenant, EventsHarness::session(name));
        let rule = REPLACED_RULE.name.as_str();
        let query =
            scry_feature_sessions::skipped_records(TenantId::from_uuid(tenant), session, rule);
        // The server's own reader sees only the install's tenant.
        client_on(&self.r.database)
            .query(query.sql())
            .param("tenant_id", tenant.to_string())
            .param("session_id", session.to_string())
            .param("rule", rule)
            .fetch_one()
            .await
            .expect("reads the count")
    }
}

const OLD: &[(u64, &str)] = &[(0, "a:1:one"), (8, "a:2:two"), (16, "b:1:kept")];
const NEW: &[(u64, &str)] = &[(0, "a:1:one"), (8, "a:3:three")];

#[tokio::test]
#[ignore = "needs the services"]
async fn the_records_of_a_file_written_anew_count_no_more_once_its_new_content_is_stored() {
    let f = Files::new("replaced").await;
    let id = reading(1).to_string();
    f.take(&[
        Sent::Lines(None, 1, OLD),
        Sent::Lines(Some(reading(1)), 3, NEW),
    ])
    .await;
    assert_eq!(
        f.r.titles("a").await,
        ["v1:one", "v1:three", "v1:two"],
        "nothing is replaced before the agent said that it read the file whole"
    );

    f.take(&[Sent::Closed(closed(1, 2, (2, 16), &[first(24)]))])
        .await;
    let check = async || {
        assert_eq!(f.r.titles("a").await, ["v1:one", "v1:three"]);
        assert_eq!(
            f.r.titles("b").await,
            ["v1:kept"],
            "the new content holds no line of it"
        );
        assert_eq!(f.replaced_count("a").await, 2);
        assert_eq!(f.replaced_count("b").await, 0);
        let none = String::new();
        assert_eq!(
            f.stored().await,
            [
                ("a:1:one".to_owned(), none.clone()),
                ("a:1:one".to_owned(), id.clone()),
                ("a:2:two".to_owned(), id.clone()),
                ("a:3:three".to_owned(), none.clone()),
                ("b:1:kept".to_owned(), none.clone()),
            ],
            "every record stays stored"
        );
    };
    check().await;

    // A rebuild of everything gives the same answer.
    f.r.start_owner(&ExtId::from(&f.harness.def().kind)).await;
    f.r.replay(&f.runner).await;
    check().await;

    // A link rule reads only the lines that count.
    let blocks = BlockRange::new(1, block_max(&f.r.stores.clickhouse, LOGS).await)
        .expect("a range of blocks");
    let lines =
        f.r.stores
            .clickhouse
            .read_raw_file_range(
                TenantId::from_uuid(f.r.tenant),
                &FileRange {
                    stream: &EventsHarness::stream(),
                    paths: &[PATH.parse().expect("a valid path")],
                    offsets: 0..=8,
                },
                &ReadTimes::Any,
                blocks,
                RAW_READ_BUDGET_BYTES,
            )
            .await
            .expect("reads the lines")
            .expect("fits");
    assert_eq!(lines.records.len(), 2);

    // Deleting the session deletes its replaced records too.
    f.r.stores
        .postgres
        .start_session_purge(
            TenantId::from_uuid(f.r.tenant),
            &f.harness.def().kind,
            EventsHarness::session("a"),
            "test",
        )
        .await
        .expect("starts the purge");
    f.r.replay(&f.runner).await;
    assert_eq!(
        f.stored().await,
        [("b:1:kept".to_owned(), String::new())],
        "no replaced record outlives its session"
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_order_the_records_arrive_in_changes_nothing() {
    let old: [&[(u64, &str)]; 2] = [&OLD[..1], &OLD[1..]];
    let new: [&[(u64, &str)]; 2] = [&NEW[..1], &NEW[1..]];
    let sent = [
        Sent::Lines(None, 1, old[0]),
        Sent::Lines(None, 1, old[1]),
        Sent::Lines(Some(reading(1)), 3, new[0]),
        Sent::Lines(Some(reading(1)), 3, new[1]),
        Sent::Closed(closed(1, 2, (2, 16), &[first(24)])),
    ];
    for order in [
        [4, 0, 1, 2, 3],
        [2, 4, 3, 0, 1],
        [3, 1, 4, 0, 2],
        [0, 4, 2, 3, 1],
    ] {
        let f = Files::new("replaced-order").await;
        let sent = order.map(|at: usize| sent[at].clone());
        f.take(&sent).await;
        // Everything arrives a second time, as after an answer the agent never got.
        f.take(&sent).await;
        assert_eq!(
            f.r.titles("a").await,
            ["v1:one", "v1:three"],
            "arriving as {order:?}"
        );
        assert_eq!(f.r.titles("b").await, ["v1:kept"], "arriving as {order:?}");
    }
}

// As when an agent lost its cursors and its clock went back, so it read later content under the same
// name and at an earlier time.
#[tokio::test]
#[ignore = "needs the services"]
async fn records_count_again_once_a_late_one_shows_that_their_name_held_two_contents() {
    let f = Files::new("replaced-twice-named").await;
    f.take(&[
        Sent::Lines(None, 1, OLD),
        Sent::Lines(Some(reading(1)), 3, NEW),
        Sent::Closed(closed(1, 2, (2, 16), &[first(24)])),
    ])
    .await;
    assert_eq!(f.r.titles("a").await, ["v1:one", "v1:three"]);

    f.take(&[Sent::Lines(None, 1, &[(8, "a:7:seven")])]).await;
    assert_eq!(
        f.r.titles("a").await,
        ["v1:one", "v1:seven", "v1:three", "v1:two"]
    );
    assert_eq!(f.replaced_count("a").await, 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_file_replaces_nothing_while_a_line_of_it_is_missing() {
    let f = Files::new("replaced-missing").await;
    f.take(&[
        Sent::Lines(None, 1, OLD),
        Sent::Lines(Some(reading(1)), 3, &NEW[..1]),
        Sent::Closed(closed(1, 2, (2, 16), &[first(24)])),
    ])
    .await;
    let poll = async || {
        while f.runner.poll(&f.r.stores).await.expect("polls") == Progress::Advanced {}
    };
    poll().await;
    assert_eq!(f.r.titles("a").await, ["v1:one", "v1:two"]);

    // The missing line has the runner look again at its next poll.
    f.store(&Sent::Lines(Some(reading(1)), 3, &NEW[1..])).await;
    f.scan().await;
    poll().await;
    assert_eq!(f.r.titles("a").await, ["v1:one", "v1:three"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn marks_wait_for_another_servers_pass_and_for_a_pending_rewrite_of_raw() {
    let f = Files::new("replaced-rewrite").await;
    f.take(&[
        Sent::Lines(None, 1, OLD),
        Sent::Lines(Some(reading(1)), 3, NEW),
    ])
    .await;
    f.store(&Sent::Closed(closed(1, 2, (2, 16), &[first(24)])))
        .await;
    let marked = async || {
        let stored = f.stored().await;
        stored.iter().filter(|(_, by)| !by.is_empty()).count()
    };

    let postgres = &f.r.stores.postgres;
    let held = postgres.lock_replay_pass().await.expect("holds");
    let mut look = std::pin::pin!(f.runner.replace_records(&f.r.stores));
    tokio::select! {
        result = &mut look => panic!("looked during another pass: {result:?}"),
        () = wait_for_blocked_advisory_lock(postgres) => {}
    }
    let tables = ["raw_otel_logs"];
    compaction::set_merges(&f.r, "STOP", &tables).await;
    client_on(&f.r.database)
        .query("ALTER TABLE raw_otel_logs APPLY DELETED MASK")
        .execute()
        .await
        .expect("submits the rewrite");
    held.release().await.expect("releases");

    // A look that doesn't wait for the rewrite marks within the second.
    let looked = tokio::time::timeout(Duration::from_secs(1), &mut look).await;
    assert!(looked.is_err(), "the marks wait: {looked:?}");
    assert_eq!(marked().await, 0);
    compaction::set_merges(&f.r, "START", &tables).await;
    look.await.expect("marks");
    assert_eq!(marked().await, 2);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_look_that_ended_after_its_marks_is_finished_by_the_next_server() {
    let mut f = Files::new("replaced-crash").await;
    f.take(&[
        Sent::Lines(None, 1, OLD),
        Sent::Lines(Some(reading(1)), 3, NEW),
    ])
    .await;
    f.store(&Sent::Closed(closed(1, 2, (2, 16), &[first(24)])))
        .await;
    let Stores {
        clickhouse,
        postgres,
    } = &*f.r.stores;
    let arrived = clickhouse.read_arrived_readings(None).await.expect("reads");
    let [stored] = &*postgres.add_readings(&arrived).await.expect("stores") else {
        panic!("one reading arrived");
    };
    client_on(&f.r.database)
        .query(
            "UPDATE raw_otel_logs SET LogAttributes = \
                mapUpdate(LogAttributes, map('scry.replaced', {reading:String})) \
             WHERE tenant_id = {tenant:UUID} AND LogAttributes['scry.reading'] = '' \
                AND Body LIKE 'a:%'",
        )
        .param("reading", stored.reading.closed.reading.to_string())
        .param("tenant", f.r.tenant.to_string())
        .execute()
        .await
        .expect("marks");

    f.runner = runner(&f.harness);
    f.runner.load_readings(&f.r.stores).await.expect("loads");
    f.look().await;
    assert_eq!(f.r.titles("a").await, ["v1:one", "v1:three"]);

    // A record of the old content that arrives after the restart is replaced too.
    f.take(&[Sent::Lines(None, 1, &[(20, "a:4:late")])]).await;
    assert_eq!(f.r.titles("a").await, ["v1:one", "v1:three"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn each_rewrite_of_a_file_replaces_every_reading_before_it() {
    let f = Files::new("replaced-again").await;
    let second = ReplacedReading {
        reading: Some(reading(1)),
        ..first(16)
    };
    f.take(&[
        Sent::Lines(None, 1, OLD),
        Sent::Lines(Some(reading(1)), 3, NEW),
        Sent::Closed(closed(1, 2, (2, 16), &[first(24)])),
        Sent::Lines(Some(reading(2)), 5, &[(0, "a:5:five"), (9, "b:2:more")]),
        Sent::Closed(closed(2, 4, (2, 18), &[first(24), second])),
        // The file goes on.
        Sent::Lines(Some(reading(2)), 6, &[(18, "a:6:six")]),
    ])
    .await;
    assert_eq!(f.r.titles("a").await, ["v1:five", "v1:six"]);
    assert_eq!(
        f.r.titles("b").await,
        ["v1:more"],
        "the last content holds a line of it, so its older ones are gone"
    );
}
