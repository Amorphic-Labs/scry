//! Reads for the server's in-memory call lists.

use std::collections::BTreeMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use clickhouse::Row;
use scry_query::{
    NEWEST_ROW_ORDER, TenantCondition, TimeRange, TimeZone, project_params, project_sql,
    stored_call_lines_sql,
};
use scry_schema::{
    ArtifactKind, CallCopyRow, EventId, GIT_BRANCH_EVENT_KIND, ModelId, RawTable, ServiceTier,
    SessionId, Speed, TenantId,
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

/// Session membership and work labels published with a count. A later branch
/// move or pull request cannot change the order between pages.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Projects {
    /// Facts can lag calls. A missing member is its own root without a repository.
    pub members: BTreeMap<SessionId, Arc<Project>>,
    links: Arc<Links>,
}

/// Pull requests by repository and branch, then first link time.
type Links = BTreeMap<String, BTreeMap<String, BTreeMap<i64, PullRequest>>>;

/// The root and checkout of a session.
#[derive(Debug, PartialEq, Eq, Deserialize, Row)]
pub struct Project {
    /// Session whose facts supplied this membership.
    #[serde(with = "id")]
    pub session_id: SessionId,
    /// The root owns the checkout, including for a child in a different folder.
    #[serde(with = "id")]
    pub root: SessionId,
    /// Canonical project identity, absent for local paths.
    pub repository: Option<String>,
    /// Branch from the thread or the initial checkout.
    pub branch: Option<String>,
    /// Named branch moves, ordered by UTC nanosecond and name.
    pub moves: Vec<(i64, String)>,
}

impl Project {
    /// The last named branch by this UTC nanosecond, else the thread or initial branch.
    pub fn branch_at(&self, at: i64) -> Option<&str> {
        let end = self.moves.partition_point(|(time, _)| *time <= at);
        self.moves[..end]
            .last()
            .map(|(_, name)| name.as_str())
            .or(self.branch.as_deref())
    }

    /// Whether a named move falls after `from`, up to and including `to`.
    pub fn moves_between(&self, from: i64, to: i64) -> bool {
        let moved = |at| self.moves.partition_point(|(time, _)| *time <= at);
        moved(from) != moved(to)
    }
}

/// One pull request at its first eligible link, with the latest known title.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PullRequest {
    /// Spelling from the first link.
    pub url: String,
    /// Number in the repository.
    pub number: u64,
    /// Most recent nonempty title, if supplied.
    pub title: Option<String>,
}

impl Projects {
    /// Sessions without facts still own their usage.
    pub fn root(&self, session: SessionId) -> SessionId {
        self.members.get(&session).map_or(session, |p| p.root)
    }

    /// The checkout of the owning root, absent while its facts are missing.
    pub fn checkout(&self, session: SessionId) -> Option<&Project> {
        self.members.get(&self.root(session)).map(AsRef::as_ref)
    }

    /// Share the links and the sessions that haven't changed since a previous read.
    pub fn reuse(&mut self, previous: &Self) {
        if self.links == previous.links {
            self.links = Arc::clone(&previous.links);
        }
        for (id, project) in &mut self.members {
            if let Some(old) = previous.members.get(id)
                && old == project
            {
                *project = Arc::clone(old);
            }
        }
    }

    /// Work leading to a pull request belongs to the next one. Review
    /// changes after the last link still belong to that pull request.
    pub fn pull_request(&self, repository: &str, branch: &str, at: i64) -> Option<&PullRequest> {
        let links = self.links.get(repository)?.get(branch)?;
        links
            .range(at..)
            .next()
            .or_else(|| links.last_key_value())
            .map(|(_, link)| link)
    }

    /// Simultaneous links of one branch use the greatest URL.
    pub fn link(&mut self, repository: &str, branch: &str, at: i64, request: PullRequest) {
        let links = Arc::make_mut(&mut self.links)
            .entry(repository.to_owned())
            .or_default()
            .entry(branch.to_owned())
            .or_default();
        if links.get(&at).is_none_or(|old| old.url < request.url) {
            links.insert(at, request);
        }
    }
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

    /// Read the root, checkout history and links together with the counter's
    /// other inputs. No stored token or cost column enters a ranking.
    pub async fn read_call_projects(&self, tenant: TenantId) -> Result<Projects, ClickHouseError> {
        #[derive(Row, Deserialize)]
        struct Link {
            #[serde(with = "id")]
            session_id: SessionId,
            linked_at: i64,
            url: String,
            repo: String,
            pr_number: u64,
            title: Option<String>,
        }
        let sql = format!(
            "SELECT session_id, root_session_id AS root, {project} AS repository, \
                coalesce(nullIf(nullIf(orchestrator_branch, ''), 'HEAD'), \
                         nullIf(nullIf(git_branch, ''), 'HEAD')) AS branch, moves \
             FROM core_session_fact FINAL LEFT JOIN (SELECT session_id, \
                arraySort(groupUniqArray((toUnixTimestamp64Nano(ts), assumeNotNull(title)))) AS moves \
                FROM core_session_event WHERE tenant_id = {{tenant_id:UUID}} AND kind = '{kind}' \
                AND title NOT IN ('', 'HEAD') AND title IS NOT NULL GROUP BY session_id) AS history USING session_id \
             WHERE tenant_id = {{tenant_id:UUID}} ORDER BY session_id",
            project = project_sql("git_repository_url"),
            kind = GIT_BRANCH_EVENT_KIND,
        );
        let query = self
            .client
            .query(&sql)
            .param("tenant_id", tenant.to_string());
        let rows = self
            .bind(query, &project_params())?
            .fetch_all::<Project>()
            .await
            .map_err(|e| self.error(e))?;
        let members: BTreeMap<_, _> = rows
            .into_iter()
            .map(|p| (p.session_id, Arc::new(p)))
            .collect();

        let sql = format!(
            "SELECT session_id, toUnixTimestamp64Nano(ts) AS linked_at, url, \
                lower(assumeNotNull(repository)) AS repo, assumeNotNull(number) AS pr_number, title \
             FROM core_artifact WHERE tenant_id = {{tenant_id:UUID}} AND kind = '{kind}' \
                AND repository IS NOT NULL AND number IS NOT NULL \
             ORDER BY ts, session_id, url, {NEWEST_ROW_ORDER}",
            kind = ArtifactKind::PullRequest.as_str(),
        );
        let rows = self
            .client
            .query(&sql)
            .param("tenant_id", tenant.to_string())
            .fetch_all::<Link>()
            .await
            .map_err(|e| self.error(e))?;
        let mut first = BTreeMap::new();
        for link in rows {
            let Some(root) = members
                .get(&link.session_id)
                .and_then(|p| members.get(&p.root))
            else {
                continue;
            };
            // SSH aliases need not match the host in the pull request URL.
            let Some(repo) = root.repository.as_deref().filter(|repo| {
                repo.strip_suffix(&link.repo)
                    .is_some_and(|prefix| prefix.ends_with('/'))
            }) else {
                continue;
            };
            let (_, _, _, request) =
                first
                    .entry(link.url.to_ascii_lowercase())
                    .or_insert_with(|| {
                        (
                            repo,
                            root.branch_at(link.linked_at),
                            link.linked_at,
                            PullRequest {
                                url: link.url,
                                number: link.pr_number,
                                title: None,
                            },
                        )
                    });
            if link.title.is_some() {
                request.title = link.title;
            }
        }
        let mut projects = Projects::default();
        for (repo, branch, at, request) in first.into_values() {
            if let Some(branch) = branch {
                projects.link(repo, branch, at, request);
            }
        }
        projects.members = members;
        Ok(projects)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn read(moves: &[(u8, i64)]) -> Projects {
        let mut projects = Projects::default();
        for &(n, at) in moves {
            let id = SessionId::from_bytes([n; 16]);
            let project = Project {
                session_id: id,
                root: id,
                repository: Some("repo".to_owned()),
                branch: None,
                moves: vec![(at, "branch".to_owned())],
            };
            projects.members.insert(id, Arc::new(project));
        }
        let request = PullRequest {
            url: "https://github.com/repo/pull/1".to_owned(),
            number: 1,
            title: None,
        };
        projects.link("repo", "branch", 1, request);
        projects
    }

    #[test]
    fn a_later_read_shares_only_what_has_not_changed() {
        let previous = read(&[(1, 10), (2, 10)]);
        let mut next = read(&[(1, 10), (2, 20), (3, 10)]);
        next.reuse(&previous);
        assert_eq!(next, read(&[(1, 10), (2, 20), (3, 10)]));
        let shared = next
            .members
            .iter()
            .filter(|(id, project)| {
                previous
                    .members
                    .get(id)
                    .is_some_and(|old| Arc::ptr_eq(old, project))
            })
            .count();
        assert_eq!(shared, 1);
        assert!(Arc::ptr_eq(&next.links, &previous.links));
    }
}
