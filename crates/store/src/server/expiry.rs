//! Session expiry's store calls: the sessions with no activity since a cutoff, and the purges it
//! queued that haven't begun.
#![expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]

use chrono::{DateTime, Utc};
use clickhouse::Row;
use scry_schema::{HarnessKind, SessionId, TenantId};
use serde::Deserialize;

use crate::clickhouse::rows::id;
use crate::{ClickHouse, ClickHouseError, Postgres, PostgresError};

/// Who an expired session's purge says asked for it.
pub const REQUESTED_BY: &str = "expiry";

/// A session to delete.
#[derive(Clone, Debug, PartialEq, Eq, Row, Deserialize)]
pub struct ExpiredSession {
    /// The session.
    #[serde(with = "id")]
    pub session_id: SessionId,
    /// Its harness.
    pub harness: HarnessKind,
}

impl ClickHouse {
    /// Up to `limit` of `tenant`'s sessions in session index version `index_version` whose tree,
    /// the session, what spawned it and every subagent of theirs, had no activity since `cutoff`:
    /// the longest idle tree first, and each tree's first session last, so a tree cut by the limit
    /// keeps it.
    ///
    /// A session was last active when its stored facts say, or when its newest record came where
    /// that is later than the facts were stored: they don't count that record yet.
    pub async fn read_expired_sessions(
        &self,
        tenant: TenantId,
        cutoff: DateTime<Utc>,
        index_version: u32,
        limit: u32,
    ) -> Result<Vec<ExpiredSession>, ClickHouseError> {
        self.client
            .query(
                "WITH toFixedString('', 16) AS none, toDateTime64(0, 9, 'UTC') AS never \
                 SELECT session_id, harness FROM ( \
                   SELECT session_id, harness, root_session_id, \
                     max(active_at) OVER (PARTITION BY root_session_id) AS tree_active_at \
                   FROM ( \
                     SELECT session AS session_id, minIf(owner, owner <> '') AS harness, \
                       if(max(root) = none, session, max(root)) AS root_session_id, \
                       if(max(arrived) > max(settled), max(arrived), max(active)) AS active_at \
                     FROM ( \
                       SELECT assumeNotNull(session_id) AS session, toString(harness) AS owner, \
                         none AS root, ts AS arrived, never AS settled, never AS active \
                       FROM core_session_block \
                       WHERE tenant_id = {tenant:UUID} AND session_id IS NOT NULL \
                         AND index_version = {version:UInt32} \
                       UNION ALL \
                       SELECT session_id, '', root_session_id, never, settled_at, \
                         greatest(start, ifNull(end, start), ifNull(last_activity_at, start)) \
                       FROM core_session_fact FINAL WHERE tenant_id = {tenant:UUID}) \
                     GROUP BY session)) \
                 WHERE tree_active_at < fromUnixTimestamp64Nano({cutoff:Int64}, 'UTC') \
                   AND harness <> '' \
                 ORDER BY tree_active_at, root_session_id, session_id = root_session_id, session_id \
                 LIMIT {limit:UInt32}",
            )
            .param("tenant", tenant.to_string())
            .param("version", index_version)
            .param("cutoff", self.instant_ns("cutoff", cutoff)?)
            .param("limit", limit)
            .fetch_all()
            .await
            .map_err(|e| self.error(e))
    }
}

impl Postgres {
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
