//! Compaction after a replay against the dev stores: once a replay run has ended and no run is
//! unfinished, the replay pass rewrites the partitions its deletes left dead rows in, and a run
//! that starts meanwhile goes first. Without an ended run, it rewrites the partitions whose
//! superseded batches' patch parts are due, then deletes the superseded link batches once a day.

use scry_query::RelinkedCount;
use scry_schema::PipelineRangeRow;
use scry_store::SessionRule;
use scry_store::server::purge::{PartitionRewrite, PurgedTable, TablePartition};
use scry_store::server::replay::PatchedPartition;

use super::slow_thresholds::{queued_days, write_a_recent_call_line};
use super::*;

/// The tables whose dead rows [`dead_row_count`] counts.
const COUNTED_TABLES: [&str; 2] = [CoreTable::SessionEvent.as_str(), PipelineRangeRow::TABLE];

/// The [`mutation_count`] condition picking the pending rewrites of a partition.
const PENDING_REWRITES: &str = "command LIKE '(APPLY %' AND NOT is_done";

/// The [`mutation_count`] condition picking the link sweeps.
const LINK_SWEEPS: &str = "table = 'core_link' AND command LIKE '(DELETE WHERE %'";

/// How many of the tenant's rows of [`COUNTED_TABLES`] a replay's deletes left on disk, which a
/// reader no longer sees, until their partitions are rewritten.
async fn dead_row_count(r: &Replaying) -> u64 {
    let client = client_on(&r.database);
    let mut dead = 0;
    for table in COUNTED_TABLES {
        let sql = format!("SELECT count() FROM {table} WHERE tenant_id = {{tenant:UUID}}");
        let count = |query: clickhouse::query::Query| {
            query
                .param("tenant", r.tenant.to_string())
                .fetch_one::<u64>()
        };
        let on_disk = count(
            client
                .query(&sql)
                .with_setting("apply_patch_parts", "0")
                .with_setting("apply_deleted_mask", "0"),
        )
        .await
        .expect("counts the rows on disk");
        let live = count(client.query(&sql)).await.expect("counts the rows");
        dead += on_disk - live;
    }
    dead
}

/// How many ended runs wait to be compacted.
async fn uncompacted_count(r: &Replaying) -> usize {
    r.stores
        .postgres
        .read_uncompacted_replays()
        .await
        .expect("reads the runs")
        .len()
}

/// Stops or starts (`verb`) the merges of `tables` in `r`'s database, and with them their
/// mutations: a merge would drop dead rows without a compaction.
pub(super) async fn set_merges(r: &Replaying, verb: &str, tables: &[&str]) {
    let client = client_on(&r.database);
    for table in tables {
        let sql = format!("SYSTEM {verb} MERGES {}.{table}", r.database.as_str());
        client.query(&sql).execute().await.expect("sets the merges");
    }
}

/// How many of the mutations of `r`'s database meet `condition`, on `system.mutations`.
pub(super) async fn mutation_count(r: &Replaying, condition: &str) -> u64 {
    client_on(&r.database)
        .query(&format!(
            "SELECT count() FROM system.mutations WHERE database = currentDatabase() AND {condition}"
        ))
        .fetch_one::<u64>()
        .await
        .expect("reads the mutations")
}

/// Waits until `condition` holds of `r`'s mutations, for at most a minute.
async fn wait_for_mutations(r: &Replaying, condition: &str) {
    tokio::time::timeout(Duration::from_secs(60), async {
        while mutation_count(r, condition).await == 0 {
            // test-wait: poll mutation progress for at most a minute.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the mutations reach the state");
}

/// Replays session `a` of `r` with version 1, ending its run uncompacted with dead rows on disk,
/// and stops the merges, and with them the mutations, of the table of the first partition the
/// compaction rewrites. Returns version 1, its runner and that partition.
async fn session_replayed(r: &Replaying) -> (Arc<dyn Harness>, Runner, TablePartition) {
    let v1 = events_harness(1);
    r.insert(&["a:1:first"]).await;
    r.normalize(&v1).await;
    r.start_session(&v1, "a").await;
    let runner = runner(&v1);
    assert_eq!(
        runner.pass(&r.stores).await.expect("replays"),
        Progress::Advanced
    );
    let first = r
        .stores
        .clickhouse
        .read_partitions_with_dead_rows()
        .await
        .expect("reads the partitions")
        .pop_first()
        .expect("a partition with dead rows");
    set_merges(r, "STOP", &[first.table.as_str()]).await;
    (v1, runner, first)
}

/// Runs a pass of `runner`, starting a run of session `a` once the compaction's first rewrite is
/// pending, and needs the pass to return within a minute.
async fn pass_a_run_interrupts(r: &Replaying, v1: &Arc<dyn Harness>, runner: &Runner) {
    let start_run = async {
        wait_for_mutations(r, PENDING_REWRITES).await;
        r.start_session(v1, "a").await;
    };
    let (passed, ()) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(60), runner.pass(&r.stores)),
        start_run
    );
    passed
        .expect("the pass stops waiting for the rewrite")
        .expect("replays");
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_pass_after_a_replay_run_ends_rewrites_its_dead_rows_away() {
    let r = Replaying::new("compact").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first", "b:1:second"]).await;
    r.normalize(&v1).await;
    let v2 = events_harness(2);
    r.start(&v2).await;
    // A call no replayed session holds, whose slow thresholds the compaction queues.
    let tenant = TenantId::from_uuid(r.tenant);
    let every_day = write_a_recent_call_line(&client_on(&r.database), tenant).await;

    // One pass replays the run's one batch and ends it, leaving dead rows on disk.
    set_merges(&r, "STOP", &COUNTED_TABLES).await;
    let runner = runner(&v2);
    assert_eq!(
        runner.pass(&r.stores).await.expect("replays"),
        Progress::Advanced
    );
    assert_eq!(uncompacted_count(&r).await, 1);
    assert_eq!(queued_days(&r.stores.postgres, tenant).await, []);
    assert!(
        dead_row_count(&r).await > 0,
        "the swap's deletes leave dead rows"
    );
    set_merges(&r, "START", &COUNTED_TABLES).await;

    r.replay(&runner).await;
    assert_eq!(dead_row_count(&r).await, 0);
    assert_eq!(uncompacted_count(&r).await, 0);
    assert_eq!(
        queued_days(&r.stores.postgres, tenant).await,
        every_day,
        "the replay's end queues every day's slow thresholds"
    );
    assert_eq!(r.titles("a").await, ["v2:first"]);
    assert_eq!(r.titles("b").await, ["v2:second"]);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn compaction_waits_while_another_run_is_unfinished() {
    let r = Replaying::new("compact-wait").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first"]).await;
    r.normalize(&v1).await;
    set_merges(&r, "STOP", &COUNTED_TABLES).await;
    r.start_session(&v1, "a").await;
    assert_eq!(
        runner(&v1).pass(&r.stores).await.expect("replays"),
        Progress::Advanced
    );

    // A version bump's steps wait while a live pass that failed before its inserts keeps its
    // plan saved.
    r.insert(&["b:1:second"]).await;
    r.save_plan(&v1).await;
    let v2 = events_harness(2);
    r.start(&v2).await;
    let runner = runner(&v2);
    r.replay(&runner).await;
    assert!(dead_row_count(&r).await > 0, "nothing is compacted");
    assert_eq!(uncompacted_count(&r).await, 1);
    // A sweep submitted while a step deletes link batches could bring them back.
    assert_eq!(mutation_count(&r, LINK_SWEEPS).await, 0);
    set_merges(&r, "START", &COUNTED_TABLES).await;

    r.normalize(&v2).await;
    r.replay(&runner).await;
    assert_eq!(dead_row_count(&r).await, 0);
    assert_eq!(uncompacted_count(&r).await, 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn compaction_stops_waiting_for_its_rewrite_once_a_run_starts() {
    let r = Replaying::new("compact-stop").await;
    let (v1, runner, first) = session_replayed(&r).await;

    pass_a_run_interrupts(&r, &v1, &runner).await;
    assert_eq!(
        mutation_count(&r, PENDING_REWRITES).await,
        1,
        "the rewrite is left pending"
    );
    let rewritten: Vec<String> = client_on(&r.database)
        .query(
            "SELECT DISTINCT table FROM system.mutations \
             WHERE database = currentDatabase() AND command LIKE '(APPLY %'",
        )
        .fetch_all()
        .await
        .expect("reads the mutations");
    assert_eq!(rewritten, [first.table.to_string()]);
    // The first run's compaction stopped, and the second, which the same pass replayed, ended
    // after it.
    assert_eq!(uncompacted_count(&r).await, 2);
    set_merges(&r, "START", &[first.table.as_str()]).await;
}

// The rewrite left pending may predate the second run's deletes, so it can't stand in for the
// rewrite of that run's rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_later_pass_waits_for_a_rewrite_left_pending_then_submits_its_own() {
    let r = Replaying::new("compact-left").await;
    let (v1, runner, first) = session_replayed(&r).await;
    pass_a_run_interrupts(&r, &v1, &runner).await;

    let mut polls = runner.mutation_polls.subscribe();
    let before = *polls.borrow();
    let start_merges = async {
        polls
            .wait_for(|count| *count >= before + 3)
            .await
            .expect("the runner polls");
        assert_eq!(
            mutation_count(&r, PENDING_REWRITES).await,
            1,
            "nothing is submitted beside the pending rewrite"
        );
        set_merges(&r, "START", &[first.table.as_str()]).await;
    };
    tokio::time::timeout(Duration::from_secs(60), async {
        let (passed, ()) = tokio::join!(runner.pass(&r.stores), start_merges);
        passed.expect("replays");
    })
    .await
    .expect("the pass polls the pending rewrite and compacts");

    let first_rewrite_count = client_on(&r.database)
        .query(
            "SELECT count() FROM system.mutations WHERE database = currentDatabase() \
             AND table = {table:String} AND command = {command:String}",
        )
        .param("table", first.table.as_str())
        .param(
            "command",
            format!(
                "(APPLY PATCHES IN PARTITION ID '{}')",
                first.partition.as_str()
            ),
        )
        .fetch_one::<u64>()
        .await
        .expect("reads the mutations");
    assert_eq!(first_rewrite_count, 2);
    assert_eq!(uncompacted_count(&r).await, 0);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn compaction_submits_no_rewrite_once_a_run_has_started() {
    let r = Replaying::new("compact-submit").await;
    let (v1, runner, first) = session_replayed(&r).await;
    let mut polls = runner.mutation_polls.subscribe();
    tokio::time::timeout(Duration::from_secs(60), async {
        let mut pass = std::pin::pin!(runner.pass(&r.stores));
        tokio::select! {
            result = &mut pass => panic!("pass ended before the pending rewrite: {result:?}"),
            poll = polls.changed() => poll.expect("the runner saw the pending rewrite"),
        }
        // Leave the pass suspended between polls until the new run has started.
        wait_for_mutations(&r, PENDING_REWRITES).await;
        set_merges(&r, "START", &[first.table.as_str()]).await;
        wait_for_mutations(&r, "command LIKE '(APPLY PATCHES%' AND is_done").await;
        r.start_session(&v1, "a").await;
        pass.await.expect("replays");
    })
    .await
    .expect("the pass ends");

    assert_eq!(
        mutation_count(&r, "command LIKE '(APPLY DELETED MASK%'").await,
        0,
        "no rewrite starts after a run has"
    );
    assert_eq!(uncompacted_count(&r).await, 2);
}

// One left pending when the compaction stopped waiting for it, which then failed, would fail a
// purge's rewrite, which waits for every mutation, until killed.
#[tokio::test]
#[ignore = "needs the services"]
async fn each_pass_kills_a_failed_compaction_mutation_while_a_run_is_unfinished() {
    let r = Replaying::new("compact-kill").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first"]).await;
    r.normalize(&v1).await;
    let client = client_on(&r.database);
    for sql in [
        // An index whose expression throws on the value the update writes, so applying the
        // update's patch part fails.
        "CREATE TABLE refusing (p UInt8, x UInt64, v UInt64, \
           INDEX refuse throwIf(v = 5) TYPE minmax) \
         ENGINE = MergeTree PARTITION BY p ORDER BY x \
         SETTINGS enable_block_number_column = 1, enable_block_offset_column = 1",
        "INSERT INTO refusing SELECT number % 3, number, 0 FROM numbers(30)",
        "UPDATE refusing SET v = 5 WHERE p = 0",
        "ALTER TABLE refusing APPLY PATCHES IN PARTITION ID '0'",
    ] {
        client.query(sql).execute().await.expect("runs");
    }
    wait_for_mutations(&r, "latest_fail_reason != '' AND NOT is_done").await;

    r.start_session(&v1, "a").await;
    runner(&v1).pass(&r.stores).await.expect("replays");
    assert_eq!(mutation_count(&r, "NOT is_done").await, 0);
}

/// A table whose consumer deletes superseded batches, and the rows the test stores in it.
struct Superseded {
    table: PurgedTable,
    consumer: &'static LinkerId,
    version: u32,
    /// The columns keying a row within its session's batch, and the values the test writes them.
    key_columns: &'static str,
    key_values: &'static str,
    /// The partition the test's rows land in, by their `ts` of 2026-01-05, a Monday.
    partition: &'static str,
}

impl Superseded {
    fn all() -> [Self; 2] {
        [
            Self {
                table: PurgedTable::SessionStep,
                consumer: &SESSION_STEPS_ID,
                version: scry_query::SESSION_STEPS_VERSION,
                key_columns: "event_id",
                key_values: "MD5(concat(event_id, toString(number)))",
                partition: "20260105",
            },
            Self {
                table: PurgedTable::CallLine,
                consumer: &CALL_LINES_ID,
                version: scry_query::CALL_LINES_VERSION,
                key_columns: "llm_call_id, line",
                key_values: "MD5(concat(event_id, toString(number))), 0",
                partition: "202601",
            },
        ]
    }

    /// A rule writing ten rows of the table at `ts` for each session, in place of its consumer's.
    fn ten_rows_rule(&self, ts: &str) -> String {
        let Self {
            table,
            key_columns,
            key_values,
            ..
        } = self;
        format!(
            "INSERT INTO {table} (tenant_id, session_id, linker_version, generation, ts, \
               {key_columns}) \
             SELECT {{tenant_id:UUID}}, event_id, {{linker_version:UInt32}}, \
               {{generation:UInt64}}, toDateTime64('{ts}', 9), {key_values} \
             FROM (SELECT arrayJoin({}) AS event_id) AS sessions CROSS JOIN numbers(10) AS rows",
            scry_query::SESSIONS_PARAM_SQL
        )
    }

    /// Stores `sessions` of `r`'s tenant by `rule`, as one batch of the table's consumer.
    async fn store(&self, r: &Replaying, rule: &str, sessions: &[SessionId]) {
        let batch = r
            .stores
            .postgres
            .draw_consumer_batch(
                TenantId::from_uuid(r.tenant),
                self.consumer.clone(),
                self.version,
                sessions.into(),
            )
            .await
            .expect("draws");
        let rule = SessionRule {
            sql: rule,
            source: None,
            superseded: Some(self.table),
        };
        r.stores
            .clickhouse
            .store_sessions(&batch, &rule, async |_| Ok(()))
            .await
            .expect("stores the rows");
    }
}

/// How many of the tenant's rows of `table` are in its data parts and how many a reader sees.
async fn disk_and_live_rows(r: &Replaying, table: PurgedTable) -> (u64, u64) {
    let client = client_on(&r.database);
    // A filter, since a count from the parts' row counts would add the patch parts' rows.
    let sql = format!("SELECT count() FROM {table} WHERE tenant_id = {{tenant:UUID}}");
    let on_disk = client
        .query(&sql)
        .param("tenant", r.tenant.to_string())
        .with_setting("apply_patch_parts", "0")
        .with_setting("apply_deleted_mask", "0")
        .fetch_one::<u64>()
        .await
        .expect("counts the rows on disk");
    let live = client
        .query(&sql)
        .param("tenant", r.tenant.to_string())
        .fetch_one::<u64>()
        .await
        .expect("counts the rows");
    (on_disk, live)
}

/// How many active patch parts `table` holds.
async fn patch_part_count(r: &Replaying, table: PurgedTable) -> u64 {
    client_on(&r.database)
        .query(
            "SELECT count() FROM system.parts WHERE database = currentDatabase() AND active \
               AND table = {table:String} AND startsWith(partition_id, 'patch-')",
        )
        .param("table", table.as_str())
        .fetch_one::<u64>()
        .await
        .expect("reads the parts")
}

// The consumers' deletes write patch parts that merges seldom drop, so a pass without an ended
// replay run applies them once due, and the cleanup then drops them.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_without_a_replay_run_rewrites_the_superseded_batches_patch_parts_away() {
    let r = Replaying::new("compact-patches").await;
    let session: SessionId = format!("{:032x}", random()).parse().expect("32 hex digits");
    let names = Superseded::all().map(|superseded| superseded.table.as_str());
    let client = client_on(&r.database);
    for table in names {
        // So the cleanup drops an applied patch part within the test's wait, not minutes later.
        client
            .query(&format!(
                "ALTER TABLE {table} MODIFY SETTING cleanup_delay_period = 1, \
                   max_cleanup_delay_period = 1"
            ))
            .execute()
            .await
            .expect("sets the cleanup period");
    }
    // A merge could apply the patch parts before the pass.
    set_merges(&r, "STOP", &names).await;

    // Each table's second batch deletes the first's ten rows with a patch part.
    for superseded in Superseded::all() {
        let rule = superseded.ten_rows_rule("2026-01-05 00:00:00");
        for _ in 0..2 {
            superseded.store(&r, &rule, &[session]).await;
        }
        assert_eq!(patch_part_count(&r, superseded.table).await, 1);
        assert_eq!(disk_and_live_rows(&r, superseded.table).await, (20, 10));
    }
    let due: Vec<bool> = r
        .stores
        .clickhouse
        .read_patched_partitions()
        .await
        .expect("reads the partitions")
        .iter()
        .map(PatchedPartition::is_due)
        .collect();
    assert_eq!(
        due,
        [true, true],
        "half of each partition's rows are deleted"
    );
    set_merges(&r, "START", &names).await;

    assert_eq!(
        runner(&events_harness(1))
            .pass(&r.stores)
            .await
            .expect("compacts"),
        Progress::Idle
    );
    for superseded in Superseded::all() {
        let rewrites: Vec<String> = client
            .query(
                "SELECT command FROM system.mutations WHERE database = currentDatabase() \
                   AND table = {table:String} AND command LIKE '(APPLY %' ORDER BY mutation_id",
            )
            .param("table", superseded.table.as_str())
            .fetch_all()
            .await
            .expect("reads the mutations");
        assert_eq!(
            rewrites,
            ["APPLY PATCHES", "APPLY DELETED MASK"]
                .map(|rewrite| format!("({rewrite} IN PARTITION ID '{}')", superseded.partition))
        );
        assert_eq!(disk_and_live_rows(&r, superseded.table).await, (10, 10));
    }
    assert_eq!(
        r.stores
            .clickhouse
            .read_patched_partitions()
            .await
            .expect("reads the partitions"),
        [],
        "nothing is due again"
    );
    tokio::time::timeout(Duration::from_secs(60), async {
        for superseded in Superseded::all() {
            while patch_part_count(&r, superseded.table).await > 0 {
                // test-wait: poll until patch parts disappear or the minute expires.
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    })
    .await
    .expect("the cleanup drops the applied patch parts");
}

/// The partitions of `r`'s tables whose patch parts wait to be applied.
async fn patched_partitions(r: &Replaying) -> Vec<TablePartition> {
    let patched = r.stores.clickhouse.read_patched_partitions().await;
    let patched = patched.expect("reads the partitions").into_iter();
    patched.map(|patched| patched.partition).collect()
}

// A delete names its rows by their places in a part, and a rewrite moves the rows after a dead one
// up, so a delete that read the part before its rewrite would hide the next session's rows.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_batch_stored_beside_a_rewrite_of_its_partition_hides_no_other_sessions_row() {
    let r = Replaying::new("compact-beside").await;
    let client = client_on(&r.database);
    // In their order on disk.
    let [first, second, third] = ["1", "2", "3"]
        .map(|digit| -> SessionId { digit.repeat(32).parse().expect("32 hex digits") });
    for superseded in Superseded::all() {
        let table = superseded.table.as_str();
        // A merge stores each row's place, so no rewrite of the merged part moves one.
        client
            .query(&format!(
                "ALTER TABLE {table} MODIFY SETTING max_parts_to_merge_at_once = 1"
            ))
            .execute()
            .await
            .expect("stops the merges alone");
        let rule = superseded.ten_rows_rule("2026-01-05 00:00:00");
        superseded.store(&r, &rule, &[first, second, third]).await;
        superseded.store(&r, &rule, &[first]).await;
        let patched = patched_partitions(&r).await;
        let partition = patched
            .iter()
            .find(|partition| partition.table == superseded.table)
            .expect("the first session's older rows wait to be removed");

        let submit = async |rewrite| {
            let submitted = r.stores.clickhouse.submit_rewrite(partition, rewrite).await;
            submitted.expect("submits the rewrite");
        };
        submit(PartitionRewrite::ApplyPatches).await;
        let waited = r.stores.clickhouse.wait_for_mutations().await;
        waited.expect("applies the patch parts");
        set_merges(&r, "STOP", &[table]).await;
        submit(PartitionRewrite::ApplyDeletedMask).await;

        // A batch that doesn't wait for the rewrite is stored within the second.
        let sessions = [second];
        let mut stored = std::pin::pin!(superseded.store(&r, &rule, &sessions));
        let is_waiting = tokio::time::timeout(Duration::from_secs(1), &mut stored)
            .await
            .is_err();
        set_merges(&r, "START", &[table]).await;
        if is_waiting {
            stored.await;
        }
        let waited = r.stores.clickhouse.wait_for_mutations().await;
        waited.expect("removes the dead rows");

        let rows: Vec<(String, u64)> = client
            .query(&format!(
                "SELECT lower(hex(session_id)), count() FROM {table} GROUP BY ALL ORDER BY ALL"
            ))
            .fetch_all()
            .await
            .expect("counts the rows");
        assert_eq!(
            rows,
            [first, second, third].map(|session| (session.to_string(), 10)),
            "{table}"
        );
    }
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_rewrite_is_submitted_once_no_batch_is_being_stored() {
    let r = Replaying::new("compact-held").await;
    let session: SessionId = format!("{:032x}", random()).parse().expect("32 hex digits");
    for superseded in Superseded::all() {
        let rule = superseded.ten_rows_rule("2026-01-05 00:00:00");
        for _ in 0..2 {
            superseded.store(&r, &rule, &[session]).await;
        }
    }

    let postgres = &r.stores.postgres;
    let held = postgres.share_settle_passes().await.expect("holds");
    let runner = runner(&events_harness(1));
    let mut pass = std::pin::pin!(runner.pass(&r.stores));
    tokio::select! {
        result = &mut pass => panic!("compacted while held: {result:?}"),
        () = wait_for_blocked_advisory_lock(postgres) => {}
    }
    assert_eq!(mutation_count(&r, "command LIKE '(APPLY %'").await, 0);
    held.release().await.expect("releases");
    pass.await.expect("compacts");
    assert_eq!(patched_partitions(&r).await, []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_threshold_batch_waits_for_the_rewrite_and_its_submission() {
    let r = Replaying::new("compact-thresholds").await;
    let client = client_on(&r.database);
    let tenant = TenantId::from_uuid(r.tenant);
    write_a_recent_call_line(&client, tenant).await;
    client
        .query("INSERT INTO core_slow_threshold (tenant_id, day) SELECT {tenant:UUID}, today()")
        .param("tenant", tenant.to_string())
        .execute()
        .await
        .expect("writes an older threshold");
    let postgres = &r.stores.postgres;
    let held = postgres.exclude_settle_passes().await.expect("holds");
    let consumer = Arc::new(LinkConsumer::slow_thresholds());
    let config = ServerConfig::default();
    let mut pass = std::pin::pin!(consumer.settle(&r.stores, &config));
    tokio::select! {
        result = &mut pass => panic!("stored during submission: {result:?}"),
        () = wait_for_blocked_advisory_lock(postgres) => {}
    }
    let tables = ["core_slow_threshold"];
    set_merges(&r, "STOP", &tables).await;
    client
        .query("ALTER TABLE core_slow_threshold APPLY DELETED MASK IN PARTITION ID 'all'")
        .execute()
        .await
        .expect("submits the rewrite");
    held.release().await.expect("releases");
    let passed = tokio::time::timeout(Duration::from_secs(1), &mut pass).await;
    assert!(passed.is_err(), "the thresholds wait: {passed:?}");
    set_merges(&r, "START", &tables).await;
    pass.await.expect("settles");
    assert_eq!(queued_days(postgres, tenant).await, []);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_second_server_waits_for_the_first_servers_replay_pass() {
    let r = Replaying::new("compact-servers").await;
    let other = stores_on((*r.database).clone()).await;
    let held = r.stores.postgres.lock_replay_pass().await.expect("holds");
    let runner = runner(&events_harness(1));
    let mut pass = std::pin::pin!(runner.pass(&other));
    tokio::select! {
        result = &mut pass => panic!("second server passed while held: {result:?}"),
        () = wait_for_blocked_advisory_lock(&other.postgres) => {}
    }
    held.release().await.expect("releases");
    assert_eq!(pass.await.expect("passes"), Progress::Idle);
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_stalled_rewrite_fails_the_wait_without_starting_a_delete() {
    let r = Replaying::new("compact-stalled").await;
    let (v1, runner, partition) = session_replayed(&r).await;
    r.stores
        .clickhouse
        .submit_rewrite(&partition, PartitionRewrite::ApplyDeletedMask)
        .await
        .expect("submits a rewrite while merges are stopped");
    r.start_session(&v1, "a").await;
    let mut pass = std::pin::pin!(runner.pass(&r.stores));
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut pass)
            .await
            .is_err()
    );
    tokio::time::pause();
    tokio::time::advance(Duration::from_mins(1)).await;
    tokio::time::resume();
    let failed = tokio::time::timeout(Duration::from_secs(5), pass).await;
    assert!(
        matches!(failed, Ok(Err(replay::ReplayError::WaitForRowRemovals(_)))),
        "{failed:?}"
    );
    set_merges(&r, "START", &[partition.table.as_str()]).await;
    assert_eq!(
        runner.pass(&r.stores).await.expect("retries"),
        Progress::Advanced
    );
}

#[tokio::test]
#[ignore = "needs the services"]
async fn a_run_waits_for_a_pending_rewrite_that_removes_rows() {
    let r = Replaying::new("compact-run").await;
    let (v1, runner, partition) = session_replayed(&r).await;
    let submitted = r
        .stores
        .clickhouse
        .submit_rewrite(&partition, PartitionRewrite::ApplyDeletedMask)
        .await;
    submitted.expect("submits the rewrite");
    r.start_session(&v1, "a").await;

    // A run that doesn't wait for the rewrite replays the session within the second.
    let mut pass = std::pin::pin!(runner.pass(&r.stores));
    let passed = tokio::time::timeout(Duration::from_secs(1), &mut pass).await;
    assert!(passed.is_err(), "the run waits: {passed:?}");
    set_merges(&r, "START", &[partition.table.as_str()]).await;
    assert_eq!(pass.await.expect("replays"), Progress::Advanced);
}

// A pass reads ClickHouse's mutations even with nothing to do, so the idle loop runs one a minute.
#[tokio::test]
#[ignore = "needs the services"]
async fn the_loop_runs_no_pass_between_upkeeps_until_a_run_starts() {
    let r = Replaying::new("idle-runner").await;
    let v1 = events_harness(1);
    r.insert(&["a:1:first"]).await;
    r.normalize(&v1).await;
    let v2 = events_harness(2);
    let runner = runner(&v2);
    let poll = async || runner.poll(&r.stores).await.expect("polls");
    for _ in 0..5 {
        assert_eq!(poll().await, Progress::Idle);
    }
    let passes: u64 = query_log(
        &client_on(&r.database),
        OwnQueries::InDatabase(&r.database),
        "count()",
        "type = 'QueryFinish' AND query LIKE 'KILL MUTATION%'",
    )
    .await
    .fetch_one()
    .await
    .expect("reads the query log");
    assert_eq!(passes, 1);

    r.start(&v2).await;
    while poll().await == Progress::Advanced {}
    assert_eq!(r.titles("a").await, ["v2:first"]);
    assert_eq!(uncompacted_count(&r).await, 0, "the loop compacts after it");
}

// Applying one partition's patch parts turns the patches of the table's other partitions into
// masks, so the pass that rewrites a due partition rewrites its table's others too, and the next
// pass, with no delete since, finds none due rather than the partition the masks landed in.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_rewrites_every_patched_partition_of_a_due_partitions_table() {
    let r = Replaying::new("compact-chain").await;
    let names = Superseded::all().map(|superseded| superseded.table.as_str());
    // A merge could apply the patch parts before the pass.
    set_merges(&r, "STOP", &names).await;

    // In each table, January's partition loses half its rows and February's a twelfth, below the
    // tenth that makes a partition due.
    let session = || -> SessionId { format!("{:032x}", random()).parse().expect("32 hex digits") };
    let january = session();
    let february: Vec<SessionId> = (0..11).map(|_| session()).collect();
    for superseded in Superseded::all() {
        let rule = superseded.ten_rows_rule("2026-01-05 00:00:00");
        for _ in 0..2 {
            superseded.store(&r, &rule, &[january]).await;
        }
        let rule = superseded.ten_rows_rule("2026-02-09 00:00:00");
        superseded.store(&r, &rule, &february).await;
        superseded.store(&r, &rule, &february[..1]).await;
    }
    let due: Vec<bool> = r
        .stores
        .clickhouse
        .read_patched_partitions()
        .await
        .expect("reads the partitions")
        .iter()
        .map(PatchedPartition::is_due)
        .collect();
    assert_eq!(due, [true, false, true, false], "January's alone is due");
    set_merges(&r, "START", &names).await;

    let compact = async || {
        runner(&events_harness(1))
            .pass(&r.stores)
            .await
            .expect("compacts")
    };
    assert_eq!(compact().await, Progress::Idle);
    assert_eq!(
        r.stores
            .clickhouse
            .read_patched_partitions()
            .await
            .expect("reads the partitions"),
        [],
        "no partition is due on the next pass"
    );
}

// The slow thresholds' consumer deletes a day's older batches with the same forced lightweight
// DELETE as the sessions' consumers, so a pass without an ended replay run applies that table's
// patch parts once due too.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_pass_without_a_replay_run_rewrites_the_slow_thresholds_patch_parts_away() {
    let r = Replaying::new("compact-thresholds").await;
    let client = client_on(&r.database);
    let table = PurgedTable::SlowThreshold;
    // A merge could apply the patch parts before the pass.
    set_merges(&r, "STOP", &[table.as_str()]).await;

    // A day's second batch deletes the first's ten rows with a patch part, as `settle_days` does.
    for generation in [1_u64, 2] {
        client
            .query(
                "INSERT INTO core_slow_threshold (tenant_id, day, linker_version, generation, \
                   kind, harness, name, p95_ms, samples) \
                 SELECT {tenant:UUID}, '2026-01-05', 1, {generation:UInt64}, 'model', '', \
                   toString(number), 100, 20 FROM numbers(10)",
            )
            .param("tenant", r.tenant.to_string())
            .param("generation", generation)
            .execute()
            .await
            .expect("writes the thresholds");
    }
    client
        .query("DELETE FROM core_slow_threshold WHERE tenant_id = {tenant:UUID} AND generation < 2")
        .with_setting("lightweight_delete_mode", "lightweight_update_force")
        .param("tenant", r.tenant.to_string())
        .execute()
        .await
        .expect("deletes the older batch");
    let due: Vec<(PurgedTable, bool)> = r
        .stores
        .clickhouse
        .read_patched_partitions()
        .await
        .expect("reads the partitions")
        .iter()
        .map(|patched| (patched.partition.table, patched.is_due()))
        .collect();
    assert_eq!(due, [(table, true)], "half the day's rows are deleted");
    set_merges(&r, "START", &[table.as_str()]).await;

    assert_eq!(
        runner(&events_harness(1))
            .pass(&r.stores)
            .await
            .expect("compacts"),
        Progress::Idle
    );
    assert_eq!(disk_and_live_rows(&r, table).await, (10, 10));
    assert_eq!(
        r.stores
            .clickhouse
            .read_patched_partitions()
            .await
            .expect("reads the partitions"),
        [],
        "nothing is due again"
    );
}

/// A `core_link` row: its linker, unit, `linker_version`, `generation`, `unit_version` and kind.
type StoredLink<'a> = (&'a str, &'a str, u32, u64, u64, &'a str);

/// Writes `links` of `tenant` as one block.
async fn write_links(r: &Replaying, tenant: Uuid, links: &[StoredLink<'_>]) {
    client_on(&r.database)
        .query(
            "INSERT INTO core_link (tenant_id, linker, unit, linker_version, generation, \
               unit_version, kind) \
             SELECT {tenant:UUID}, link.1, toFixedString(link.2, 16), link.3, link.4, link.5, link.6 \
             FROM (SELECT arrayJoin({links:Array(Tuple(String, String, UInt32, UInt64, UInt64, \
               String))}) AS link)",
        )
        .param("tenant", tenant.to_string())
        .param("links", links)
        .execute()
        .await
        .expect("writes the links");
}

/// `tenant`'s rows of `core_link`, by linker, unit, version, generation and kind.
async fn links_of(r: &Replaying, tenant: Uuid) -> Vec<(String, String, u32, u64, u64, String)> {
    client_on(&r.database)
        .query(
            "SELECT toString(linker), toStringCutToZero(unit), linker_version, generation, \
               unit_version, toString(kind) FROM core_link WHERE tenant_id = {tenant:UUID} \
             ORDER BY ALL",
        )
        .param("tenant", tenant.to_string())
        .fetch_all()
        .await
        .expect("reads the links")
}

/// How many units of `r`'s tenant each linker relinked after late rows.
async fn relinked_units(r: &Replaying) -> Vec<RelinkedCount> {
    let query = scry_query::relinked_units_query(TenantId::from_uuid(r.tenant));
    r.stores
        .clickhouse
        .fetch_relinked(&query)
        .await
        .expect("counts the relinked units")
}

#[tokio::test]
#[ignore = "needs the services"]
async fn the_first_idle_pass_of_a_day_deletes_the_superseded_link_batches() {
    let r = Replaying::new("sweep-links").await;
    let other_tenant = Uuid::from_u128(random());
    let relinked = [
        ("a.edges", "relinked", 2, 3, 7, "batch"),
        // Its unit read 7 rows, then 9.
        ("a.edges", "relinked", 2, 4, 9, "batch"),
        ("a.edges", "relinked", 2, 4, 9, "root_session"),
    ];
    let replaced = [
        // A newer version's batch wins over a later generation.
        ("a.edges", "replaced", 3, 1, 5, "batch"),
        ("a.edges", "replaced", 3, 1, 5, "root_session"),
    ];
    let stored = [
        ("core.call_lines", "session", 1, 6, 0, "batch"),
        ("core.call_lines", "single", 1, 5, 0, "batch"),
    ];
    write_links(&r, r.tenant, &relinked).await;
    write_links(&r, r.tenant, &replaced).await;
    write_links(&r, r.tenant, &stored).await;
    write_links(
        &r,
        r.tenant,
        &[
            ("a.edges", "relinked", 1, 2, 4, "batch"),
            ("a.edges", "relinked", 1, 2, 4, "root_session"),
            ("a.edges", "relinked", 2, 3, 7, "root_session"),
            ("a.edges", "replaced", 2, 8, 6, "batch"),
            ("a.edges", "replaced", 2, 8, 6, "root_session"),
            ("core.call_lines", "session", 1, 5, 0, "batch"),
        ],
    )
    .await;
    // Another tenant's unit of the same id has batches of its own.
    let others = [
        ("a.edges", "relinked", 1, 1, 2, "batch"),
        ("a.edges", "relinked", 1, 1, 2, "root_session"),
    ];
    write_links(&r, other_tenant, &others).await;
    let relinked_before = relinked_units(&r).await;
    assert_eq!(relinked_before.len(), 1, "one linker relinked a unit");

    let owned = |links: &[StoredLink<'_>]| -> Vec<_> {
        links
            .iter()
            .map(|&(linker, unit, version, generation, reads, kind)| {
                let (linker, unit, kind) = (linker.to_owned(), unit.to_owned(), kind.to_owned());
                (linker, unit, version, generation, reads, kind)
            })
            .collect()
    };
    let kept = owned(&[relinked.as_slice(), &replaced, &stored].concat());
    let runner = runner(&events_harness(1));
    assert_eq!(
        runner.pass(&r.stores).await.expect("sweeps"),
        Progress::Idle
    );
    assert_eq!(links_of(&r, r.tenant).await, kept);
    assert_eq!(links_of(&r, other_tenant).await, owned(&others));
    assert_eq!(relinked_units(&r).await, relinked_before);
    let kept_count = u64::try_from(kept.len()).expect("a few rows");
    assert_eq!(
        disk_and_live_rows(&r, PurgedTable::Link).await,
        (kept_count, kept_count),
        "the superseded rows are gone from disk"
    );

    // The same day's later passes sweep nothing; a restarted server's first pass does.
    let successor = [("core.call_lines", "session", 1, 7, 0, "batch")];
    write_links(&r, r.tenant, &successor).await;
    runner.pass(&r.stores).await.expect("idles");
    assert_eq!(mutation_count(&r, LINK_SWEEPS).await, 1);
    self::runner(&events_harness(1))
        .pass(&r.stores)
        .await
        .expect("sweeps");
    assert_eq!(
        links_of(&r, r.tenant).await,
        owned(&[relinked.as_slice(), &replaced, &successor, &stored[1..]].concat())
    );
}

// A failed mutation stays pending and is retried by ClickHouse for ever, and a purge's rewrite and
// a migration wait for every mutation.
#[tokio::test]
#[ignore = "needs the services"]
async fn a_failed_link_sweep_fails_its_pass_and_is_killed_and_not_tried_again_that_day() {
    let r = Replaying::new("sweep-fails").await;
    let client = client_on(&r.database);
    // An index whose expression throws on the value the update writes, so rewriting the part, which
    // applies the update's patch part, fails.
    client
        .query("ALTER TABLE core_link ADD INDEX refuse throwIf(unit_version = 5) TYPE minmax")
        .execute()
        .await
        .expect("adds the index");
    write_links(
        &r,
        r.tenant,
        &[
            ("core.call_lines", "session", 1, 1, 0, "batch"),
            ("core.call_lines", "session", 1, 2, 0, "batch"),
        ],
    )
    .await;
    client
        .query("UPDATE core_link SET unit_version = 5 WHERE generation = 2")
        .execute()
        .await
        .expect("updates the link");

    let runner = runner(&events_harness(1));
    let error = runner.pass(&r.stores).await.expect_err("the sweep fails");
    assert!(
        matches!(error, replay::ReplayError::SweepLinks(_)),
        "{error:?}"
    );
    assert_eq!(mutation_count(&r, "NOT is_done").await, 0);

    assert_eq!(
        runner.pass(&r.stores).await.expect("sweeps nothing"),
        Progress::Idle
    );
    assert_eq!(links_of(&r, r.tenant).await.len(), 2);

    // Nor is one that ClickHouse refuses to start.
    client
        .query("RENAME TABLE core_link TO core_link_away")
        .execute()
        .await
        .expect("renames the table");
    let runner = self::runner(&events_harness(1));
    let error = runner.pass(&r.stores).await.expect_err("the sweep fails");
    assert!(
        matches!(error, replay::ReplayError::SweepLinks(_)),
        "{error:?}"
    );
    assert_eq!(
        runner.pass(&r.stores).await.expect("sweeps nothing"),
        Progress::Idle
    );
}
