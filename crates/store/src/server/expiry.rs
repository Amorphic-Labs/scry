//! Session expiry's store calls: the sessions with no activity since a cutoff, the files they were
//! read from, the space deleting them takes, and the purges it queued.
#![expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]

use std::collections::BTreeSet;
use std::time::Duration;

use chrono::{DateTime, Utc};
use clickhouse::Row;
use scry_pipeline::envelope;
use scry_schema::{HarnessKind, SessionId, TenantId};
use serde::Deserialize;

use crate::clickhouse::rows::id;
use crate::clickhouse::{IDS_PER_QUERY, SESSIONS};
use crate::server::replay::QueuedStep;
use crate::{ClickHouse, ClickHouseError, Postgres, PostgresError};

/// Who an expired session's purge says asked for it.
pub const REQUESTED_BY: &str = "expiry";

/// A session to delete.
#[derive(Clone, Debug, PartialEq, Eq, Row, Deserialize)]
pub struct ExpiredSession {
    /// The session.
    #[serde(with = "id")]
    pub session_id: SessionId,
    /// The first session of its tree: itself, unless another spawned it.
    #[serde(with = "id")]
    pub root_session_id: SessionId,
    /// Its harness.
    pub harness: HarnessKind,
}

/// A file a session was read from, by its path on the machine it was read on.
#[derive(Clone, Debug, PartialEq, Eq, Row, Deserialize)]
pub struct SessionFile {
    /// The session.
    #[serde(with = "id")]
    pub session_id: SessionId,
    /// The file's path.
    pub path: String,
}

impl ClickHouse {
    /// `tenant`'s sessions in session index version `index_version` whose tree, the session, what
    /// spawned it and every subagent of theirs, had no activity since `cutoff`: the longest idle
    /// tree first, and each tree's first session last, so a tree deleted in part keeps it.
    ///
    /// A session was last active when its stored facts say, or, while it has none, when its newest
    /// record came. The facts come first because a file read twice brings no activity, but records
    /// that came again.
    pub async fn read_expired_sessions(
        &self,
        tenant: TenantId,
        cutoff: DateTime<Utc>,
        index_version: u32,
    ) -> Result<Vec<ExpiredSession>, ClickHouseError> {
        self.client
            .query(
                "WITH toFixedString('', 16) AS none, toDateTime64(0, 9, 'UTC') AS never \
                 SELECT session_id, root_session_id, harness FROM ( \
                   SELECT session_id, harness, root_session_id, \
                     max(active_at) OVER (PARTITION BY root_session_id) AS tree_active_at \
                   FROM ( \
                     SELECT session AS session_id, minIf(owner, owner <> '') AS harness, \
                       if(max(root) = none, session, max(root)) AS root_session_id, \
                       if(max(root) = none, max(arrived), max(active)) AS active_at \
                     FROM ( \
                       SELECT assumeNotNull(session_id) AS session, toString(harness) AS owner, \
                         none AS root, ts AS arrived, never AS active \
                       FROM core_session_block \
                       WHERE tenant_id = {tenant:UUID} AND session_id IS NOT NULL \
                         AND index_version = {version:UInt32} AND record_count > 0 \
                       UNION ALL \
                       SELECT session_id, '', root_session_id, never, \
                         greatest(start, ifNull(end, start), ifNull(last_activity_at, start)) \
                       FROM core_session_fact FINAL WHERE tenant_id = {tenant:UUID}) \
                     GROUP BY session)) \
                 WHERE tree_active_at < fromUnixTimestamp64Nano({cutoff:Int64}, 'UTC') \
                   AND harness <> '' \
                 ORDER BY tree_active_at, root_session_id, session_id = root_session_id, session_id",
            )
            .param("tenant", tenant.to_string())
            .param("version", index_version)
            .param("cutoff", self.instant_ns("cutoff", cutoff)?)
            .fetch_all()
            .await
            .map_err(|e| self.error(e))
    }

    /// The files the newest message of each of `tenant`'s `sessions` came from, one per stream a
    /// session has messages in; none for a session read from no file.
    pub async fn read_session_files(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<Vec<SessionFile>, ClickHouseError> {
        // The set of places keeps the read of the attributes to the rows the join keeps.
        let sql = format!(
            "WITH newest AS ( \
               SELECT session_id, argMax((raw_ref.block, raw_ref.offset), ts) AS place \
               FROM core_message \
               WHERE tenant_id = {{tenant:UUID}} AND session_id IN {SESSIONS} \
                 AND raw_ref.table = 'raw_otel_logs' \
               GROUP BY session_id, stream) \
             SELECT DISTINCT newest.session_id AS session_id, \
               raw.LogAttributes[{{file_key:String}}] AS path \
             FROM raw_otel_logs AS raw \
             JOIN newest ON (raw._block_number, raw._block_offset) = newest.place \
             WHERE raw.tenant_id = {{tenant:UUID}} \
               AND (raw._block_number, raw._block_offset) IN (SELECT place FROM newest) \
               AND path <> ''"
        );
        let mut files = Vec::new();
        for chunk in sessions.chunks(IDS_PER_QUERY) {
            let ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
            let found: Vec<SessionFile> = self
                .client
                .query(&sql)
                .param("tenant", tenant.to_string())
                .param("sessions", &ids)
                .param("file_key", envelope::FILE)
                .fetch_all()
                .await
                .map_err(|e| self.error(e))?;
            files.extend(found);
        }
        Ok(files)
    }

    /// The bytes of the parts a purge of `tenant`'s `sessions` rewrites, in the tables that hold
    /// nearly all of a session and keep a replaced part for minutes: the raw tables, by their
    /// records in session index version `index_version`, and the message content.
    pub async fn read_purged_bytes(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
        index_version: u32,
    ) -> Result<u64, ClickHouseError> {
        let ids: Vec<String> = sessions.iter().map(ToString::to_string).collect();
        self.client
            .query(&format!(
                "SELECT sum(bytes_on_disk) FROM system.parts \
                 WHERE database = currentDatabase() AND active AND (table, partition) IN ( \
                   SELECT toString(raw_table), toString(toDate(ts)) FROM core_session_block \
                   WHERE tenant_id = {{tenant:UUID}} AND session_id IN {SESSIONS} \
                     AND index_version = {{version:UInt32}} \
                   UNION DISTINCT \
                   SELECT 'core_content_messages', toString(toYYYYMM(ts)) \
                   FROM core_content_messages \
                   WHERE tenant_id = {{tenant:UUID}} AND session_id IN {SESSIONS})"
            ))
            .param("tenant", tenant.to_string())
            .param("sessions", &ids)
            .param("version", index_version)
            .fetch_one()
            .await
            .map_err(|e| self.error(e))
    }
}

impl Postgres {
    /// How many purges expiry queued have stopped advancing; `None` while another one is still to
    /// end, or ended within `rest`.
    pub async fn read_stalled_expiry_purges(
        &self,
        rest: Duration,
    ) -> Result<Option<u64>, PostgresError> {
        let (is_busy, stalled): (bool, i64) = sqlx::query_as(
            "SELECT count(*) FILTER (WHERE r.ended_at IS NULL AND r.stall_kind IS NULL \
                 OR r.ended_at > now() - make_interval(secs => $2)) > 0, \
               count(*) FILTER (WHERE r.ended_at IS NULL) \
             FROM purges p JOIN replays r USING (replay_id) WHERE p.requested_by = $1",
        )
        .bind(REQUESTED_BY)
        .bind(rest.as_secs_f64())
        .fetch_one(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        let stalled = u64::try_from(stalled).map_err(|e| self.error(e))?;
        Ok((!is_busy).then_some(stalled))
    }

    /// `tenant`'s sessions that a replay has begun, that a purge has yet to delete, or whose rows a
    /// consumer has yet to read, so their stored facts can miss their last activity.
    pub async fn read_busy_sessions(
        &self,
        tenant: TenantId,
    ) -> Result<BTreeSet<SessionId>, PostgresError> {
        let sessions: Vec<Vec<u8>> = sqlx::query_scalar(
            "SELECT s.session_id FROM replay_steps s JOIN replays r USING (replay_id) \
             WHERE s.tenant_id = $1 AND s.session_id IS NOT NULL AND s.state <> 'done' \
               AND (s.attempt > 0 OR r.trigger IN ('purge_session', 'purge_secret')) \
             UNION SELECT session FROM link_queue WHERE tenant_id = $1 AND unit_kind <> 'day'",
        )
        .bind(tenant.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        sessions
            .into_iter()
            .map(|session| self.parse_session_id(session))
            .collect()
    }

    /// Makes the run of `step`, a session's purge that has deleted nothing, a replay of the
    /// session, which stores the rows the live passes left out while the step was marked.
    pub async fn replay_instead_of_purge(&self, step: &QueuedStep) -> Result<(), PostgresError> {
        sqlx::query(
            "WITH dropped AS (DELETE FROM purges WHERE replay_id = $1), \
             unmarked AS (UPDATE replay_steps SET state = 'pending', attempt = 0 \
               WHERE replay_id = $1) \
             UPDATE replays SET trigger = 'session' WHERE replay_id = $1",
        )
        .bind(step.replay.0)
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Removes each purge expiry queued that no try has begun, with its run.
    pub async fn withdraw_expiry_purges(&self) -> Result<(), PostgresError> {
        sqlx::query(
            "WITH withdrawn AS ( \
               DELETE FROM purges p USING replay_steps s \
               WHERE s.replay_id = p.replay_id AND p.requested_by = $1 \
                 AND s.state = 'pending' AND s.attempt = 0 \
               RETURNING p.replay_id) \
             DELETE FROM replays r USING withdrawn w WHERE r.replay_id = w.replay_id",
        )
        .bind(REQUESTED_BY)
        .execute(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        Ok(())
    }
}
