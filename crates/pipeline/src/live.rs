//! Live session evidence. File lines are ordered, but hook delivery can repeat or reorder.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use scry_schema::{EventId, NativeId, OwnWork, OwnWorkKind, SessionState, Sha256Hash, TurnStarter};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

type Time = DateTime<Utc>;

/// A request recorded before its answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileAsk {
    /// The model needs input now.
    Question,
    /// The plan awaits approval.
    Plan,
    /// The tool returns immediately and the next user message answers it.
    Later,
}

/// How a question closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// The tool returned normally.
    Given,
    /// The harness proceeded without input.
    TimedOut,
}

/// The terminal record of one turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnEnding {
    /// The model finished its response.
    Finished,
    /// An error ended the turn.
    Failed,
    /// The user interrupted the turn.
    Cancelled,
    /// The harness exhausted its quota.
    Limited {
        /// The next reset, if reported.
        resets_at: Option<Time>,
    },
}

/// A background task confirmed by its tool result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartedWork {
    /// What started.
    pub kind: OwnWorkKind,
    /// Description for display, to be masked before publication.
    pub name: Option<Box<str>>,
    /// When the result arrived.
    pub since: Time,
    /// Output file whose modification time can keep a command active.
    pub output: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileRequest {
    at: Time,
    kind: FileAsk,
    question: Option<Box<str>>,
}

/// One session file folded in file order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnFold {
    /// The harness tracks copied history and turn ids here, as it does during capture.
    pub context: crate::FileContext,
    parent: Option<NativeId>,
    turn: Option<(Time, Option<TurnStarter>)>,
    last_line: Option<Time>,
    message: Option<NativeId>,
    progress: Option<Time>,
    asks: BTreeMap<NativeId, FileRequest>,
    done: BTreeSet<NativeId>,
    went_on: Option<(Time, Option<Box<str>>)>,
    pending: BTreeMap<NativeId, (OwnWorkKind, Option<Box<str>>)>,
    work: BTreeMap<NativeId, (StartedWork, Time)>,
    tasks: BTreeMap<NativeId, NativeId>,
    end: Option<(Time, TurnEnding)>,
}

impl TurnFold {
    /// Names the session this one runs inside.
    pub fn parent(&mut self, parent: NativeId) {
        self.parent = Some(parent);
    }
    /// The enclosing session, if the file names it.
    pub fn parent_id(&self) -> Option<&NativeId> {
        self.parent.as_ref()
    }
    /// The last turn's start time and initiator, when known.
    pub fn started(&self) -> Option<(Time, Option<TurnStarter>)> {
        self.turn
    }
    /// The last turn's terminal record, if one arrived.
    pub fn ending(&self) -> Option<(Time, TurnEnding)> {
        self.end
    }
    /// Records activity even on a line that changes no wait.
    pub fn line(&mut self, at: Time) {
        self.last_line = Some(at);
    }
    /// Opens a turn. Background work survives across turns.
    pub fn start(&mut self, at: Time, by: Option<TurnStarter>) {
        self.line(at);
        self.turn = Some((at, by));
        self.progress = Some(at);
        self.message = None;
        self.end = None;
        self.pending.clear();
        // The new prompt supersedes every permission request from the preceding turn.
        self.done.clear();
        self.asks.retain(|_, ask| ask.kind == FileAsk::Later);
        if by == Some(TurnStarter::Person) {
            self.went_on = None;
        }
    }
    /// Only a new message closes earlier hook waits. A reply may span many lines.
    pub fn reply(&mut self, at: Time, message: &NativeId) {
        self.line(at);
        if self.message.as_ref() != Some(message) {
            self.progress = Some(at);
            self.message = Some(message.clone());
        }
    }
    /// A complete reply with no message id cannot have further streaming fragments.
    pub fn complete_reply(&mut self, at: Time) {
        self.line(at);
        self.progress = Some(at);
        self.message = None;
    }
    /// Records a question or plan until its call returns.
    pub fn ask(&mut self, at: Time, call: NativeId, ask: FileAsk, question: Option<&str>) {
        self.line(at);
        self.asks.entry(call).or_insert_with(|| FileRequest {
            at,
            kind: ask,
            question: question.filter(|s| s.len() <= 4096).map(Into::into),
        });
    }
    // A process can report the same question a little later than its file.
    fn open_ask(&self) -> Option<(&NativeId, &FileRequest)> {
        self.asks
            .iter()
            .filter(|(_, ask)| (ask.kind == FileAsk::Later) == self.end.is_some())
            .min_by_key(|(_, ask)| ask.at)
    }
    /// The call behind the open question or plan. Parallel calls can share a timestamp.
    pub fn waiting_call(&self) -> Option<&NativeId> {
        self.open_ask().map(|(call, _)| call)
    }
    /// The question behind this state, before masking. A timeout keeps the original question.
    pub fn question(&self, state: &SessionState) -> Option<&str> {
        match state {
            SessionState::AskedQuestion { .. } => self.open_ask()?.1.question.as_deref(),
            SessionState::WentOn { .. } => self.went_on.as_ref()?.1.as_deref(),
            _ => None,
        }
    }
    /// Closes an asynchronous question on the next user message.
    pub fn user_message(&mut self, at: Time) {
        self.line(at);
        self.progress = Some(at);
        self.asks.retain(|_, ask| ask.kind != FileAsk::Later);
    }
    /// Matches a result to its own tool call, including a permission hook's call.
    pub fn answer(&mut self, at: Time, call: &NativeId, answer: Answer) {
        self.line(at);
        self.done.insert(call.clone());
        if self
            .asks
            .get(call)
            .is_some_and(|ask| ask.kind == FileAsk::Later)
        {
            return;
        }
        if let Some(ask) = self.asks.remove(call)
            && answer == Answer::TimedOut
        {
            self.went_on = Some((at, ask.question));
        }
    }
    /// Keeps a tool's description until its result says whether it ran in the background.
    pub fn tool(&mut self, call: NativeId, kind: OwnWorkKind, name: Option<Box<str>>) {
        self.pending.insert(call, (kind, name));
    }
    /// Takes the corresponding tool information when the result arrives.
    pub fn take_tool(&mut self, call: &NativeId) -> Option<(OwnWorkKind, Option<Box<str>>)> {
        self.pending.remove(call)
    }
    /// Starts work keyed by the task id reported in the result.
    pub fn begin_work(&mut self, id: NativeId, work: StartedWork) {
        let since = work.since;
        self.work.entry(id).or_insert((work, since));
    }
    /// Records the launching call because completion can name either the call or the task.
    pub fn task(&mut self, call: NativeId, id: NativeId) {
        self.tasks.insert(call, id);
    }
    /// Outstanding tasks and their ids, for checking output modification times.
    pub fn work(&self) -> impl Iterator<Item = (&NativeId, &StartedWork)> {
        self.work.iter().map(|(id, (work, _))| (id, work))
    }
    /// Updates the most recent output time observed for a task.
    pub fn output(&mut self, id: &NativeId, at: Time) {
        if let Some((_, last)) = self.work.get_mut(id) {
            *last = (*last).max(at);
        }
    }
    /// Removes a completed or stopped task.
    pub fn end_work(&mut self, id: &NativeId) {
        if let Some(task) = self.tasks.remove(id) {
            self.work.remove(&task);
        } else {
            self.work.remove(id);
            self.tasks.retain(|_, task| task != id);
        }
    }
    /// Ends the current turn. Asynchronous questions can outlast it.
    pub fn end(&mut self, at: Time, end: TurnEnding) {
        self.line(at);
        self.end = Some((at, end));
        self.asks.retain(|_, ask| ask.kind == FileAsk::Later);
    }
}

/// A hook's contribution to one session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HookFact {
    /// A wait keyed by its stored event id, time, optional call and tool-input digest.
    Ask(
        EventId,
        Time,
        Option<NativeId>,
        Option<Sha256Hash>,
        Option<Box<str>>,
    ),
    /// A tool invocation and the digest shared with its permission request.
    Opened(NativeId, Time, Sha256Hash),
    /// The call has returned.
    Done(NativeId, Time),
    /// A new prompt supersedes previous waits.
    Prompt(Time),
    /// A turn ended with this many scheduled wake-ups.
    Stop(Time, u32),
    /// A hook was observed, with no effect on outstanding waits.
    Observed,
}

impl HookFact {
    /// Interprets the lifecycle events shared by harnesses that use the same hook protocol.
    pub fn from_event(
        event: &str,
        at: Time,
        wait: EventId,
        call: Option<NativeId>,
        digest: Option<Sha256Hash>,
        wakes: u32,
        tool: Option<&str>,
    ) -> Self {
        match event {
            "PermissionRequest" => Self::Ask(
                wait,
                at,
                call,
                digest,
                tool.filter(|name| name.len() <= 256).map(Into::into),
            ),
            "PreToolUse" => call
                .zip(digest)
                .map_or(Self::Observed, |(id, digest)| Self::Opened(id, at, digest)),
            "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
                call.map_or(Self::Observed, |call| Self::Done(call, at))
            }
            "UserPromptSubmit" => Self::Prompt(at),
            "Stop" | "StopFailure" | "SubagentStop" | "SessionEnd" | "Interrupt" => {
                Self::Stop(at, wakes)
            }
            _ => Self::Observed,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Permission {
    at: Time,
    call: Option<NativeId>,
    digest: Option<Sha256Hash>,
    tool: Option<Box<str>>,
}

/// Hook evidence joined by maximum and union, independent of delivery order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HookFold {
    seen: bool,
    asks: BTreeMap<EventId, Permission>,
    opened: BTreeMap<Sha256Hash, BTreeSet<(Time, NativeId)>>,
    done: BTreeMap<NativeId, Time>,
    prompt: Option<Time>,
    stop: Option<(Time, u32)>,
}

impl HookFold {
    /// Merges a hook or a wait restored from storage. Repeated facts have no effect.
    pub fn join(&mut self, hook: HookFact) {
        self.seen = true;
        let progress = self.prompt.max(self.stop.map(|s| s.0));
        match hook {
            HookFact::Ask(_, at, ..) | HookFact::Opened(_, at, _) | HookFact::Done(_, at)
                if Some(at) < progress => {}
            HookFact::Ask(id, at, call, digest, tool) => {
                let ask = self.asks.entry(id).or_insert(Permission {
                    at,
                    call: None,
                    digest: None,
                    tool: None,
                });
                ask.at = ask.at.min(at);
                ask.call = ask.call.take().max(call);
                ask.digest = ask.digest.max(digest);
                ask.tool = ask.tool.take().max(tool);
            }
            HookFact::Opened(call, at, digest) => {
                self.opened.entry(digest).or_default().insert((at, call));
            }
            HookFact::Done(call, at) => {
                let last = self.done.entry(call).or_insert(at);
                *last = (*last).max(at);
            }
            HookFact::Prompt(at) => {
                self.prompt = self.prompt.max(Some(at));
                self.discard_before(at);
            }
            HookFact::Stop(at, wakes) => {
                self.stop = self.stop.max(Some((at, wakes)));
                self.discard_before(at);
            }
            HookFact::Observed => {}
        }
    }

    // Discard by event time, even for results whose opening hook never arrived.
    fn discard_before(&mut self, at: Time) {
        self.asks.retain(|_, ask| ask.at >= at);
        self.done.retain(|_, ended| *ended >= at);
        self.opened.retain(|_, calls| {
            calls.retain(|(opened, _)| *opened >= at);
            !calls.is_empty()
        });
    }

    /// The open permission request and its tool, before masking.
    pub fn approval(
        &self,
        file: Option<&TurnFold>,
        live: Option<&LiveReading>,
        now: Time,
    ) -> Option<(EventId, Option<&str>)> {
        let (id, ask) = self.open_permission(file.unwrap_or(&TurnFold::default()), live, now)?;
        Some((id, ask.tool.as_deref()))
    }

    fn wait(&self, file: &TurnFold, live: Option<&LiveReading>, now: Time) -> Option<Time> {
        self.open_permission(file, live, now).map(|(_, ask)| ask.at)
    }

    fn open_permission(
        &self,
        file: &TurnFold,
        live: Option<&LiveReading>,
        now: Time,
    ) -> Option<(EventId, &Permission)> {
        // A delayed hook can be stamped after the terminal line. Only a new
        // prompt or a process actually waiting can reopen a finished turn.
        if let Some((end, _)) = file.end
            && self.prompt.is_none_or(|prompt| prompt <= end)
            && !live.is_some_and(|reading| reading.status.is_wait())
        {
            return None;
        }
        let progress = self
            .prompt
            .max(self.stop.map(|s| s.0))
            .max(file.progress)
            .max(file.end.map(|e| e.0));
        let grace = TimeDelta::milliseconds(500);
        self.asks
            .iter()
            .filter_map(
                |(
                    &id,
                    ask @ Permission {
                        at, call, digest, ..
                    },
                )| {
                    if Some(*at) < progress
                        || (now - *at <= grace && !live.is_some_and(|r| r.status.is_wait()))
                        || live.is_some_and(|r| {
                            r.can_see_waits && r.at - *at > grace && !r.status.is_wait()
                        })
                    {
                        return None;
                    }
                    let call = call.as_ref().or_else(|| {
                        self.opened
                            .get(&(*digest)?)?
                            .iter()
                            .rev()
                            .find(|(opened, _)| opened <= at)
                            .map(|(_, call)| call)
                    });
                    (!call.is_some_and(|id| self.done.contains_key(id) || file.done.contains(id)))
                        .then_some((id, ask))
                },
            )
            .min_by_key(|(_, ask)| ask.at)
    }
}

/// What a running process reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveStatus {
    /// Only liveness is known.
    Alive,
    /// Processing a turn.
    Working,
    /// Between turns.
    Idle,
    /// Waiting for permission.
    NeedsApproval,
    /// Waiting for input.
    AskedQuestion,
}
impl LiveStatus {
    fn is_wait(self) -> bool {
        matches!(self, Self::NeedsApproval | Self::AskedQuestion)
    }
}

/// One session observed by a live reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveReading {
    /// The harness's own session id.
    pub session: NativeId,
    /// Current process state.
    pub status: LiveStatus,
    /// When the process entered this state.
    pub at: Time,
    /// Whether the source reliably reports waits.
    pub can_see_waits: bool,
    /// Whether the harness can resume at the next quota reset.
    pub continues_at_limit: bool,
}

/// A read-only source of complete snapshots.
#[async_trait::async_trait]
pub trait LiveReader: Send + Sync {
    /// Replaces the previous snapshot on change. Sends None when unavailable.
    async fn run(&self, live: watch::Sender<Option<Arc<[LiveReading]>>>, cancel: CancellationToken);
}

/// Whether a reader has ever shown this session.
#[derive(Clone, Copy, Debug)]
pub enum Liveness<'a> {
    /// No reading yet. Recent file writes can establish liveness.
    Unseen,
    /// Previously visible, now absent.
    Gone,
    /// Present in the current snapshot.
    Seen(&'a LiveReading),
}

/// Independent inputs to the state of one session.
#[derive(Debug)]
pub struct StateFacts<'a> {
    /// The file as far as it has been read.
    pub file: Option<&'a TurnFold>,
    /// The last write observed on disk.
    pub file_modified: Option<Time>,
    /// Hook evidence for this session only.
    pub hooks: &'a HookFold,
    /// The process reader's evidence.
    pub live: Liveness<'a>,
    /// Last acknowledgement by a person.
    pub looked_at: Option<Time>,
}

/// Resolves one session without consulting a clock, process or store.
pub fn session_state(facts: &StateFacts<'_>, now: Time) -> SessionState {
    let empty = TurnFold::default();
    let file = facts.file.unwrap_or(&empty);
    let (alive, live) = match facts.live {
        Liveness::Seen(r) => (true, Some(r)),
        Liveness::Gone => (false, None),
        Liveness::Unseen => (
            facts
                .file_modified
                .is_some_and(|t| t <= now && now - t < TimeDelta::seconds(60)),
            None,
        ),
    };
    if alive {
        let hook = facts.hooks.wait(file, live, now);
        if let Some(r) = live.filter(|r| r.status.is_wait()) {
            let since = hook.map_or(r.at, |at| at.min(r.at));
            return if r.status == LiveStatus::NeedsApproval {
                approval(since)
            } else {
                question(since)
            };
        }
        if let Some(since) = hook {
            return approval(since);
        }
        if let Some((_, ask)) = file.open_ask()
            && ask.kind != FileAsk::Later
        {
            return if ask.kind == FileAsk::Plan {
                approval(ask.at)
            } else {
                question(ask.at)
            };
        }
    }
    if let Some((since, _)) = file.went_on
        && facts.looked_at.is_none_or(|at| at < since)
    {
        return SessionState::WentOn { since };
    }
    let Some((since, end)) = file.end else {
        let Some((since, _)) = file.turn else {
            return SessionState::Unknown;
        };
        let last = file.last_line.unwrap_or(since);
        if !alive
            || live.is_some_and(|r| {
                r.status == LiveStatus::Idle && r.at - last >= TimeDelta::seconds(2)
            })
        {
            return SessionState::Stopped { since: last };
        }
        return SessionState::Working {
            since,
            can_see_approvals: facts.hooks.seen || live.is_some_and(|r| r.can_see_waits),
        };
    };
    match end {
        TurnEnding::Failed => SessionState::Failed { since },
        TurnEnding::Cancelled => SessionState::Cancelled { since },
        TurnEnding::Limited { resets_at } => SessionState::HitLimit {
            since,
            resets_at,
            continues_at: resets_at.filter(|reset| {
                live.is_some_and(|r| r.continues_at_limit)
                    && *reset - now < TimeDelta::hours(24)
                    && now - *reset <= TimeDelta::minutes(2)
            }),
        },
        TurnEnding::Finished => {
            if alive && let Some(state) = own_work(file, facts.hooks, since, now) {
                return state;
            }
            if let Some((_, ask)) = file.open_ask() {
                return question(ask.at);
            }
            SessionState::Finished { since }
        }
    }
}

fn approval(since: Time) -> SessionState {
    SessionState::NeedsApproval {
        since,
        in_subagent: None,
    }
}

fn question(since: Time) -> SessionState {
    SessionState::AskedQuestion {
        since,
        in_subagent: None,
    }
}

fn own_work(file: &TurnFold, hooks: &HookFold, since: Time, now: Time) -> Option<SessionState> {
    let tasks = file.work.values().filter(|(work, out)| {
        work.kind != OwnWorkKind::Command || now - *out < TimeDelta::seconds(600)
    });
    let (at, wakes) = hooks
        .stop
        .filter(|(at, _)| file.turn.is_none_or(|(start, _)| *at >= start))
        .unwrap_or((since, 0));
    let mut count = wakes;
    let mut oldest = None;
    for (task, _) in tasks {
        count = count.saturating_add(1);
        if oldest.is_none_or(|prior: &StartedWork| task.since < prior.since) {
            oldest = Some(task);
        }
    }
    let work = match oldest {
        Some(task) if wakes == 0 || task.since <= at => OwnWork {
            kind: task.kind,
            name: task.name.clone(),
            since: task.since,
        },
        _ if wakes > 0 => OwnWork {
            kind: OwnWorkKind::WakeUp,
            name: None,
            since: at,
        },
        _ => return None,
    };
    Some(SessionState::OwnWork {
        since,
        work,
        more: count - 1,
    })
}

#[cfg(test)]
mod tests;
