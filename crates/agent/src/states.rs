//! Current session evidence, independent of the delivery queue and its acknowledgements.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use chrono::{DateTime, TimeDelta, Utc};
use scry_pipeline::{
    FileFingerprint, Harness, HookFact, HookFold, LiveReading, Liveness, Roots, StateFacts,
    TurnFold, session_state,
};
use scry_sanitizer::Policy;
use scry_schema::{
    EventId, HarnessKind, HookId, NativeId, OwnWork, OwnWorkKind, Owner, SessionId, SessionState,
};
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::AgentError;

type Time = DateTime<Utc>;

#[cfg(test)]
mod tests;

/// The latest completed pass. Number zero means the first pass hasn't run yet.
#[derive(Clone, Debug, Default)]
pub struct StateTable {
    /// Increases only when the contents change, starting at one.
    pub number: u64,
    /// Recent and running sessions by their stored id.
    pub sessions: BTreeMap<SessionId, LiveSession>,
}

/// A session as observed on this host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSession {
    /// The harness that owns this session.
    pub harness: HarnessKind,
    /// The harness's id, for resuming the session.
    pub native_id: NativeId,
    /// The topmost known session, or the session itself.
    pub root: SessionId,
    /// The state including any wait in a descendant.
    pub state: SessionState,
    /// The hook or call behind a wait, if known. Concurrent calls can share a start time.
    pub wait_id: Option<EventId>,
    /// Masked tool name or question for readers with content permission.
    pub wait_detail: Option<Box<str>>,
}

/// Shared by the agent's receivers and the server in the same process.
#[derive(Debug, Default)]
pub struct SessionStates {
    pub(crate) deleted: Arc<scry_pipeline::DeletedSessions>,
    pub(crate) restoring: tokio_util::task::TaskTracker,
    inner: Mutex<Inner>,
    changed: Notify,
    pub(crate) relist: watch::Sender<()>,
    #[cfg(test)]
    pub(crate) listings: watch::Sender<BTreeMap<std::path::PathBuf, u64>>,
    table: watch::Sender<Arc<StateTable>>,
}

#[derive(Debug, Default)]
struct Inner {
    awaiting_seed: bool,
    sessions: BTreeMap<SessionId, Evidence>,
    // File progress may already have closed an unlinked wait in the store.
    seeds: BTreeMap<SessionId, BTreeMap<EventId, Time>>,
    // A restored acknowledgement can arrive before the first file scan.
    looks: BTreeMap<SessionId, Time>,
}

#[derive(Debug)]
struct Evidence {
    harness: HarnessKind,
    native_id: NativeId,
    file: Option<Transcript>,
    hooks: HookFold,
    reading: Option<LiveReading>,
    presence: Presence,
    last_seen: Time,
    looked_at: Option<Time>,
}

/// A failed scan suspends evidence of exit until the next successful scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Presence {
    Unseen,
    Seen,
    Unavailable,
}

#[derive(Debug)]
struct Transcript {
    fingerprint: FileFingerprint,
    fold: Arc<TurnFold>,
    modified: Time,
    parent: Option<SessionId>,
}

fn id(harness: &HarnessKind, native: &NativeId) -> SessionId {
    SessionId::derive(Owner::Harness(harness), &[native])
}

impl SessionStates {
    pub(crate) fn awaiting_seed() -> Self {
        Self {
            inner: Mutex::new(Inner {
                awaiting_seed: true,
                ..Inner::default()
            }),
            ..Self::default()
        }
    }

    /// The latest snapshot, even if it was published before this subscription.
    pub fn subscribe(&self) -> watch::Receiver<Arc<StateTable>> {
        self.table.subscribe()
    }

    /// Merge the store's open permission waits once at startup. Delivery may already have
    /// observed the same hook, or even its answer.
    pub fn seed(&self, asks: impl IntoIterator<Item = (SessionId, EventId, Time)>) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        inner.awaiting_seed = false;
        for (session, wait, at) in asks {
            if self.deleted.listed().get(session).is_some() {
                continue;
            }
            if let Some(known) = inner.sessions.get_mut(&session)
                && known.file.is_some()
            {
                known.hooks.join(HookFact::Ask(wait, at, None, None, None));
            } else {
                let start = inner
                    .seeds
                    .entry(session)
                    .or_default()
                    .entry(wait)
                    .or_insert(at);
                *start = (*start).min(at);
            }
        }
        drop(inner);
        self.changed.notify_one();
    }

    /// Acknowledges a question the harness closed on its own.
    pub fn looked(&self, session: SessionId, at: Time) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = inner.sessions.get_mut(&session) {
            known.looked_at = known.looked_at.max(Some(at));
            drop(inner);
            self.changed.notify_one();
        } else if inner.awaiting_seed {
            let last = inner.looks.entry(session).or_insert(at);
            *last = (*last).max(at);
            drop(inner);
        }
    }

    // The tailer may defer the decision to its next listing, never wait on publication.
    pub(crate) fn tracks(&self, harness: &dyn Harness, path: &std::path::Path) -> Option<bool> {
        let inner = self.inner.try_lock().ok()?;
        if inner.sessions.is_empty() {
            return Some(false);
        }
        let Some(native) = harness.file_session(path) else {
            return Some(false);
        };
        Some(
            inner
                .sessions
                .get(&id(&harness.def().kind, &native))
                .is_some_and(|s| s.reading.is_some() || s.file.is_some()),
        )
    }

    pub(crate) fn file(
        &self,
        harness: &HarnessKind,
        native: &NativeId,
        fingerprint: FileFingerprint,
        fold: &Arc<TurnFold>,
        modified: SystemTime,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let key = id(harness, native);
        if self.deleted.listed().get(key).is_some() {
            return;
        }
        let seeds = inner.seeds.remove(&key);
        let session = inner.entry(harness, native, modified.into());
        for (wait, at) in seeds.into_iter().flatten() {
            session
                .hooks
                .join(HookFact::Ask(wait, at, None, None, None));
        }
        session.file = Some(Transcript {
            fingerprint,
            fold: Arc::clone(fold),
            modified: modified.into(),
            parent: fold.parent_id().map(|parent| id(harness, parent)),
        });
        drop(inner);
        self.changed.notify_one();
    }

    pub(crate) fn removed(
        &self,
        harness: &HarnessKind,
        native: &NativeId,
        fingerprint: FileFingerprint,
    ) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let key = id(harness, native);
        if let Some(session) = inner.sessions.get_mut(&key)
            && session
                .file
                .as_ref()
                .is_some_and(|f| f.fingerprint == fingerprint)
        {
            session.file = None;
            // A replacement at the same path still owns any hooks already received.
            session.last_seen = crate::tail::observed_time().into();
            drop(inner);
            self.changed.notify_one();
        }
    }

    pub(crate) fn hook(&self, harness: &dyn Harness, payload: &[u8], hook_id: &HookId, at: Time) {
        let Some((native, hook)) = harness.hook_fact(payload, hook_id, at) else {
            return;
        };
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if self
            .deleted
            .listed()
            .get(id(&harness.def().kind, &native))
            .is_some()
        {
            return;
        }
        let session = inner.entry(&harness.def().kind, &native, at);
        if session.file.is_none() {
            self.relist.send_replace(());
        }
        session.last_seen = session.last_seen.max(at);
        session.hooks.join(hook);
        drop(inner);
        self.changed.notify_one();
    }

    fn readings(&self, harness: &HarnessKind, snapshot: Option<&[LiveReading]>, now: Time) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        for session in inner
            .sessions
            .values_mut()
            .filter(|s| s.harness == *harness)
        {
            if session.reading.take().is_some() {
                session.last_seen = now;
            }
            // Unavailable isn't a successful observation of an empty directory.
            if session.presence != Presence::Unseen {
                session.presence = if snapshot.is_some() {
                    Presence::Seen
                } else {
                    Presence::Unavailable
                };
            }
        }
        for reading in snapshot.unwrap_or_default() {
            if self
                .deleted
                .listed()
                .get(id(harness, &reading.session))
                .is_some()
            {
                continue;
            }
            let session = inner.entry(harness, &reading.session, now);
            if session.file.is_none() && session.presence == Presence::Unseen {
                self.relist.send_replace(());
            }
            session.presence = Presence::Seen;
            // The watch channel replaces the entire snapshot on the next change.
            session.reading = Some(reading.clone());
        }
        drop(inner);
        self.changed.notify_one();
    }

    async fn receive_readings(
        &self,
        kind: HarnessKind,
        mut readings: watch::Receiver<Option<Arc<[LiveReading]>>>,
    ) {
        while readings.changed().await.is_ok() {
            let snapshot = readings.borrow_and_update().clone();
            self.readings(
                &kind,
                snapshot.as_deref(),
                crate::tail::observed_time().into(),
            );
        }
        // A reader that exits or panics cannot vouch for its last observation.
        self.readings(&kind, None, crate::tail::observed_time().into());
    }

    pub(crate) fn start(
        self: &Arc<Self>,
        tasks: &mut JoinSet<Result<(), AgentError>>,
        harnesses: &[Arc<dyn Harness>],
        roots: &Roots,
        policy: Arc<Policy>,
        cancel: &CancellationToken,
    ) {
        let mut readers = JoinSet::new();
        for harness in harnesses {
            for reader in harness.live_readers(roots) {
                let (live, readings) = watch::channel(None);
                let states = Arc::clone(self);
                let kind = harness.def().kind.clone();
                let stop = cancel.clone();
                readers.spawn(async move { reader.run(live, stop).await });
                readers.spawn(async move { states.receive_readings(kind, readings).await });
            }
        }
        let states = Arc::clone(self);
        let stop = cancel.clone();
        let mut deletions = self.deleted.subscribe();
        tasks.spawn(async move {
            let mut timer = tokio::time::interval(Duration::from_millis(250));
            timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tokio::select! {
                    () = stop.cancelled() => return Ok(()),
                    result = readers.join_next(), if !readers.is_empty() => {
                        if let Some(Err(error)) = result {
                            tracing::warn!(%error, "live session reader stopped");
                        }
                        continue;
                    }
                    _ = timer.tick() => {},
                    _ = deletions.changed() => {},
                    // Coalesce the burst of file completions during restoration.
                    () = states.changed.notified() => tokio::time::sleep(Duration::from_millis(10)).await,
                }
                // Stat command output off the runtime, never under the receivers' lock.
                let next = Arc::clone(&states);
                let policy = Arc::clone(&policy);
                if let Err(error) = tokio::task::spawn_blocking(move || {
                    next.publish(&policy, crate::tail::observed_time().into());
                })
                .await
                {
                    tracing::warn!(%error,"could not publish live sessions");
                }
            }
        });
    }

    fn publish(&self, policy: &Policy, now: Time) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        // Forget the evidence before folding a child's state into its root.
        let listed = self.deleted.listed();
        if !listed.is_empty() {
            inner.sessions.retain(|id, _| listed.get(*id).is_none());
            inner.seeds.retain(|id, _| listed.get(*id).is_none());
            for session in inner.sessions.values_mut() {
                if let Some(file) = &mut session.file
                    && file
                        .parent
                        .is_some_and(|parent| listed.get(parent).is_some())
                {
                    file.parent = None;
                }
            }
        }
        drop(listed);
        if inner.awaiting_seed {
            return;
        }
        inner.expire(now);
        let outputs: Vec<_> = inner
            .sessions
            .iter()
            .filter_map(|(&key, session)| {
                let file = session.file.as_ref()?;
                file.fold
                    .work()
                    .any(|(_, work)| work.output.is_some())
                    .then(|| (key, Arc::clone(&file.fold)))
            })
            .collect();
        drop(inner);
        let mut updated = Vec::new();
        for (key, fold) in outputs {
            let writes: Vec<_> = fold
                .work()
                .filter_map(|(task, work)| {
                    let metadata = std::fs::symlink_metadata(work.output.as_ref()?).ok()?;
                    let at = Time::from(metadata.modified().ok()?);
                    (metadata.is_file() && at <= now && at > work.since).then(|| (task.clone(), at))
                })
                .collect();
            if !writes.is_empty() {
                updated.push((key, fold, writes));
            }
        }
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        for (key, fold, writes) in updated {
            if let Some(file) = inner.sessions.get_mut(&key).and_then(|s| s.file.as_mut())
                && Arc::ptr_eq(&file.fold, &fold)
            {
                drop(fold);
                for (task, at) in writes {
                    Arc::make_mut(&mut file.fold).output(&task, at);
                }
            }
        }
        let mut sessions = inner.table(now);
        drop(inner);
        for session in sessions.values_mut() {
            if let Some(detail) = &session.wait_detail
                && !policy.scan(detail.as_bytes()).is_empty()
            {
                session.wait_detail = Some("[redacted]".into());
            }
            if let SessionState::OwnWork { work, .. } = &mut session.state
                && let Some(name) = &work.name
                && !policy.scan(name.as_bytes()).is_empty()
            {
                work.name = Some("[redacted]".into());
            }
        }
        self.table.send_if_modified(|table| {
            // Until the first listings and reads finish, an empty table means starting.
            // Publish positive evidence immediately even when delivery has stalled.
            if table.number == 0 && sessions.is_empty() && !self.restoring.is_empty() {
                return false;
            }
            if table.number != 0 && table.sessions == sessions {
                return false;
            }
            *table = Arc::new(StateTable {
                number: table.number + 1,
                sessions,
            });
            true
        });
    }
}

impl Inner {
    fn entry(&mut self, harness: &HarnessKind, native: &NativeId, now: Time) -> &mut Evidence {
        let key = id(harness, native);
        self.sessions.entry(key).or_insert_with(|| Evidence {
            harness: harness.clone(),
            native_id: native.clone(),
            file: None,
            hooks: HookFold::default(),
            reading: None,
            presence: Presence::Unseen,
            last_seen: now,
            looked_at: self.looks.remove(&key),
        })
    }

    fn expire(&mut self, now: Time) {
        let recent = |at: Time| now - at < TimeDelta::hours(24) && at - now < TimeDelta::hours(24);
        self.looks.retain(|_, at| recent(*at));
        self.seeds.retain(|_, waits| {
            waits.retain(|_, at| recent(*at));
            !waits.is_empty()
        });
        let mut roots = BTreeMap::new();
        let expired: Vec<_> = self
            .sessions
            .iter()
            .filter_map(|(&key, session)| {
                if session.reading.is_some()
                    || recent(
                        session
                            .file
                            .as_ref()
                            .map_or(session.last_seen, |file| file.modified),
                    )
                {
                    return None;
                }
                let root = self.root(key, &mut roots);
                let inherited = session.presence != Presence::Seen
                    && self.sessions.get(&root).is_some_and(|s| {
                        s.reading.is_some()
                            || (s.presence != Presence::Seen
                                && s.file.as_ref().is_some_and(|f| {
                                    f.modified <= now && now - f.modified < TimeDelta::seconds(60)
                                }))
                    });
                (!inherited).then_some(key)
            })
            .collect();
        for key in expired {
            self.sessions.remove(&key);
        }
    }

    fn table(&self, now: Time) -> BTreeMap<SessionId, LiveSession> {
        let mut sessions = BTreeMap::new();
        let mut descendants = Vec::new();
        let mut roots = BTreeMap::new();
        for (&key, session) in &self.sessions {
            if session.file.is_none() && session.reading.is_none() {
                continue;
            }
            let root = self.root(key, &mut roots);
            let parent = self.sessions.get(&root).filter(|_| key != root);
            let state = session.state(parent, now);
            let (wait_id, wait_detail) = session.wait(&state, now);
            if root != key {
                descendants.push((root, key, state.clone()));
            }
            sessions.insert(
                key,
                LiveSession {
                    harness: session.harness.clone(),
                    native_id: session.native_id.clone(),
                    root,
                    wait_id,
                    wait_detail: wait_detail.map(Into::into),
                    state,
                },
            );
        }
        for (root, child, state) in descendants {
            if let Some(parent) = sessions.get_mut(&root) {
                parent.include(child, &state);
            }
        }
        sessions
    }

    // Cache whole paths, including malformed cycles, so a long chain is traversed once.
    fn root(&self, key: SessionId, roots: &mut BTreeMap<SessionId, SessionId>) -> SessionId {
        let mut path = Vec::new();
        let mut current = key;
        let root = loop {
            if let Some(root) = roots.get(&current) {
                break *root;
            }
            let Some(parent) = self
                .sessions
                .get(&current)
                .and_then(|s| s.file.as_ref()?.parent)
            else {
                break current;
            };
            roots.insert(current, current);
            path.push(current);
            current = parent;
        };
        for child in path {
            roots.insert(child, root);
        }
        root
    }
}

impl Evidence {
    fn wait(&self, state: &SessionState, now: Time) -> (Option<EventId>, Option<&str>) {
        let file = self.file.as_ref().map(|file| file.fold.as_ref());
        if matches!(state, SessionState::NeedsApproval { .. })
            && let Some((id, tool)) = self.hooks.approval(file, self.reading.as_ref(), now)
        {
            return (Some(id), tool);
        }
        let Some(file) = file else {
            return (None, None);
        };
        let call = match state {
            SessionState::AskedQuestion { .. } | SessionState::NeedsApproval { .. } => {
                file.waiting_call()
            }
            _ => None,
        };
        let id = call.map(|call| {
            EventId::derive_in(
                scry_schema::CoreTable::Wait,
                Owner::Harness(&self.harness),
                &[&self.native_id, call],
            )
        });
        (id, file.question(state))
    }

    fn state(&self, root: Option<&Self>, now: Time) -> SessionState {
        let mut modified = self.file.as_ref().map(|file| file.modified);
        let live = if let Some(reading) = &self.reading {
            Liveness::Seen(reading)
        } else if self.presence == Presence::Seen {
            Liveness::Gone
        } else if let Some(parent) = root {
            // Inherit life only. The root's prompt or idle status belongs to the root.
            if parent.reading.is_some() {
                modified = Some(now);
            } else if parent.presence == Presence::Seen {
                modified = None;
            } else {
                modified = parent.file.as_ref().map(|file| file.modified);
            }
            Liveness::Unseen
        } else {
            Liveness::Unseen
        };
        session_state(
            &StateFacts {
                file: self.file.as_ref().map(|file| file.fold.as_ref()),
                file_modified: modified,
                hooks: &self.hooks,
                live,
                looked_at: self.looked_at,
            },
            now,
        )
    }
}

impl LiveSession {
    fn include(&mut self, child: SessionId, state: &SessionState) {
        use SessionState::{AskedQuestion, NeedsApproval, OwnWork as Waiting, Working};
        if let NeedsApproval { since, .. } | AskedQuestion { since, .. } = state {
            if matches!(self.state, NeedsApproval { since: at, .. } | AskedQuestion { since: at, .. } if at <= *since)
            {
                return;
            }
            self.wait_id = None;
            self.wait_detail = None;
            self.state = if matches!(state, NeedsApproval { .. }) {
                NeedsApproval {
                    since: *since,
                    in_subagent: Some(child),
                }
            } else {
                AskedQuestion {
                    since: *since,
                    in_subagent: Some(child),
                }
            };
        } else if self.harness == HarnessKind::Codex
            && let Working { since, .. } = state
        {
            if let SessionState::Finished { since: end } = self.state {
                self.state = Waiting {
                    since: end,
                    work: OwnWork {
                        kind: OwnWorkKind::Subagent,
                        name: None,
                        since: *since,
                    },
                    more: 0,
                };
            } else if let Waiting { work, more, .. } = &mut self.state {
                *more = more.saturating_add(1);
                if *since < work.since {
                    *work = OwnWork {
                        kind: OwnWorkKind::Subagent,
                        name: None,
                        since: *since,
                    };
                }
            }
        }
    }
}
