//! What the stores still hold of deleted sessions, and the purges that deleted sessions before the
//! list of them was kept.

use std::collections::BTreeSet;

use chrono::{DateTime, Utc};
use clickhouse::Row;
use scry_schema::{HarnessKind, SessionId, TenantId};
use serde::Deserialize;

use crate::clickhouse::rows::id;
use crate::clickhouse::{IDS_PER_QUERY, SESSIONS};
use crate::{ClickHouse, ClickHouseError, Postgres, PostgresError};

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
struct IndexedSession {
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
        let mut indexed = BTreeSet::new();
        for chunk in sessions.chunks(IDS_PER_QUERY) {
            let ids: Vec<String> = chunk.iter().map(ToString::to_string).collect();
            let found: Vec<IndexedSession> = self
                .retry_transient(|| {
                    self.client
                        .query(&sql)
                        .param("tenant", tenant.to_string())
                        .param("sessions", &ids)
                        .param("version", index_version)
                        .fetch_all()
                })
                .await?;
            indexed.extend(found.into_iter().map(|row| row.session));
        }
        Ok(indexed)
    }
}

impl Postgres {
    /// `tenant`'s sessions whose purge hasn't ended.
    pub async fn read_sessions_being_purged(
        &self,
        tenant: TenantId,
    ) -> Result<BTreeSet<SessionId>, PostgresError> {
        let sessions: Vec<Vec<u8>> = sqlx::query_scalar(
            "SELECT p.session_id FROM purges p JOIN replays r USING (replay_id) \
             WHERE p.tenant_id = $1 AND p.session_id IS NOT NULL AND r.ended_at IS NULL",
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
