//! What the stores still hold of deleted sessions, and the purges that deleted them.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use clickhouse::Row;
use clickhouse::query::Query;
use scry_schema::{CALL_LINE_TABLE, CoreTable, HarnessKind, SessionId, TenantId};
use serde::Deserialize;

use crate::clickhouse::rows::id;
use crate::clickhouse::{IDS_PER_QUERY, SESSIONS};
use crate::server::replay::ReplayStallKind;
use crate::{ClickHouse, ClickHouseError, Postgres, PostgresError};

/// Who a purge says asked for it when a session a person deleted came back, as with a restored
/// backup.
pub const REQUESTED_BY: &str = "returned";

/// A session purge that hasn't deleted the session's rows yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingPurge {
    /// The session.
    pub session_id: SessionId,
    /// Who asked for it.
    pub requested_by: String,
    /// Whether its last try failed, so it may take any number more.
    pub is_failing: bool,
}

/// A session purge that ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndedPurge {
    /// The session.
    pub session_id: SessionId,
    /// Its harness.
    pub harness: HarnessKind,
    /// Who asked for it.
    pub requested_by: String,
    /// When it ended.
    pub ended_at: DateTime<Utc>,
}

#[derive(Row, Deserialize)]
struct FoundSession {
    #[serde(with = "id")]
    session: SessionId,
}

impl ClickHouse {
    /// Those of `tenant`'s `sessions` with a raw record in session index version `index_version`.
    pub async fn read_indexed_sessions(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
        index_version: u32,
    ) -> Result<BTreeSet<SessionId>, ClickHouseError> {
        let sql = format!(
            "SELECT DISTINCT assumeNotNull(session_id) AS session FROM core_session_block \
             WHERE tenant_id = {{tenant:UUID}} AND session_id IN {SESSIONS} \
               AND index_version = {{version:UInt32}} ORDER BY session"
        );
        self.read_those_of(tenant, sessions, &sql, |query| {
            query.param("version", index_version)
        })
        .await
    }

    /// Sessions with stored usage, including forks that hold only copies.
    pub async fn read_sessions_with_usage(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
    ) -> Result<BTreeSet<SessionId>, ClickHouseError> {
        let select = |table| {
            format!(
                "SELECT session_id AS session FROM {table} \
                 WHERE tenant_id = {{tenant:UUID}} AND session_id IN {SESSIONS}"
            )
        };
        let sql = format!(
            "{} UNION DISTINCT {}",
            select(CALL_LINE_TABLE),
            select(CoreTable::CallCopy.as_str())
        );
        self.read_those_of(tenant, sessions, &sql, |query| query)
            .await
    }

    /// The `session`s `sql`, which `bind` binds the rest of, reads of `tenant`'s `sessions`.
    async fn read_those_of(
        &self,
        tenant: TenantId,
        sessions: &[SessionId],
        sql: &str,
        bind: impl Fn(Query) -> Query + Sync,
    ) -> Result<BTreeSet<SessionId>, ClickHouseError> {
        let mut those = BTreeSet::new();
        for chunk in sessions.chunks(IDS_PER_QUERY) {
            let ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
            let found: Vec<FoundSession> = self
                .retry_transient(|| {
                    let query = self
                        .client
                        .query(sql)
                        .param("tenant", tenant.to_string())
                        .param("sessions", &ids);
                    bind(query).fetch_all()
                })
                .await?;
            those.extend(found.into_iter().map(|row| row.session));
        }
        Ok(those)
    }
}

impl Postgres {
    /// `tenant`'s session purges whose rows aren't deleted yet.
    pub async fn read_pending_session_purges(
        &self,
        tenant: TenantId,
    ) -> Result<Vec<PendingPurge>, PostgresError> {
        let pending: Vec<(Vec<u8>, String, bool)> = sqlx::query_as(
            "SELECT p.session_id, p.requested_by, r.stall_kind IS NOT DISTINCT FROM $2 \
             FROM purges p JOIN replays r USING (replay_id) JOIN replay_steps s USING (replay_id) \
             WHERE p.tenant_id = $1 AND p.session_id IS NOT NULL AND s.state <> 'done' \
             ORDER BY p.replay_id",
        )
        .bind(tenant.as_uuid())
        .bind(ReplayStallKind::Failing.as_str())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        pending
            .into_iter()
            .map(|(session, requested_by, is_failing)| {
                Ok(PendingPurge {
                    session_id: self.parse_session_id(session)?,
                    requested_by,
                    is_failing,
                })
            })
            .collect()
    }

    /// The newest ended purge of each of `tenant`'s sessions, by session.
    pub async fn read_ended_session_purges(
        &self,
        tenant: TenantId,
    ) -> Result<Vec<EndedPurge>, PostgresError> {
        let rows: Vec<(Vec<u8>, String, String, DateTime<Utc>)> = sqlx::query_as(
            "SELECT DISTINCT ON (p.session_id) p.session_id, r.owner, p.requested_by, r.ended_at \
             FROM purges p JOIN replays r USING (replay_id) \
             WHERE p.tenant_id = $1 AND p.session_id IS NOT NULL AND r.ended_at IS NOT NULL \
             ORDER BY p.session_id, r.ended_at DESC",
        )
        .bind(tenant.as_uuid())
        .fetch_all(&self.pool)
        .await
        .map_err(|e| self.error(e))?;
        rows.into_iter()
            .map(|(session, owner, requested_by, ended_at)| {
                Ok(EndedPurge {
                    session_id: self.parse_session_id(session)?,
                    harness: owner.parse().map_err(|e| self.error(e))?,
                    requested_by,
                    ended_at,
                })
            })
            .collect()
    }
}
