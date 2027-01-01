//! Activity across sessions, counted once per session at each instant.

mod interval;
#[cfg(test)]
mod stored_tests;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

use axum::Json;
use axum::extract::{Query, State};
use scry_feature_sessions::{
    ActivityFilter, ActivitySessionRow, ActivityStepKind, ActivityStepsRow, STEP_BATCH_MAX,
    activity_retries, activity_sessions, activity_steps,
};
use scry_query::TimeRange;
use scry_schema::{HarnessKind, SessionId, TenantId};
use serde::Serialize;
use tokio::sync::{OnceCell, Semaphore};
use utoipa::{IntoParams, ToSchema};

use super::{HarnessFilter, ListParam, clock, parse_choice};
use crate::api::RangeParams;
use crate::caller::Caller;
use crate::metrics::{invalid, parse_instant, set_once};
use crate::{App, Problem};
use interval::{
    ActivitySegment, ActivityState, ActivityValues, Durations, for_display, partition, split,
};

// Large pages amortize the scan of weekly timeline partitions across short sessions.
const BATCH: u32 = 32_000;
const PAGE: u32 = 100;
const PLOT_MAX: u32 = 4096;

/// Sessions with no observed source can miss waits, model calls, or their durations.
/// These counts describe stored evidence. They cannot establish whether capture was enabled.
#[derive(Clone, Debug, Default, Serialize, ToSchema)]
struct ActivityCoverage {
    /// Complete sessions counted in this response, or on this page for a paged read.
    sessions: u64,
    /// Sessions excluded because one timeline exceeds one million spans. Absent when complete.
    #[serde(skip_serializing_if = "Option::is_none")]
    omitted: Option<u64>,
    without_hooks: u64,
    without_telemetry: u64,
    /// Sessions with steps that have no end and are no longer running.
    untimed: u64,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ActivityBuckets {
    items: Vec<ActivityBucket>,
    coverage: ActivityCoverage,
}

#[derive(Debug, Serialize, ToSchema)]
struct ActivityBucket {
    start_ms: i64,
    end_ms: i64,
    /// Agent milliseconds divided by this bucket's actual width in milliseconds.
    average: ActivityValues,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ActivitySessions {
    items: Vec<SessionActivity>,
    coverage: ActivityCoverage,
    /// Pass as `after` to read the next page. Null on the last page.
    #[schema(required = true)]
    next: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
struct SessionActivity {
    session_id: String,
    /// Exact totals before merging the segments for display.
    seconds: ActivityValues,
    segments: Vec<ActivitySegment>,
    has_hooks: bool,
    has_telemetry: bool,
    has_untimed_steps: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub(crate) struct ActivityRepositories {
    items: Vec<RepositoryActivity>,
    coverage: ActivityCoverage,
}

#[derive(Debug, Serialize, ToSchema)]
struct RepositoryActivity {
    /// The session list's canonical repository identity, or null for unknown.
    #[schema(required = true)]
    project: Option<String>,
    agent_hours: ActivityValues,
}

#[derive(Default, IntoParams)]
#[into_params(parameter_in = Query)]
struct Filters {
    /// Harnesses to include. Repeat a filter to match any of its values.
    #[param(required = false, inline)]
    harness: Vec<HarnessFilter>,
    /// Canonical repository identities. Empty text matches unknown.
    #[param(required = false)]
    project: Vec<String>,
    /// Host ids.
    #[param(required = false)]
    host: Vec<String>,
    /// Login accounts.
    #[param(required = false)]
    account: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Buckets,
    Sessions,
    Repositories,
}

#[derive(Debug, PartialEq, Eq)]
struct Request {
    filter: ActivityFilter,
    after: Option<SessionId>,
    width: u32,
}

impl Request {
    fn parse(view: View, pairs: Vec<(String, String)>) -> Result<Self, Problem> {
        let (mut from, mut to, mut width, mut after) = (None, None, None, None);
        let mut filters = Filters::default();
        let mut ids = Vec::new();
        for (key, value) in pairs {
            let name = key.as_str();
            let id = || {
                value
                    .parse()
                    .map_err(|_| invalid(format!("`{name}` must be a 32-digit hex session id")))
            };
            match name {
                "from" => set_once(&mut from, name, parse_instant(name, &value)?)?,
                "to" => set_once(&mut to, name, parse_instant(name, &value)?)?,
                "project" => filters.project.push(value.to_ascii_lowercase()),
                "host" => filters.host.push(value),
                "account" => filters.account.push(value),
                "harness" => filters
                    .harness
                    .push(parse_choice(ListParam::Harness, &value)?),
                "session_id" if view == View::Sessions => ids.push(id()?),
                "after" if view == View::Sessions => set_once(&mut after, name, id()?)?,
                "pixels" if view == View::Sessions => {
                    set_once(&mut width, name, positive(name, &value)?)?;
                }
                "bucket_seconds" if view == View::Buckets => {
                    set_once(&mut width, name, positive(name, &value)?)?;
                }
                _ => return Err(invalid(format!("unknown parameter `{name}`"))),
            }
        }
        let range = match (from, to) {
            (Some(start), Some(end)) if start.timestamp_millis() < end.timestamp_millis() => {
                Some(TimeRange::new(start, end)?)
            }
            (None, None) if !ids.is_empty() => None,
            _ => {
                return Err(invalid(
                    "give both `from` and `to` with a positive range in milliseconds".to_owned(),
                ));
            }
        };
        let width = match view {
            View::Buckets => width.ok_or_else(|| invalid("missing `bucket_seconds`".to_owned()))?,
            View::Sessions => width
                .filter(|&n| n <= PLOT_MAX)
                .ok_or_else(|| invalid(format!("give `pixels` from 1 to {PLOT_MAX}")))?,
            View::Repositories => 1,
        };
        Ok(Self {
            filter: ActivityFilter {
                range,
                ids,
                harnesses: filters.harness.into_iter().map(HarnessKind::from).collect(),
                projects: filters.project,
                hosts: filters.host,
                accounts: filters.account,
            },
            after,
            width,
        })
    }
}

fn positive(name: &str, value: &str) -> Result<u32, Problem> {
    value
        .parse()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| invalid(format!("`{name}` must be a positive integer")))
}

struct Session {
    id: SessionId,
    project: Option<String>,
    segments: Vec<ActivitySegment>,
    has_hooks: bool,
    has_telemetry: bool,
    has_untimed_steps: bool,
}

struct Steps {
    timeline: Option<ActivityStepsRow>,
    retries: Vec<(i64, i64)>,
}

impl Steps {
    fn session(self, row: ActivitySessionRow, range: Option<TimeRange>, now_ms: i64) -> Session {
        let running_end = row.is_running.then_some(now_ms);
        let mut start = row.start.timestamp_millis();
        let mut end = running_end
            .unwrap_or_else(|| row.stop.timestamp_millis())
            .min(now_ms);
        if let Some(range) = range {
            start = start.max(range.start().timestamp_millis());
            end = end.min(range.end().timestamp_millis());
        }
        let (origin_ms, timeline) = self
            .timeline
            .map_or_default(|row| (row.origin_ms, row.spans));
        let has_hooks = row.has_session_hook
            || timeline
                .iter()
                .any(|span| matches!(span.2, ActivityStepKind::HookRun | ActivityStepKind::Wait));
        let has_untimed_steps = !row.is_running && timeline.iter().any(|span| span.1.is_none());
        let spans = timeline
            .into_iter()
            .filter_map(|(start_ms, stop, kind, error)| {
                Some(ActivitySegment {
                    start_ms: origin_ms + start_ms,
                    end_ms: stop.map(|end| origin_ms + end).or(running_end)?,
                    state: ActivityState::of(kind, error),
                })
            });
        let retries = self
            .retries
            .into_iter()
            .map(|(start_ms, end_ms)| ActivitySegment {
                start_ms,
                end_ms,
                state: ActivityState::Failed,
            });
        Session {
            id: row.id,
            project: row.project,
            segments: partition(start, end, spans.chain(retries)),
            has_hooks,
            has_telemetry: row.has_telemetry,
            has_untimed_steps,
        }
    }
}

type Totals = BTreeMap<Option<String>, Durations>;

pub(crate) struct Reads {
    buckets: Pending<Vec<Durations>>,
    repositories: Pending<Totals>,
    workers: Arc<Semaphore>,
}

impl Default for Reads {
    fn default() -> Self {
        Self {
            buckets: Pending::default(),
            repositories: Pending::default(),
            // Bound the CPU work that follows the four shared database reader turns.
            workers: Arc::new(Semaphore::new(4)),
        }
    }
}

struct Summary<T> {
    tenant: TenantId,
    request: Request,
    answer: OnceCell<Result<Answer<T>, Problem>>,
}

// Share identical, concurrent summaries only. The last reader drops the result, so a
// refresh always sees new timeline batches and reevaluates running sessions.
#[derive(Default)]
struct Pending<T>(Mutex<Vec<Weak<Summary<T>>>>);

impl<T> Pending<T> {
    fn join(&self, tenant: TenantId, request: Request) -> Arc<Summary<T>> {
        let mut pending = self.0.lock().expect("activity reads lock");
        pending.retain(|entry| entry.strong_count() > 0);
        if let Some(active) = pending.iter().filter_map(Weak::upgrade).find(|entry| {
            entry.tenant == tenant && entry.request == request && !entry.answer.initialized()
        }) {
            return active;
        }
        let summary = Arc::new(Summary {
            tenant,
            request,
            answer: OnceCell::new(),
        });
        pending.push(Arc::downgrade(&summary));
        summary
    }
}

#[derive(Clone)]
struct Answer<T> {
    items: T,
    coverage: ActivityCoverage,
    next: Option<String>,
}

// Pending purges still have facts. Count neither their time nor their steps.
fn omit_deleted(
    app: &App,
    rows: &mut Vec<ActivitySessionRow>,
    timelines: &mut Vec<ActivityStepsRow>,
) {
    let listed = app.deletions.listed();
    rows.retain(|row| listed.get(row.id).is_none());
    timelines.retain(|group| listed.get(group.id).is_none());
}

async fn read<T: Send + 'static>(
    app: &App,
    tenant: TenantId,
    request: &Request,
    view: View,
    items: T,
    add: impl Fn(&mut T, Session) + Copy + Send + 'static,
) -> Result<Answer<T>, Problem> {
    let now = clock();
    let mut after = request.after;
    let mut answer = Answer {
        items,
        coverage: ActivityCoverage::default(),
        next: None,
    };
    let mut limit = if view == View::Sessions { PAGE } else { BATCH };
    let store = &app.stores.clickhouse;
    loop {
        let query = activity_sessions(tenant, &request.filter, now, after, limit + 1);
        let steps = activity_steps(&query, limit);
        let (mut rows, mut timelines) = tokio::try_join!(store.fetch(&query), store.fetch(&steps))
            .map_err(Problem::internal)?;
        if rows.is_empty() {
            return Ok(answer);
        }
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let scanned = rows.last().map(|row| row.id);
        omit_deleted(app, &mut rows, &mut timelines);
        // Only a scan that returns no rows can advance past a deleted id.
        if rows.is_empty() {
            if !more {
                return Ok(answer);
            }
            after = scanned;
            continue;
        }
        if timelines
            .iter()
            .map(|group| group.spans.len())
            .sum::<usize>()
            > STEP_BATCH_MAX
        {
            // Retry a smaller page from the same cursor. Never count a partial timeline as idle.
            if rows.len() > 1 {
                limit = u32::try_from(rows.len() / 2).expect("bounded page");
                continue;
            }
            *answer.coverage.omitted.get_or_insert(0) += 1;
            after = rows.last().map(|row| row.id);
            if !more || view == View::Sessions {
                answer.next = after.filter(|_| more).map(|id| id.to_string());
                return Ok(answer);
            }
            limit = BATCH;
            continue;
        }
        after = rows.last().map(|row| row.id);
        let retry_ids: Vec<_> = timelines
            .iter()
            .filter(|g| g.has_retries)
            .map(|g| g.id)
            .collect();
        let mut retries = Vec::new();
        for chunk in retry_ids.chunks(1_000) {
            retries.extend(
                store
                    .fetch(&activity_retries(tenant, chunk))
                    .await
                    .map_err(Problem::internal)?,
            );
        }
        let range = request.filter.range;
        let permit = Arc::clone(&app.activity.workers)
            .acquire_owned()
            .await
            .expect("activity semaphore stays open");
        answer = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            // The three queries all order by session id.
            let mut timelines = timelines.into_iter().peekable();
            let mut retries = retries.into_iter().peekable();
            for row in rows {
                // A session can arrive between the two reads.
                while timelines.next_if(|g| g.id < row.id).is_some() {}
                while retries.next_if(|r| r.id < row.id).is_some() {}
                let steps = Steps {
                    timeline: timelines.next_if(|g| g.id == row.id),
                    retries: retries
                        .next_if(|r| r.id == row.id)
                        .map_or_default(|r| r.spans),
                };
                let session = steps.session(row, range, now.timestamp_millis());
                answer.coverage.sessions += 1;
                answer.coverage.without_hooks += u64::from(!session.has_hooks);
                answer.coverage.without_telemetry += u64::from(!session.has_telemetry);
                answer.coverage.untimed += u64::from(session.has_untimed_steps);
                add(&mut answer.items, session);
            }
            answer
        })
        .await
        .map_err(Problem::internal)?;
        if !more || view == View::Sessions {
            if more {
                answer.next = after.map(|id| id.to_string());
            }
            return Ok(answer);
        }
    }
}

/// Average concurrent agents in fixed buckets from the range start, including empty buckets.
#[utoipa::path(get, path = "/api/v0/activity/buckets", tag = "sessions",
    params(RangeParams, Filters, ("bucket_seconds" = u32, Query, minimum = 1, description = "Positive width in seconds, up to 4096 buckets")),
    responses(
        (status = 200, description = "Average agents by state", body = ActivityBuckets),
        (status = 400, description = "Invalid selection or bucket count", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The read failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "The reader is busy", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn buckets(
    State(app): State<Arc<App>>,
    caller: Caller,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Result<Json<ActivityBuckets>, Problem> {
    let request = Request::parse(View::Buckets, pairs)?;
    let range = request.filter.range.expect("buckets require a range");
    let start = range.start().timestamp_millis();
    let end = range.end().timestamp_millis();
    let width = i64::from(request.width) * 1000;
    let count = (end - start + width - 1) / width;
    if count > i64::from(PLOT_MAX) {
        return Err(invalid(format!(
            "choose a wider bucket for at most {PLOT_MAX} buckets"
        )));
    }
    let bins = vec![Durations::default(); usize::try_from(count).expect("bounded bucket count")];
    let tenant = app.reader_tenant(caller).await?;
    let summary = app.activity.buckets.join(tenant, request);
    let answer = summary
        .answer
        .get_or_init(|| {
            read(
                &app,
                tenant,
                &summary.request,
                View::Buckets,
                bins,
                move |bins, session| {
                    for span in session.segments {
                        split(span, start, width, |index, part| bins[index].add(part));
                    }
                },
            )
        })
        .await
        .clone()?;
    let items = answer
        .items
        .into_iter()
        .zip(0_i64..)
        .map(|(bin, index)| {
            let start_ms = start + index * width;
            let end_ms = (start_ms + width).min(end);
            ActivityBucket {
                start_ms,
                end_ms,
                average: bin.per(end_ms - start_ms),
            }
        })
        .collect();
    Ok(Json(ActivityBuckets {
        items,
        coverage: answer.coverage,
    }))
}

/// Read up to 100 sessions in id order. Supply a range, session ids, or both to clip named sessions.
#[utoipa::path(get, path = "/api/v0/activity/sessions", tag = "sessions",
    params(Filters,
        ("from" = Option<DateTime<Utc>>, Query, description = "Inclusive start, required with to"),
        ("to" = Option<DateTime<Utc>>, Query, description = "Exclusive end, required with from"),
        ("session_id" = Option<Vec<String>>, Query, description = "Repeat for each session id"),
        ("after" = Option<String>, Query, description = "Previous page's next id"),
        ("pixels" = u32, Query, minimum = 1, maximum = 4096, description = "1 to 4096 segments per session. Each merged pixel shows its longest state, with ties in priority order.")),
    responses(
        (status = 200, description = "Segments and exact seconds per state", body = ActivitySessions),
        (status = 400, description = "Invalid selection or width", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The read failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "The reader is busy", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn sessions(
    State(app): State<Arc<App>>,
    caller: Caller,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Result<Json<ActivitySessions>, Problem> {
    let request = Request::parse(View::Sessions, pairs)?;
    let pixels = request.width as usize;
    let answer = read(
        &app,
        app.reader_tenant(caller).await?,
        &request,
        View::Sessions,
        Vec::new(),
        move |items, session| {
            let mut total = Durations::default();
            for &span in &session.segments {
                total.add(span);
            }
            items.push(SessionActivity {
                session_id: session.id.to_string(),
                seconds: total.per(1000),
                segments: for_display(session.segments, pixels),
                has_hooks: session.has_hooks,
                has_telemetry: session.has_telemetry,
                has_untimed_steps: session.has_untimed_steps,
            });
        },
    )
    .await?;
    Ok(Json(ActivitySessions {
        items: answer.items,
        coverage: answer.coverage,
        next: answer.next,
    }))
}

/// Agent-hours by repository over the range. Parents and their children count independently.
#[utoipa::path(get, path = "/api/v0/activity/repositories", tag = "sessions",
    params(RangeParams, Filters),
    responses(
        (status = 200, description = "Time by state for each canonical repository", body = ActivityRepositories),
        (status = 400, description = "Invalid selection", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The read failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "The reader is busy", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn repositories(
    State(app): State<Arc<App>>,
    caller: Caller,
    Query(pairs): Query<Vec<(String, String)>>,
) -> Result<Json<ActivityRepositories>, Problem> {
    let request = Request::parse(View::Repositories, pairs)?;
    let tenant = app.reader_tenant(caller).await?;
    let summary = app.activity.repositories.join(tenant, request);
    let answer = summary
        .answer
        .get_or_init(|| {
            read(
                &app,
                tenant,
                &summary.request,
                View::Repositories,
                Totals::new(),
                |items, session| {
                    let total = items.entry(session.project).or_default();
                    for span in session.segments {
                        total.add(span);
                    }
                },
            )
        })
        .await
        .clone()?;
    let items = answer
        .items
        .into_iter()
        .map(|(project, total)| RepositoryActivity {
            project,
            agent_hours: total.per(3_600_000),
        })
        .collect();
    Ok(Json(ActivityRepositories {
        items,
        coverage: answer.coverage,
    }))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn only_matching_concurrent_reads_of_one_tenant_share_results() {
        let pending = Pending::<Totals>::default();
        let request = |width| Request {
            filter: ActivityFilter::default(),
            after: None,
            width,
        };
        let a = TenantId::from_uuid(uuid::Uuid::from_u128(1));
        let b = TenantId::from_uuid(uuid::Uuid::from_u128(2));
        let first = pending.join(a, request(1));
        assert!(Arc::ptr_eq(&first, &pending.join(a, request(1))));
        assert!(!Arc::ptr_eq(&first, &pending.join(b, request(1))));
        assert!(!Arc::ptr_eq(&first, &pending.join(a, request(2))));
        assert!(
            first
                .answer
                .set(Err(invalid("failed read".to_owned())))
                .is_ok()
        );
        assert!(!Arc::ptr_eq(&first, &pending.join(a, request(1))));
    }

    #[test]
    fn a_resume_keeps_the_gap_and_an_old_open_prompt_does_not_hold_the_new_turn() {
        use ActivityState::{Failed, Idle, Model, Tool, Waiting};
        use chrono::DateTime;

        let id = "00000000000000000000000000000001"
            .parse()
            .expect("fixture id");
        let day = 86_400_000;
        let steps = Steps {
            timeline: Some(ActivityStepsRow {
                id,
                has_retries: false,
                origin_ms: 0,
                spans: vec![
                    (-10, Some(1), ActivityStepKind::HookRun, false),
                    (6, Some(2), ActivityStepKind::HookRun, false),
                    (0, Some(5), ActivityStepKind::ToolCall, false),
                    (3, Some(8), ActivityStepKind::ToolCall, false),
                    (2, Some(4), ActivityStepKind::Wait, false),
                    (8, None, ActivityStepKind::Wait, false),
                    (day + 3, Some(day + 12), ActivityStepKind::LlmCall, false),
                ],
            }),
            retries: vec![(day, day + 3)],
        };
        let row = ActivitySessionRow {
            id,
            project: None,
            start: DateTime::UNIX_EPOCH,
            stop: DateTime::from_timestamp_millis(day + 10).expect("fixture end"),
            is_running: false,
            has_session_hook: false,
            has_telemetry: true,
        };
        let session = steps.session(row, None, day + 20);
        assert!(session.has_untimed_steps);
        assert_eq!(
            session
                .segments
                .iter()
                .map(|s| (s.start_ms, s.end_ms, s.state))
                .collect::<Vec<_>>(),
            [
                (0, 2, Tool),
                (2, 4, Waiting),
                (4, 8, Tool),
                (8, day, Idle),
                (day, day + 3, Failed),
                (day + 3, day + 10, Model)
            ]
        );
    }

    proptest! {
        #[test]
        fn arbitrary_parameters_never_panic(
            pairs in prop::collection::vec((
                prop_oneof!["from|to|session_id|after|harness|account|host|project|pixels|bucket_seconds", ".*"],
                ".*",
            ), 0..10),
        ) {
            for view in [View::Sessions, View::Buckets, View::Repositories] {
                if let Ok(request) = Request::parse(view, pairs.clone()) {
                    prop_assert!(request.width > 0);
                    prop_assert!(request.filter.range.is_some() || !request.filter.ids.is_empty());
                }
            }
        }
    }
}
