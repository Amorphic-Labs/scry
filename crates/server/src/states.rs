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
        Self::new(&app.state_table(tenant), last_event_id, caller)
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

    fn new(table: &StateTable, last_event_id: String, caller: Caller) -> Self {
        let sessions = table
            .sessions
            .iter()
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

pub(crate) struct LocalStates {
    pub(crate) tenant: TenantId,
    pub(crate) tables: watch::Receiver<Arc<StateTable>>,
    pub(crate) agent: Arc<SessionStates>,
}

impl App {
    /// The current states of `tenant`'s sessions, without the deleted ones.
    pub(crate) fn state_table(&self, tenant: TenantId) -> Arc<StateTable> {
        if tenant != self.states.tenant {
            return Arc::default();
        }
        let mut table = Arc::clone(&self.states.tables.borrow());
        let listed = self.deletions.listed();
        let is_visible = |id: SessionId, session: &scry_agent::LiveSession| {
            visible(&listed, id, session.root, &session.state)
        };
        if !table
            .sessions
            .iter()
            .all(|(id, session)| is_visible(*id, session))
        {
            let table = Arc::make_mut(&mut table);
            table
                .sessions
                .retain(|id, session| is_visible(*id, session));
        }
        table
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
) -> LocalStates {
    // Restoring waits must not delay the listeners or prevent the collector starting.
    let store = Arc::clone(stores);
    let evidence = Arc::clone(states);
    let stop = cancel.clone();
    tracker.spawn(async move {
        let restore = async {
            let query = scry_feature_attention::open_waits(tenant, crate::link::now()).ok()?;
            store.clickhouse.fetch(&query).await.ok()
        };
        let restore_looks = async {
            #[derive(serde::Deserialize)]
            struct Look {
                session_id: scry_schema::SessionId,
                since: String,
            }
            // The agent restores one day of files. A question that closed itself must
            // not reappear on restart just because its file arrives after the seed.
            let query = scry_query::CompiledQuery::<Look>::new(
                "SELECT split_part(fingerprint, ':', 2) AS session_id, split_part(fingerprint, ':went_on:', 2) AS since \
                 FROM inbox_acknowledgements WHERE fingerprint ~ '^attention[.]wait:[0-9a-f]{32}:went_on:' \
                 AND acknowledged_at >= now() - interval '1 day' ORDER BY fingerprint",
                vec![],
            );
            store.postgres.fetch(tenant, &query).await
        };
        let timeout = std::time::Duration::from_secs(1);
        let (waits, looks) = tokio::select! {
            () = stop.cancelled() => return,
            result = async { tokio::join!(tokio::time::timeout(timeout, restore), tokio::time::timeout(timeout, restore_looks)) } => result,
        };
        if let Ok(Ok(looks)) = looks {
            for look in looks {
                if let Ok(since) = look.since.parse() {
                    evidence.looked(look.session_id, since);
                }
            }
        } else {
            tracing::warn!("could not restore acknowledgement times for timed-out questions");
        }
        let waits = waits.ok().flatten();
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
    LocalStates {
        tenant,
        tables,
        agent: Arc::clone(states),
    }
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
