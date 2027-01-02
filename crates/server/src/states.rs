//! The local agent's numbered snapshots and the changes between them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use scry_agent::{SessionStates, StateTable};
use scry_schema::{SessionId, SessionState, StateIcon, StateTone, TenantId, WaitKind};
use serde::Serialize;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;

use crate::caller::Caller;
use crate::live::LiveEvent;
use crate::{App, Problem, Stores};

#[cfg(test)]
mod tests;

/// The last state reported for each recent or running session, keyed by session id.
#[derive(Serialize, ToSchema)]
pub(crate) struct SessionStateTable {
    /// Snapshot number within this run. Zero before the first pass.
    number: u64,
    /// Pass as `last_event_id` to the live feed. Ignore changes at or below this snapshot's number.
    last_event_id: String,
    sessions: BTreeMap<String, LiveSession>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct LiveSession {
    harness: String,
    native_id: String,
    root: String,
    state: DisplayState,
}

/// One state and the presentation shared by all views of it.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub(crate) struct DisplayState {
    #[serde(flatten)]
    pub(crate) state: SessionState,
    label: &'static str,
    short: &'static str,
    icon: StateIcon,
    tone: StateTone,
    needs_person: bool,
}

impl From<&SessionState> for DisplayState {
    fn from(state: &SessionState) -> Self {
        let words = state.words();
        Self {
            state: state.clone(),
            label: words.label,
            short: words.short,
            icon: words.icon,
            tone: words.tone,
            needs_person: state.needs_person(),
        }
    }
}

impl DisplayState {
    // Even a masked command is message content.
    pub(crate) fn hide_content(&mut self) {
        if let SessionState::OwnWork { work, .. } = &mut self.state {
            work.name = None;
        }
    }
}

// A deletion can precede the next published snapshot and outlive a feed's replay window.
pub(crate) fn visible(
    list: &scry_pipeline::Listed,
    session: SessionId,
    root: SessionId,
    state: &SessionState,
) -> bool {
    let child = match state {
        SessionState::NeedsApproval { in_subagent, .. }
        | SessionState::AskedQuestion { in_subagent, .. } => *in_subagent,
        SessionState::HitLimit { .. }
        | SessionState::WentOn { .. }
        | SessionState::Failed { .. }
        | SessionState::Cancelled { .. }
        | SessionState::Stopped { .. }
        | SessionState::Working { .. }
        | SessionState::OwnWork { .. }
        | SessionState::Finished { .. }
        | SessionState::Unknown => None,
    };
    list.get(session).is_none()
        && list.get(root).is_none()
        && child.is_none_or(|id| list.get(id).is_none())
}

impl SessionStateTable {
    /// The table as of now, as `caller` may see it.
    pub(crate) fn now(app: &App, tenant: TenantId, caller: Caller) -> Self {
        // Capture the feed position first. A racing change can repeat, but cannot be missed.
        let last_event_id = app.live.latest_id().to_string();
        let table = if tenant == app.states.0 {
            Arc::clone(&app.states.1.borrow())
        } else {
            Arc::default()
        };
        Self::new(&table, last_event_id, caller, &app.deletions.listed())
    }

    /// The sessions a person started that wait for them, `None` before the first pass, and how
    /// many work with approvals nothing reports. A subagent isn't another: its approval or
    /// question is its session's state too, and a limit it hit is its session's to handle.
    pub(crate) fn waiting(mut self) -> (Option<BTreeMap<String, LiveSession>>, usize) {
        let roots: BTreeSet<_> = self.sessions.keys().cloned().collect();
        let unseen = self.sessions.values().filter(|session| {
            let state = &session.state.state;
            matches!(
                state,
                SessionState::Working {
                    can_see_approvals: false,
                    ..
                }
            )
        });
        let unseen = unseen
            .map(|session| &session.root)
            .collect::<BTreeSet<_>>()
            .len();
        self.sessions.retain(|id, session| {
            session.state.needs_person && (session.root == *id || !roots.contains(&session.root))
        });
        ((self.number > 0).then_some(self.sessions), unseen)
    }

    fn new(
        table: &StateTable,
        last_event_id: String,
        caller: Caller,
        list: &scry_pipeline::Listed,
    ) -> Self {
        let sessions = table
            .sessions
            .iter()
            .filter(|(id, session)| visible(list, **id, session.root, &session.state))
            .map(|(id, session)| {
                let mut state = DisplayState::from(&session.state);
                if caller.require_content_permission().is_err() {
                    state.hide_content();
                }
                (
                    id.to_string(),
                    LiveSession {
                        harness: session.harness.to_string(),
                        native_id: session.native_id.to_string(),
                        root: session.root.to_string(),
                        state,
                    },
                )
            })
            .collect();
        Self {
            number: table.number,
            last_event_id,
            sessions,
        }
    }
}

/// Reads the current session states without waiting for delivery or storage.
#[utoipa::path(
    get,
    path = "/api/v0/sessions/states",
    tag = "sessions",
    responses(
        (status = 200, description = "The latest table of session states", body = SessionStateTable),
        (status = 500, description = "The caller's tenant wasn't resolved", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn session_states(
    State(app): State<Arc<App>>,
    caller: Caller,
) -> Result<Json<SessionStateTable>, Problem> {
    let tenant = app.tenant(caller).await?;
    Ok(Json(SessionStateTable::now(&app, tenant, caller)))
}

pub(crate) fn start(
    stores: &Arc<Stores>,
    tenant: TenantId,
    states: &Arc<SessionStates>,
    events: &broadcast::Sender<LiveEvent>,
    tracker: &tokio_util::task::TaskTracker,
    cancel: &CancellationToken,
) -> (TenantId, watch::Receiver<Arc<StateTable>>) {
    // Restoring waits must not delay the listeners or prevent the collector starting.
    let store = Arc::clone(stores);
    let evidence = Arc::clone(states);
    let stop = cancel.clone();
    tracker.spawn(async move {
        let restore = async {
            let query = scry_feature_attention::open_waits(tenant, crate::link::now()).ok()?;
            store.clickhouse.fetch(&query).await.ok()
        };
        let waits = tokio::select! {
            () = stop.cancelled() => return,
            result = tokio::time::timeout(std::time::Duration::from_secs(1), restore) => result.ok().flatten(),
        };
        if waits.is_none() {
            tracing::warn!("could not restore open permission requests, using live evidence");
        }
        evidence.seed(waits.into_iter().flatten()
            .filter(|wait| wait.kind == WaitKind::Permission)
            .map(|wait| (wait.session_id, wait.wait_id, wait.started_at)));
    });
    // Take the baseline before serving. A change between spawning and the first poll
    // must reach a subscriber that read the initial table.
    let mut tables = states.subscribe();
    let previous = Arc::clone(&tables.borrow_and_update());
    tracker.spawn(changes(
        tenant,
        tables.clone(),
        previous,
        events.clone(),
        cancel.clone(),
    ));
    (tenant, tables)
}

async fn changes(
    tenant_id: TenantId,
    mut tables: watch::Receiver<Arc<StateTable>>,
    mut previous: Arc<StateTable>,
    events: broadcast::Sender<LiveEvent>,
    cancel: CancellationToken,
) {
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            changed = tables.changed() => if changed.is_err() { return; },
        }
        let next = Arc::clone(&tables.borrow_and_update());
        // An expired session falls back to its stored outcome. No live state represents removal.
        // A snapshot reader may have seen an intermediate value coalesced by watch.
        if next.number > previous.number + 1
            || previous
                .sessions
                .keys()
                .any(|id| !next.sessions.contains_key(id))
        {
            let _ = events.send(LiveEvent::Resync);
        }
        for (&session_id, session) in &next.sessions {
            if previous.sessions.get(&session_id) != Some(session) {
                let _ = events.send(LiveEvent::StateChanged {
                    tenant_id,
                    number: next.number,
                    session_id,
                    root_id: session.root,
                    state: (&session.state).into(),
                });
            }
        }
        previous = next;
    }
}
