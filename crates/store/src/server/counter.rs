//! Reads for the server's in-memory call lists.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use clickhouse::Row;
use scry_query::{
    TenantCondition, TimeRange, TimeZone, project_params, project_sql, stored_call_lines_sql,
};
use scry_schema::{
    CallCopyRow, EventId, ModelId, RawTable, ServiceTier, SessionId, Speed, TenantId,
};
use serde::Deserialize;

use crate::clickhouse::rows::{CallCopy, id};
use crate::clickhouse::{BLOCK_RANGE, SESSIONS};
use crate::{ClickHouse, ClickHouseError, Postgres, PostgresError};

/// The inputs a server can change without waking another server's counter.
#[derive(Clone, Debug, Eq, PartialEq, sqlx::FromRow)]
pub struct UsageState {
    /// The tenant's lifetime. Recreating an id must not revive its old tables.
    pub created_at: DateTime<Utc>,
    /// Number of committed updates to the stored lists and their facts.
    pub revision: i64,
    /// The last finished purge. No table is readable during a purge.
    pub purge: Option<i64>,
    /// The price and alias histories are append-only and install-wide.
    pub prices: i64,
    /// Each identity assignment is stamped when written. A deletion shortens the list.
    pub identities: Vec<DateTime<Utc>>,
}

impl Postgres {
    /// Records a batch of changes, returning none if the tenant was removed during the pass.
    pub async fn advance_usage(&self, tenant: TenantId) -> Result<Option<i64>, PostgresError> {
        sqlx::query_scalar(
            "UPDATE tenants SET usage_revision = usage_revision + 1 \
             WHERE tenant_id = $1 RETURNING usage_revision",
        )
        .bind(tenant.as_uuid())
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| self.error(e))
    }

    /// One consistent read of the inputs and purge fence, or none for a removed tenant.
    pub async fn usage_state(&self, tenant: TenantId) -> Result<Option<UsageState>, PostgresError> {
        sqlx::query_as(
            "SELECT created_at, usage_revision AS revision, \
              (SELECT CASE WHEN count(*) = count(ended_fence_generation) \
                      THEN coalesce(max(ended_fence_generation), 0) END \
               FROM purges WHERE tenant_id = $1) AS purge, \
              (SELECT count(*) FROM prices WHERE origin = 'user') + \
              (SELECT count(*) FROM model_aliases) AS prices, \
              ARRAY(SELECT updated_at FROM person_identities WHERE tenant_id = $1 \
                    ORDER BY identity_kind, identity) AS identities \
             FROM tenants WHERE tenant_id = $1",
        )
        .bind(tenant.as_uuid())
        .fetch_optional(&self.pool)
        .await
        .map_err(|e| self.error(e))
    }
}

/// The dimensions a call line adds to its copy. Empty fields are unknown.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct CallClass {
    /// Login or installation.
    pub account: String,
    /// Which kind of account the call names.
    pub account_kind: String,
    /// Person resolved from the line's identities.
    pub person_id: String,
    /// How the request was billed.
    pub billing_kind: String,
    /// Who started the turn.
    pub started_by: String,
    /// The response model when the provider resolved a different one.
    pub call_model: Option<ModelId>,
    /// Served or requested speed, including the linked telemetry.
    pub speed: Option<Speed>,
    /// The tier in force for pricing this call.
    pub service_tier: Option<ServiceTier>,
}

/// The subset of a tenant's lists to refresh.
#[derive(Clone, Copy)]
pub enum Holders<'a> {
    /// Every session, including those whose transcripts have expired.
    All,
    /// A batch of at most `IDS_PER_QUERY` session ids.
    Sessions(&'a [SessionId]),
}

impl Holders<'_> {
    fn condition(self) -> String {
        match self {
            Self::All => "1".into(),
            Self::Sessions(_) => format!("session_id IN {SESSIONS}"),
        }
    }

    fn query(
        self,
        client: &clickhouse::Client,
        tenant: TenantId,
        sql: &str,
    ) -> clickhouse::query::Query {
        let query = client.query(sql).param("tenant_id", tenant.to_string());
        match self {
            Self::All => query,
            Self::Sessions(ids) => query.param(
                "sessions",
                ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ),
        }
    }
}

impl ClickHouse {
    /// Failed requests whose cost is unknown have no call copy. Publish them
    /// with the calls so coverage cannot mix generations.
    pub async fn aborted_requests(
        &self,
        tenant: TenantId,
    ) -> Result<Vec<(i64, String)>, ClickHouseError> {
        self.client
            .query(&format!(
                "SELECT toUnixTimestamp64Nano(ts), toString({}) FROM core_error \
             WHERE tenant_id = {{tenant_id:UUID}} AND is_cost_unknown ORDER BY ts, event_id",
                scry_query::HARNESS_SQL
            ))
            .param("tenant_id", tenant.to_string())
            .fetch_all()
            .await
            .map_err(|e| self.error(e))
    }

    /// Streams one holder at a time. Repeated inserts put identical parts next to each other.
    pub async fn read_call_copies<E: std::error::Error + Send + Sync + 'static>(
        &self,
        tenant: TenantId,
        holders: Holders<'_>,
        mut visit: impl FnMut(Vec<CallCopyRow>) -> Result<(), E>,
    ) -> Result<(), ClickHouseError> {
        let sql = format!(
            "SELECT ?fields FROM core_call_copy WHERE tenant_id = {{tenant_id:UUID}} AND {} \
            ORDER BY session_id, source_id, part, event_id",
            holders.condition()
        );
        let mut rows = holders
            .query(&self.core, tenant, &sql)
            .fetch::<CallCopy>()
            .map_err(|e| self.error(e))?;
        let mut copies = Vec::new();
        while let Some(row) = rows.next().await.map_err(|e| self.error(e))? {
            let copy = CallCopyRow::from(row);
            if copies
                .last()
                .is_some_and(|last: &CallCopyRow| last.session_id != copy.session_id)
            {
                visit(std::mem::take(&mut copies)).map_err(|e| self.error(e))?;
            }
            copies.push(copy);
        }
        if !copies.is_empty() {
            visit(copies).map_err(|e| self.error(e))?;
        }
        Ok(())
    }

    /// Streams the current call-line batches, including the identity mappings in force now.
    pub async fn read_call_classes(
        &self,
        tenant: TenantId,
        holders: Holders<'_>,
        mut visit: impl FnMut(SessionId, EventId, CallClass),
    ) -> Result<(), ClickHouseError> {
        #[derive(Row, Deserialize)]
        struct Fact {
            #[serde(with = "id")]
            session_id: SessionId,
            #[serde(with = "id")]
            llm_call_id: EventId,
            account: String,
            account_kind: String,
            person_id: String,
            billing_kind: String,
            started_by: String,
            call_model: Option<ModelId>,
            speed: Option<Speed>,
            service_tier: Option<ServiceTier>,
        }
        let sql = format!(
            "SELECT DISTINCT ?fields FROM (SELECT * REPLACE (nullIf(call_model, '') AS call_model, nullIf(speed, '') AS speed, \
                nullIf(service_tier, '') AS service_tier) FROM {}) \
             ORDER BY session_id, llm_call_id, account, account_kind, person_id, billing_kind, started_by, call_model, speed, service_tier",
            stored_call_lines_sql(TenantCondition::Bound, &holders.condition())
        );
        let mut rows = holders
            .query(&self.client, tenant, &sql)
            .fetch::<Fact>()
            .map_err(|e| self.error(e))?;
        while let Some(fact) = rows.next().await.map_err(|e| self.error(e))? {
            visit(
                fact.session_id,
                fact.llm_call_id,
                CallClass {
                    account: fact.account,
                    account_kind: fact.account_kind,
                    person_id: fact.person_id,
                    billing_kind: fact.billing_kind,
                    started_by: fact.started_by,
                    call_model: fact.call_model,
                    speed: fact.speed,
                    service_tier: fact.service_tier,
                },
            );
        }
        Ok(())
    }

    /// Each session's root repository, as used by the work breakdown. Deleted sessions have none.
    pub async fn read_call_repositories(
        &self,
        tenant: TenantId,
    ) -> Result<BTreeMap<SessionId, String>, ClickHouseError> {
        #[derive(Row, Deserialize)]
        struct Member {
            #[serde(with = "id")]
            session_id: SessionId,
            repository: Option<String>,
        }
        let sql = format!(
            "SELECT session_id, repository FROM \
            (SELECT session_id, root_session_id FROM core_session_fact FINAL WHERE tenant_id = {{tenant_id:UUID}}) AS members \
            INNER JOIN (SELECT session_id AS root_session_id, {} AS repository FROM core_session_fact FINAL \
                WHERE tenant_id = {{tenant_id:UUID}}) AS roots USING root_session_id ORDER BY session_id",
            project_sql("git_repository_url")
        );
        let query = self
            .client
            .query(&sql)
            .param("tenant_id", tenant.to_string());
        let members = self
            .bind(query, &project_params())?
            .fetch_all::<Member>()
            .await
            .map_err(|e| self.error(e))?;
        Ok(members
            .into_iter()
            .filter_map(|m| Some((m.session_id, m.repository?)))
            .collect())
    }

    /// Counts only this tenant's records on the streams that the scan with this cursor reads.
    pub async fn unread_records(
        &self,
        tenant: TenantId,
        table: RawTable,
        streams: &[&str],
        done_hi: u64,
    ) -> Result<u64, ClickHouseError> {
        let sql = format!(
            "SELECT count() FROM {table} WHERE {BLOCK_RANGE} AND tenant_id = {{tenant_id:UUID}} AND stream IN {{streams:Array(String)}}"
        );
        self.client
            .query(&sql)
            .param("tenant_id", tenant.to_string())
            .param("streams", streams)
            .param("lo", done_hi.saturating_add(1))
            .param("hi", u64::MAX)
            .fetch_one()
            .await
            .map_err(|e| self.error(e))
    }

    /// The local date of each UTC quarter touching the range, in order. The metric reader uses
    /// this same time zone database, including on days with a clock change.
    #[expect(
        clippy::literal_string_with_formatting_args,
        reason = "ClickHouse query parameters use braces"
    )]
    pub async fn quarter_dates(
        &self,
        range: TimeRange,
        zone: &TimeZone,
    ) -> Result<Vec<String>, ClickHouseError> {
        let first = range.start().timestamp().div_euclid(900);
        let last = (range.end_ns() - 1).div_euclid(900_000_000_000);
        self.client
            .query(
                "SELECT toString(toDate32(fromUnixTimestamp64Nano(\
            ({first:Int64} + toInt64(number)) * 900000000000), {zone:String})) \
            FROM numbers({count:UInt64}) ORDER BY number",
            )
            .param("first", first)
            .param("zone", zone.as_str())
            .param("count", last - first + 1)
            .fetch_all()
            .await
            .map_err(|e| self.error(e))
    }
}
