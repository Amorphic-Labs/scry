//! The rows each run of a certified built-in match monitor returned, kept as long as the run log
//! keeps the run (`RUNS_KEPT_SECONDS`) so its overview shows what matched.
//!
//! A plan is certified when every record that can change one of its rows is of the row's session
//! or of a session sharing a call's `event_id` with it, which is what a purge deletes by: the
//! tables its views join by `event_id` are scry-store's `MONITOR_MATCH_INPUT_TABLES`, whose
//! sharing sessions a purge reads. A person's own SQL has no certificate, so its runs keep no rows.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, SecondsFormat, SubsecRound as _, Utc};
use scry_query::{CompiledQuery, ParamValue};
use scry_schema::{SessionId, Sha256Hash, TenantId};
use scry_store::server::monitors::{self as store_monitors, FenceGeneration};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use utoipa::ToSchema;
use uuid::Uuid;

use super::runner::{QueryAnswer, RUNS_KEPT_SECONDS, kept_horizon};
use super::{
    Monitor, MonitorCondition, MonitorOrigin, MonitorPath, MonitorQuery, RunCursor, RunStatusKind,
    StoredMonitor, TENANT_SQL, fetch_monitor, param, text,
};
use crate::api::{PageParams, Params, next_page};
use crate::caller::Caller;
use crate::{App, Problem};

/// The most rows a run keeps, its first in answer order; it records how many it returned.
const ROWS_KEPT_MAX: usize = 100;

/// The column of a certified plan's answer naming the session that owns each row, as 32
/// lower-case hex characters.
const SESSION_COLUMN: &str = "session_id";

/// A built-in match monitor's SQL whose rows scry keeps, checked against the views it reads.
#[derive(Debug)]
pub(crate) struct Certificate {
    /// The built-in monitor's id, the same in every tenant.
    pub(crate) monitor_id: Uuid,
    /// The SHA-256 of its SQL as seeded, lower-case hex: a release that changes the SQL stops
    /// its runs keeping rows until the plan is checked and certified again.
    pub(crate) sql_sha256: &'static str,
    /// Its answer's columns and their ClickHouse types, in order.
    pub(super) columns: &'static [(&'static str, &'static str)],
    /// The records views it reads, each with the SHA-256 of its definition as ClickHouse keeps
    /// it, its database's name taken out; a stored test fails when a migration changes one. A new
    /// certificate or a changed view extends scry-store's `MONITOR_MATCH_INPUT_TABLES` with each
    /// table the view joins by `event_id`.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "only the stored test reads the pins")
    )]
    pub(super) views: &'static [(&'static str, &'static str)],
}

/// `tool_calls`, as certified.
const TOOL_CALLS_VIEW: (&str, &str) = (
    "tool_calls",
    "3e9788b69cda79b6b28a634d0eb996314287bc81c34819865dc2776930155f9e",
);

/// The certified plans: "Agent looping", "Agent stuck" and "Cache missed after idle", as
/// `20261230130044_data_disk_monitor.sql` seeds them.
pub(crate) const CERTIFICATES: [Certificate; 3] = [
    Certificate {
        monitor_id: Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_0019),
        sql_sha256: "409134bd579612a6a5eed4b8041939688e8d119fa8f497fe1b9cff8b8f8d2a58",
        columns: &[
            ("session_id", "String"),
            ("turn_id", "String"),
            ("harness", "String"),
            ("tool", "LowCardinality(String)"),
            ("arguments_digest", "String"),
            ("calls", "UInt64"),
            ("failed_calls", "UInt64"),
            ("first_called_at", "DateTime64(9, 'UTC')"),
            ("last_called_at", "DateTime64(9, 'UTC')"),
        ],
        views: &[TOOL_CALLS_VIEW],
    },
    Certificate {
        monitor_id: Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_001a),
        sql_sha256: "2e11903c8de8a3e908af79369b05c5a403d308cc6f45841e736cb1170aafaf4c",
        columns: &[
            ("session_id", "String"),
            ("tool_call_id", "String"),
            ("harness", "String"),
            ("tool", "LowCardinality(String)"),
            ("started_at", "DateTime64(9, 'UTC')"),
            ("running_minutes", "Int64"),
        ],
        views: &[TOOL_CALLS_VIEW],
    },
    Certificate {
        monitor_id: Uuid::from_u128(0x0000_0000_0000_4000_8000_0000_0000_001b),
        sql_sha256: "8921f4ff94f38b2fe5a2d3b244f85e69c2ae00ec095d3238d177ef5ab004ac47",
        columns: &[
            ("session_id", "String"),
            ("harness", "String"),
            ("misses", "UInt64"),
            ("idle_seconds_max", "Nullable(Int64)"),
            ("last_missed_at", "DateTime64(9, 'UTC')"),
        ],
        views: &[(
            "llm_call_idle_gaps",
            "aed4883c6a270141e7e4e3c64aa7320dc6a44d4b1f802298b4f108a0370e0bd7",
        )],
    },
];

/// A certified run's answer didn't fit its certificate, so the run keeps no rows.
#[derive(Debug, Error)]
pub(super) enum UnfitAnswerError {
    /// Its columns or their types differ from the certificate's.
    #[error("the answer's columns differ from the certified plan's")]
    Columns,
    /// A row's session cell isn't a session id.
    #[error("row {ordinal} names no session in its `{SESSION_COLUMN}` column")]
    Session { ordinal: usize },
}

impl Certificate {
    /// The certificate of `monitor`'s plan: a built-in match monitor running the SQL certified
    /// for its id. `None` for every other monitor, a person's own SQL among them.
    pub(super) fn of(monitor: &Monitor) -> Option<&'static Self> {
        let (
            MonitorOrigin::Builtin { .. },
            MonitorCondition::Match { .. },
            MonitorQuery::Sql { sql, .. },
        ) = (&monitor.origin, &monitor.condition, &monitor.query)
        else {
            return None;
        };
        let digest = Sha256Hash::of(sql.as_bytes()).to_string();
        CERTIFICATES.iter().find(|certificate| {
            certificate.monitor_id == monitor.id && certificate.sql_sha256 == digest
        })
    }

    /// What `tenant`'s run of the certified monitor, due at `scheduled_at` and run at `ran_at`,
    /// keeps of `answer`, whose query began after it took `capture_generation`: its first
    /// [`ROWS_KEPT_MAX`] rows, each with its session and its alert in `row_alerts`, one per row in
    /// answer order.
    pub(super) fn match_run(
        &'static self,
        tenant: TenantId,
        scheduled_at: DateTime<Utc>,
        ran_at: DateTime<Utc>,
        capture_generation: FenceGeneration,
        answer: &QueryAnswer,
        row_alerts: &[Option<Uuid>],
    ) -> Result<store_monitors::MatchRun, UnfitAnswerError> {
        let is_certified_shape = answer.columns.len() == self.columns.len()
            && answer
                .columns
                .iter()
                .zip(&answer.column_types)
                .zip(self.columns)
                .all(|((name, r#type), (certified, certified_type))| {
                    name == certified && &**r#type == *certified_type
                });
        if !is_certified_shape {
            return Err(UnfitAnswerError::Columns);
        }
        let session_column = self
            .columns
            .iter()
            .position(|(name, _)| *name == SESSION_COLUMN)
            .expect("every certified plan names its rows' session");
        let rows: Vec<store_monitors::MatchRow> = answer
            .rows
            .iter()
            .zip(row_alerts)
            .take(ROWS_KEPT_MAX)
            .enumerate()
            .map(|(ordinal, (cells, &alert_id))| {
                let session_id = cells
                    .get(session_column)
                    .and_then(Value::as_str)
                    .and_then(|hex| hex.parse::<SessionId>().ok())
                    .ok_or(UnfitAnswerError::Session { ordinal })?;
                Ok(store_monitors::MatchRow {
                    session_id,
                    alert_id,
                    cells: cells.clone(),
                })
            })
            .collect::<Result<_, _>>()?;
        Ok(store_monitors::MatchRun {
            tenant_id: tenant,
            monitor_id: self.monitor_id,
            scheduled_at,
            ran_at,
            capture_generation,
            sql_sha256: self.sql_sha256,
            columns: self
                .columns
                .iter()
                .map(|(name, r#type)| store_monitors::MatchColumn {
                    name: (*name).to_owned(),
                    r#type: (*r#type).to_owned(),
                })
                .collect(),
            rows_past_bound: u32::try_from(answer.rows.len() - rows.len())
                .expect("a run reads at most 10,000 rows"),
            rows,
        })
    }
}

/// A monitor's runs that returned rows, newest first, each with what scry kept of them, and
/// whether its runs keep rows at all.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MonitorMatchHistory {
    /// Whether scry certified the monitor's plan, so its runs keep the rows they match.
    certification: MonitorMatchCertification,
    /// The page's runs from the run log that returned rows and judged them, newest first, each
    /// with its retention; empty for an uncertified monitor. A run that returned no row isn't
    /// listed.
    runs: Vec<MonitorMatchRun>,
    /// The token of the next page; null on the last.
    #[schema(required = true)]
    next_page_token: Option<String>,
}

/// Whether scry certified a monitor's plan, so its runs keep the rows they match; `kind` names it.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum MonitorMatchCertification {
    /// A built-in match monitor whose SQL scry certified: each run keeps its first
    /// `rows_kept_max` rows for `days_kept` days, and a purge deletes the rows of the sessions it
    /// touches.
    Certified {
        /// The SHA-256 of the certified SQL, lower-case hex.
        sql_sha256: String,
        /// How many days a run's rows are kept.
        days_kept: u32,
        /// The most rows a run keeps, its first in answer order.
        rows_kept_max: u32,
    },
    /// Any other monitor, a person's own SQL among them: its runs keep no rows, and each alert
    /// keeps only its key.
    Uncertified,
}

/// One run of a certified monitor that returned rows, as the run log lists it.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MonitorMatchRun {
    /// When the run was due: with the monitor, the run's identity in the runs list.
    scheduled_at: DateTime<Utc>,
    /// When it ran, from which its rows are kept `days_kept` days.
    ran_at: DateTime<Utc>,
    /// What scry kept of its rows.
    retention: MonitorMatchRetention,
}

/// What scry kept of a run's rows; `kind` names it.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum MonitorMatchRetention {
    /// It kept its first rows, at most the certification's `rows_kept_max`.
    Kept {
        /// The answer's columns and their ClickHouse types, in order.
        columns: Vec<MonitorMatchColumn>,
        /// How many rows the query returned, past the most a run keeps too.
        row_count: u32,
        /// How many rows it kept; those of them a purge has deleted since are missing from
        /// `rows`.
        rows_kept: u32,
        /// The kept rows a purge hasn't deleted, in answer order.
        rows: Vec<MonitorMatchRow>,
    },
    /// A purge of the tenant was running, so it kept none.
    Withheld {
        /// When the earliest such purge started.
        since: DateTime<Utc>,
        /// How many rows the query returned.
        row_count: u32,
    },
    /// It ran before the days runs are kept, so its rows are gone.
    Expired,
    /// Its rows were never written: writing them failed, or it ran before scry kept a run's
    /// rows.
    NotKept,
}

/// One column of a monitor match run's answer.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct MonitorMatchColumn {
    /// Its name, as the query spells it.
    name: String,
    /// Its ClickHouse type, such as `UInt64`.
    r#type: String,
}

impl From<store_monitors::MatchColumn> for MonitorMatchColumn {
    fn from(column: store_monitors::MatchColumn) -> Self {
        let store_monitors::MatchColumn { name, r#type } = column;
        Self { name, r#type }
    }
}

/// One row a run kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub(crate) struct MonitorMatchRow {
    /// Its place in the answer, from 0, so rows that share a key stay apart.
    ordinal: u32,
    /// The alert its key held after the run; null when the run knows of no open one: opening
    /// it failed, or another runner ended or fired it first.
    #[schema(required = true)]
    alert_id: Option<Uuid>,
    /// Its values, in the order of `columns`.
    cells: Vec<Value>,
}

/// A run as `core_monitor_run` lists it.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListedRun {
    scheduled_at: DateTime<Utc>,
    ran_at: DateTime<Utc>,
}

/// A listed run's record in `monitor_match_runs`, with its rows.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredMatchRun {
    /// The listed run's place in the page, from 1.
    position: usize,
    columns: Vec<store_monitors::MatchColumn>,
    row_count: u32,
    rows_kept: u32,
    withheld_since: Option<DateTime<Utc>>,
    rows: Vec<MonitorMatchRow>,
}

impl MonitorMatchRun {
    /// `listed` with what its record `stored` kept; with none, expired when it ran before
    /// `horizon`, as each runner pass deletes such records, and not kept otherwise, since the
    /// runner keeps a run's rows before the run log records it.
    fn of(listed: ListedRun, stored: Option<StoredMatchRun>, horizon: DateTime<Utc>) -> Self {
        let ListedRun {
            scheduled_at,
            ran_at,
        } = listed;
        let retention = match stored {
            Some(StoredMatchRun {
                withheld_since: Some(since),
                row_count,
                ..
            }) => MonitorMatchRetention::Withheld { since, row_count },
            Some(StoredMatchRun {
                withheld_since: None,
                columns,
                row_count,
                rows_kept,
                rows,
                ..
            }) => MonitorMatchRetention::Kept {
                columns: columns.into_iter().map(MonitorMatchColumn::from).collect(),
                row_count,
                rows_kept,
                rows,
            },
            None if ran_at < horizon => MonitorMatchRetention::Expired,
            None => MonitorMatchRetention::NotKept,
        };
        Self {
            scheduled_at,
            ran_at,
            retention,
        }
    }
}

/// Lists a monitor's latest runs that returned rows, each with what scry kept of them: a
/// certified built-in match monitor keeps a run's rows for the days runs are kept, and any other
/// monitor keeps none.
#[utoipa::path(
    get,
    path = "/api/v0/monitors/{monitor_id}/matches",
    tag = "monitors",
    params(("monitor_id" = Uuid, Path, description = "The monitor's id"), PageParams),
    responses(
        (status = 200, description = "The monitor match runs", body = MonitorMatchHistory),
        (status = 400, description = "A parameter doesn't parse or is out of range", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "No monitor has this id", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn list_matches(
    State(app): State<Arc<App>>,
    caller: Caller,
    MonitorPath(monitor_id): MonitorPath,
    Params(page): Params<PageParams>,
) -> Result<Json<MonitorMatchHistory>, Problem> {
    let tenant = app.reader_tenant(caller).await?;
    read_match_history(&app, tenant, monitor_id, &page, clock)
        .await
        .map(Json)
}

/// `page` of `tenant`'s monitor `monitor_id`'s runs that returned rows, newest first, each with
/// what scry kept of them as of `now`, which it calls once it has read their records.
pub(super) async fn read_match_history(
    app: &App,
    tenant: TenantId,
    monitor_id: Uuid,
    page: &PageParams,
    now: impl FnOnce() -> DateTime<Utc>,
) -> Result<MonitorMatchHistory, Problem> {
    let limit = page.limit_or_default();
    let before = page
        .cursor::<RunCursor>()?
        .map_or(i64::MAX, |cursor| cursor.scheduled_at_nanos);
    let StoredMonitor { monitor, .. } = fetch_monitor(app, tenant, monitor_id).await?.applied();
    let Some(certificate) = Certificate::of(&monitor) else {
        return Ok(MonitorMatchHistory {
            certification: MonitorMatchCertification::Uncertified,
            runs: Vec::new(),
            next_page_token: None,
        });
    };
    let certification = MonitorMatchCertification::Certified {
        sql_sha256: certificate.sql_sha256.to_owned(),
        days_kept: u32::try_from(RUNS_KEPT_SECONDS / 86_400).expect("the days kept fit"),
        rows_kept_max: u32::try_from(ROWS_KEPT_MAX).expect("the row bound fits"),
    };

    // The run log's runs, a page past `limit`, then their records in one read.
    let mut listed: Vec<ListedRun> = app
        .stores
        .clickhouse
        .fetch(&listed_runs_query(monitor_id, before, limit + 1))
        .await
        .map_err(Problem::internal)?;
    let next_page_token = next_page(&mut listed, limit).map(|last| {
        RunCursor {
            scheduled_at_nanos: last
                .scheduled_at
                .timestamp_nanos_opt()
                .expect("a stored due time fits Int64 nanoseconds"),
        }
        .to_string()
    });
    let stored: Vec<StoredMatchRun> = app
        .stores
        .postgres
        .fetch(tenant, &match_runs_query(monitor_id, &listed))
        .await
        .map_err(Problem::internal)?;

    // A pass deletes a record once its run ran before the horizon at the pass's time, so a
    // horizon taken after the lookup is past every run whose record a pass deleted before it.
    let horizon = kept_horizon(now());
    let mut stored = stored.into_iter().peekable();
    let runs = listed
        .into_iter()
        .enumerate()
        .map(|(index, run)| {
            let record = stored.next_if(|record| record.position == index + 1);
            MonitorMatchRun::of(run, record, horizon)
        })
        .collect();
    Ok(MonitorMatchHistory {
        certification,
        runs,
        next_page_token,
    })
}

/// The matches list's clock: which runs ran before the days runs are kept.
#[expect(
    clippy::disallowed_methods,
    reason = "a run's rows expire a fixed time after it ran"
)]
fn clock() -> DateTime<Utc> {
    Utc::now()
}

/// Monitor `monitor_id`'s `limit` latest runs due before `before_nanos` that returned rows and
/// judged them, newest first: a run whose query failed or whose rows didn't fit kept none.
fn listed_runs_query(monitor_id: Uuid, before_nanos: i64, limit: u32) -> CompiledQuery<ListedRun> {
    CompiledQuery::new(
        format!(
            "SELECT scheduled_at, ran_at FROM core_monitor_run \
             WHERE {TENANT_SQL} AND monitor_id = {{monitor_id:UUID}} \
             AND scheduled_at < fromUnixTimestamp64Nano({{before:Int64}}, 'UTC') \
             AND groups_returned > 0 AND status IN {{judged:Array(String)}} \
             ORDER BY scheduled_at DESC LIMIT {{limit:UInt32}}"
        ),
        vec![
            text("monitor_id", monitor_id.to_string()),
            param("before", ParamValue::Int64(before_nanos)),
            param(
                "judged",
                ParamValue::TextList(
                    [RunStatusKind::Ok, RunStatusKind::WriteFailed]
                        .map(|status| status.as_str().to_owned())
                        .into(),
                ),
            ),
            param("limit", ParamValue::UInt32(limit)),
        ],
    )
}

/// The records in `monitor_match_runs` of monitor `monitor_id`'s `listed` runs, by their primary
/// key, each with its listed run's place and its rows in answer order, in the order of `listed`.
fn match_runs_query(monitor_id: Uuid, listed: &[ListedRun]) -> CompiledQuery<StoredMatchRun> {
    CompiledQuery::new(
        "SELECT listed.position, r.columns, r.row_count, r.rows_kept, r.withheld_since, \
           coalesce((SELECT jsonb_agg(jsonb_build_object('ordinal', m.ordinal, \
               'alert_id', m.alert_id, 'cells', m.cells) ORDER BY m.ordinal) \
             FROM monitor_match_rows m WHERE m.tenant_id = r.tenant_id \
               AND m.monitor_id = r.monitor_id AND m.scheduled_at = r.scheduled_at), \
             '[]'::jsonb) AS rows \
         FROM unnest($2::text[]) WITH ORDINALITY AS listed (scheduled_at, position) \
         JOIN monitor_match_runs r \
           ON r.monitor_id = $1::uuid AND r.scheduled_at = listed.scheduled_at::timestamptz \
         ORDER BY listed.position",
        vec![
            text("monitor_id", monitor_id.to_string()),
            param(
                "scheduled_at",
                ParamValue::TextList(
                    listed
                        .iter()
                        .map(|run| stored_due_time(run.scheduled_at))
                        .collect(),
                ),
            ),
        ],
    )
}

/// `scheduled_at` as `monitor_match_runs` keys it: the run log keeps nanoseconds, while a
/// `timestamptz` keeps microseconds, which the store's write cuts to.
fn stored_due_time(scheduled_at: DateTime<Utc>) -> String {
    scheduled_at
        .trunc_subsecs(6)
        .to_rfc3339_opts(SecondsFormat::Micros, true)
}

#[cfg(test)]
mod tests {
    use scry_store::test_util::fence_generation;
    use serde_json::json;

    use super::*;
    use crate::monitors::tests::monitor;
    use crate::monitors::{MonitorScope, Severity};

    /// The built-in loop monitor, running `sql`.
    fn builtin_loop(sql: &str) -> Monitor {
        let [looping, ..] = &CERTIFICATES;
        let mut new = monitor("test.errors", &["session_id"]);
        new.condition = MonitorCondition::Match {
            severity: Severity::Warning,
        };
        new.query = MonitorQuery::Sql {
            sql: sql.to_owned(),
            parameters: Vec::new(),
        };
        Monitor {
            origin: MonitorOrigin::Builtin {
                is_edited: false,
                scope: MonitorScope::Tenant,
            },
            ..Monitor::created(looping.monitor_id, new)
        }
    }

    /// The loop's answer of `rows`, in its certified columns.
    fn loop_answer(rows: Vec<Vec<Value>>) -> QueryAnswer {
        let [looping, ..] = &CERTIFICATES;
        QueryAnswer {
            columns: looping
                .columns
                .iter()
                .map(|(name, _)| (*name).to_owned())
                .collect(),
            column_types: looping
                .columns
                .iter()
                .map(|(_, r#type)| (*r#type).into())
                .collect(),
            rows,
            is_truncated: false,
            read: None,
        }
    }

    /// A loop's row of `session`'s cell.
    fn loop_row(session: Value) -> Vec<Value> {
        let at = "2026-01-02T03:04:05.000000000Z";
        vec![
            session,
            json!("turn"),
            json!("claude-code"),
            json!("Bash"),
            json!("0000000000000001"),
            json!(3),
            json!(3),
            json!(at),
            json!(at),
        ]
    }

    /// The loop's run of `answer`, with `row_alerts`.
    fn loop_run(
        answer: &QueryAnswer,
        row_alerts: &[Option<Uuid>],
    ) -> Result<store_monitors::MatchRun, UnfitAnswerError> {
        let at = DateTime::from_timestamp(1_700_000_000, 0).expect("a valid time");
        CERTIFICATES[0].match_run(
            TenantId::from_uuid(Uuid::nil()),
            at,
            at,
            fence_generation(1),
            answer,
            row_alerts,
        )
    }

    #[test]
    fn a_listed_run_states_what_its_record_kept_and_without_one_whether_it_expired() {
        let at = DateTime::from_timestamp(1_700_000_000, 0).expect("a valid time");
        let listed = |ran_at| ListedRun {
            scheduled_at: at,
            ran_at,
        };
        let stored = |withheld_since, rows| StoredMatchRun {
            position: 1,
            columns: Vec::new(),
            row_count: 340,
            rows_kept: 100,
            withheld_since,
            rows,
        };
        let row = MonitorMatchRow {
            ordinal: 0,
            alert_id: None,
            cells: vec![json!(4)],
        };
        let wire = |run| serde_json::to_value(run).expect("serializes");
        let horizon = at;
        let earlier = at - chrono::TimeDelta::microseconds(1);

        assert_eq!(
            wire(MonitorMatchRun::of(
                listed(at),
                Some(stored(None, vec![row])),
                horizon
            )),
            json!({
                "scheduled_at": at,
                "ran_at": at,
                "retention": {
                    "kind": "kept",
                    "columns": [],
                    "row_count": 340,
                    "rows_kept": 100,
                    "rows": [{ "ordinal": 0, "alert_id": null, "cells": [4] }],
                },
            })
        );
        // A record past the horizon, which the next pass deletes, still says what it kept.
        assert_eq!(
            wire(MonitorMatchRun::of(
                listed(earlier),
                Some(stored(Some(at), Vec::new())),
                horizon
            ))["retention"],
            json!({ "kind": "withheld", "since": at, "row_count": 340 })
        );
        assert_eq!(
            wire(MonitorMatchRun::of(listed(earlier), None, horizon))["retention"],
            json!({ "kind": "expired" })
        );
        // A pass deletes only the records that ran before the horizon.
        assert_eq!(
            wire(MonitorMatchRun::of(listed(at), None, horizon))["retention"],
            json!({ "kind": "not_kept" })
        );
    }

    #[test]
    fn a_listed_due_time_is_looked_up_at_the_microsecond_the_store_kept() {
        let due = DateTime::from_timestamp(1_700_000_000, 123_456_789).expect("a valid time");
        assert_eq!(stored_due_time(due), "2023-11-14T22:13:20.123456Z");
    }

    #[test]
    fn the_seeded_loop_query_is_certified_only_for_its_own_monitor() {
        let sql =
            include_str!("../../../store/migrations/postgres/20261230130044_data_disk_monitor.sql")
                .split("$sql$")
                .nth(1)
                .expect("the first seeded match query is Agent looping");
        let mut monitor = builtin_loop(sql);
        let certificate = Certificate::of(&monitor).expect("the seeded query is certified");
        assert_eq!(certificate.monitor_id, monitor.id);
        monitor.id = Uuid::nil();
        assert!(Certificate::of(&monitor).is_none());
    }

    #[test]
    fn a_builtin_monitor_running_other_sql_than_its_certified_has_no_certificate() {
        assert!(Certificate::of(&builtin_loop("SELECT 1")).is_none());
    }

    #[test]
    fn an_answer_whose_columns_or_session_cells_differ_from_the_certificate_keeps_nothing() {
        let session = || json!("0123456789abcdef0123456789abcdef");
        let mut retyped = loop_answer(vec![loop_row(session())]);
        let mut types = retyped.column_types.into_vec();
        types[5] = "Int64".into();
        retyped.column_types = types.into();
        let mut renamed = loop_answer(vec![loop_row(session())]);
        renamed.columns[5] = "call_count".to_owned();
        let mut widened = loop_answer(vec![[loop_row(session()), vec![json!(1)]].concat()]);
        widened.columns.push("extra".to_owned());
        let mut types = widened.column_types.into_vec();
        types.push("UInt8".into());
        widened.column_types = types.into();
        for answer in [retyped, renamed, widened] {
            assert!(matches!(
                loop_run(&answer, &[None]),
                Err(UnfitAnswerError::Columns)
            ));
        }

        for cell in [json!("not-hex"), json!(42)] {
            let answer = loop_answer(vec![loop_row(cell)]);
            assert!(matches!(
                loop_run(&answer, &[None]),
                Err(UnfitAnswerError::Session { ordinal: 0 })
            ));
        }
    }

    #[test]
    fn a_run_within_the_row_limit_has_no_rows_past_the_bound() {
        let answer = loop_answer(vec![loop_row(json!("0123456789abcdef0123456789abcdef"))]);
        let run = loop_run(&answer, &[None]).expect("fits");
        assert_eq!(run.rows.len(), 1);
        assert_eq!(run.rows_past_bound, 0);
    }

    #[test]
    fn a_run_keeps_its_first_100_rows_in_answer_order_with_their_alerts_and_counts_the_rest() {
        let sessions: Vec<String> = (0..101_u32).map(|i| format!("{i:032x}")).collect();
        let alerts: Vec<Option<Uuid>> = (0..101_u128)
            .map(|i| (i % 2 == 0).then(|| Uuid::from_u128(i)))
            .collect();
        let answer = loop_answer(
            sessions
                .iter()
                .map(|session| loop_row(json!(session)))
                .collect(),
        );
        let run = loop_run(&answer, &alerts).expect("fits");
        assert_eq!(run.rows_past_bound, 1);
        let kept: Vec<(String, Option<Uuid>)> = run
            .rows
            .iter()
            .map(|row| (row.session_id.to_string(), row.alert_id))
            .collect();
        let first: Vec<(String, Option<Uuid>)> = sessions
            .iter()
            .cloned()
            .zip(alerts.iter().copied())
            .take(100)
            .collect();
        assert_eq!(kept, first);
    }
}
