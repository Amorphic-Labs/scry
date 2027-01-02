//! `scry wait`: returns when an agent needs a person or ends its turn, with an exit code for
//! each case. It reads states and answers no agent.

use std::collections::BTreeMap;
use std::pin::pin;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::Context as _;
use chrono::{DateTime, Utc};
use scry_schema::{SessionId, SessionState};
use scry_server::SignInKey;
use serde::Deserialize;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::TcpStream;

use crate::harnesses::Format;
use crate::loopback;
use crate::states::{Session, Table, agent_name};
use crate::terminal::{Failure, Next, Printable, PrintableJson, report};
use crate::{eprint, print};

/// The exit codes, as `scry wait --help` documents them.
pub(crate) const EXIT_CODES: &str = "\
Exit codes:
    0  it finished
    1  scry failed
    2  an argument is wrong, or scry doesn't know the session
    3  it needs your approval
    4  it asked a question, or went on without your answer
    5  it hit a limit and won't go on by itself
    6  it failed, was cancelled, stopped without finishing, or the session you named has no end
       recorded
  124  the time ran out";

/// `timeout`'s own code for a time that ran out.
const TIMED_OUT: u8 = 124;

/// clap's own code for a wrong argument.
const WRONG_ARGUMENT: u8 = 2;

/// How long after a lost connection the next one starts.
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// How long a server that restarted can take to list a session.
const LATE_MAX: Duration = Duration::from_secs(30);

/// The feed ticks every 2 s, so one this quiet is lost.
const QUIET_MAX: Duration = Duration::from_secs(10);

/// `scry wait`'s arguments.
#[derive(Debug, clap::Args)]
pub(crate) struct WaitArgs {
    /// The session's id as its agent or the web app shows it, or a unique start of either
    /// among sessions of the last day. Any session when left out.
    session: Option<String>,
    /// Give up after this many seconds.
    #[arg(long, value_name = "SECONDS")]
    timeout: Option<u64>,
    /// Print the session as JSON.
    #[arg(long)]
    json: bool,
}

/// Waits as `args` ask for a session of the server on `port`, prints it and returns its exit code.
/// A server that is down or restarts is waited for too.
pub(crate) async fn wait(args: WaitArgs, port: u16, key: &SignInKey) -> anyhow::Result<ExitCode> {
    #[expect(
        clippy::disallowed_methods,
        reason = "a session that ends counts from when the command started"
    )]
    let mut watch = Watch::new(args.session, Utc::now());
    let found = async { watch.follow(port, key).await };
    let found = match args.timeout {
        Some(seconds) => tokio::time::timeout(Duration::from_secs(seconds), found).await,
        None => Ok(found.await),
    };
    let Ok(found) = found else {
        return Ok(TIMED_OUT.into());
    };
    let Found { id, session, code } = match found {
        Ok(found) => found,
        Err(unknown) => {
            let next = Next::run(
                "check the id, then run ",
                "scry wait <SESSION>",
                " with the whole id",
            );
            eprint(report(&Failure::of(unknown, next).into()));
            return Ok(WRONG_ARGUMENT.into());
        }
    };
    match Format::of(args.json) {
        Format::Json => {
            let json = serde_json::to_string(&session.printed(id)).context("cannot print it")?;
            print(format_args!("{}\n", PrintableJson(&json)))?;
        }
        Format::Text => print(format_args!(
            "{}: {} session {}\n",
            session.state.words().label,
            agent_name(&session.harness),
            Printable(session.native_id.as_str()),
        ))?,
    }
    Ok(code.into())
}

/// The name does not identify one session of the last day.
#[derive(Debug, Error)]
enum NameError {
    #[error("scry sees no session {} in the last day", Printable(.0))]
    Missing(String),
    #[error("more than one session's id starts with {}", Printable(.0))]
    Ambiguous(String),
}

/// As for a session page, a whole id wins over a prefix.
fn named(table: &Table, name: &str) -> Result<Option<SessionId>, NameError> {
    if let Ok(id) = name.parse::<SessionId>() {
        return Ok(table.sessions.contains_key(&id).then_some(id));
    }
    if name.is_empty() {
        return Err(NameError::Missing(String::new()));
    }
    let mut exact = table
        .sessions
        .iter()
        .filter(|(_, s)| s.native_id.as_str() == name);
    let mut prefix = table.sessions.iter().filter(|(id, s)| {
        s.native_id.as_str().starts_with(name) || id.to_string().starts_with(name)
    });
    let pair = match exact.next() {
        Some(first) => (Some(first), exact.next()),
        None => (prefix.next(), prefix.next()),
    };
    match pair {
        (Some((id, _)), None) => Ok(Some(*id)),
        (None, _) => Ok(None),
        _ => Err(NameError::Ambiguous(name.to_owned())),
    }
}

/// The session that ended the wait.
#[derive(Debug)]
struct Found {
    id: SessionId,
    session: Session,
    code: u8,
}

/// Which sessions are waited for, and what was seen of them.
struct Watch {
    /// The one session asked for, by either id.
    name: Option<String>,
    started_at: DateTime<Utc>,
    /// Each session's exit code when last seen; `None` before the first table.
    seen: Option<BTreeMap<SessionId, Option<u8>>>,
    /// Whether the one asked for can be missing for now: a server that just restarted can list a
    /// session late.
    can_be_late: bool,
    /// For how long after a connection, [`LATE_MAX`].
    late_max: Duration,
}

impl Watch {
    const fn new(name: Option<String>, started_at: DateTime<Utc>) -> Self {
        Self {
            name,
            started_at,
            seen: None,
            can_be_late: false,
            late_max: LATE_MAX,
        }
    }

    /// Reads the states each time the live feed says one changed, until one ends the wait.
    async fn follow(&mut self, port: u16, key: &SignInKey) -> Result<Found, NameError> {
        let mut has_told = false;
        loop {
            // Open before the read, so no change falls between the two.
            if let Some(mut feed) = Feed::open(port, key).await {
                let mut is_listed_by = pin!(tokio::time::sleep(self.late_max));
                while let Ok(table) = Table::read(port, key).await {
                    if let Some(found) = self.find(&table)? {
                        return Ok(found);
                    }
                    tokio::select! {
                        () = &mut is_listed_by, if self.can_be_late => self.can_be_late = false,
                        is_open = feed.wait_for_change() => if !is_open {
                            break;
                        },
                    }
                }
            }
            self.can_be_late = self.seen.is_some();
            if self.seen.is_none() && !has_told {
                eprint("scry isn't ready; waiting for it");
                has_told = true;
            }
            tokio::time::sleep(RETRY_AFTER).await;
        }
    }

    /// The session of `table` that ends the wait. Any session ends it by needing a person, and by
    /// ending its turn after the command started; the one asked for ends it by how it is now.
    fn find(&mut self, table: &Table) -> Result<Option<Found>, NameError> {
        let found = |id, session: &Session, code| Found {
            id,
            session: session.clone(),
            code,
        };
        if let Some(name) = &self.name {
            let named = named(table, name)?.and_then(|id| table.sessions.get_key_value(&id));
            if named.is_none() && !self.can_be_late {
                return Err(NameError::Missing(name.clone()));
            }
            // Once matched, a prefix must never switch to another session after a deletion.
            if let Some((id, _)) = named {
                self.name = Some(id.to_string());
            }
            // From here on a missing one was deleted or has expired.
            self.can_be_late &= named.is_none();
            self.seen.get_or_insert_default();
            return Ok(named.and_then(|(id, session)| {
                let code = match session.state {
                    // Nothing more comes of it. One of many is no reason to stop.
                    SessionState::Unknown => Some(6),
                    _ => exit_code(&session.state),
                };
                code.map(|code| found(*id, session, code))
            }));
        }
        let seen = self.seen.get_or_insert_default();
        let mut first = None;
        for (id, session) in table.roots() {
            let code = exit_code(&session.state);
            // The time tells an end that no table between two showed the start of.
            let has_ended_anew = || {
                seen.get(&id).is_some_and(|previous| *previous != code)
                    || session.state.since() >= Some(self.started_at)
            };
            if let Some(code) = code
                && first.is_none()
                && (session.state.needs_person() || has_ended_anew())
            {
                first = Some(found(id, session, code));
            }
            seen.insert(id, code);
        }
        Ok(first)
    }
}

/// The exit code of a session in `state`; `None` while it works or goes on by itself.
const fn exit_code(state: &SessionState) -> Option<u8> {
    match state {
        SessionState::Finished { .. } => Some(0),
        SessionState::NeedsApproval { .. } => Some(3),
        SessionState::AskedQuestion { .. } | SessionState::WentOn { .. } => Some(4),
        SessionState::HitLimit {
            continues_at: None, ..
        } => Some(5),
        SessionState::Failed { .. }
        | SessionState::Cancelled { .. }
        | SessionState::Stopped { .. } => Some(6),
        SessionState::HitLimit {
            continues_at: Some(_),
            ..
        }
        | SessionState::Working { .. }
        | SessionState::OwnWork { .. }
        | SessionState::Unknown => None,
    }
}

/// An open `GET /live`, which says that a state changed.
struct Feed(tokio::io::Lines<BufReader<TcpStream>>);

impl Feed {
    async fn open(port: u16, key: &SignInKey) -> Option<Self> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        let request = loopback::get("/api/v0/live", Some(key));
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut feed = Self(BufReader::new(stream).lines());
        let status = feed.line().await?;
        status.split(' ').nth(1).filter(|code| *code == "200")?;
        Some(feed)
    }

    /// The next line; `None` once the feed ends or is lost.
    async fn line(&mut self) -> Option<String> {
        let line = tokio::time::timeout(QUIET_MAX, self.0.next_line()).await;
        line.ok()?.ok()?
    }

    /// Waits until a state changed, or the feed lost count of changes; false once it ends.
    async fn wait_for_change(&mut self) -> bool {
        #[derive(Deserialize)]
        struct Event {
            kind: String,
        }
        while let Some(line) = self.line().await {
            let event = line
                .strip_prefix("data:")
                .and_then(|data| serde_json::from_str::<Event>(data).ok());
            if event.is_some_and(|event| matches!(&*event.kind, "state_changed" | "resync")) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;
    use crate::states::fake::{STATES, Server, id, state, table};

    const BEFORE: &str = "2026-01-02T03:00:00Z";
    const STARTED: &str = "2026-01-02T03:04:05Z";
    const AFTER: &str = "2026-01-02T03:05:00Z";

    fn watch(name: Option<&str>) -> Watch {
        Watch::new(name.map(str::to_owned), STARTED.parse().expect("a time"))
    }

    /// The table before the server has looked at every session.
    fn loading() -> Value {
        json!({ "number": 0, "sessions": {} })
    }

    async fn serving(states: Value) -> Server {
        Server::start([(STATES, states)].into()).await
    }

    /// The agent's own id of the session that ends `watch`, and its exit code.
    async fn ends(mut watch: Watch, port: u16) -> (String, u8) {
        let key = SignInKey::new("synthetic-key");
        let found = tokio::time::timeout(Duration::from_secs(20), watch.follow(port, &key)).await;
        let Found { session, code, .. } = found.expect("in time").expect("a session");
        (session.native_id.to_string(), code)
    }

    #[tokio::test]
    async fn each_state_a_session_rests_in_has_its_exit_code() {
        for (kind, code) in [
            ("finished", 0),
            ("needs_approval", 3),
            ("asked_question", 4),
            ("went_on", 4),
            ("hit_limit", 5),
            ("failed", 6),
            ("cancelled", 6),
            ("stopped", 6),
            ("unknown", 6),
        ] {
            let server = serving(table([state("working", BEFORE), state(kind, BEFORE)])).await;
            for name in ["s-2", &id(2)] {
                let ended = ends(watch(Some(name)), server.port).await;
                assert_eq!(ended, ("s-2".to_owned(), code), "{kind}");
            }
        }
    }

    #[tokio::test]
    async fn a_session_that_goes_on_by_itself_is_waited_for() {
        let mut resumes = state("hit_limit", BEFORE);
        resumes["continues_at"] = json!(AFTER);
        for going in [state("working", BEFORE), state("own_work", BEFORE), resumes] {
            let server = serving(table([going.clone()])).await;
            let waiting = tokio::spawn(ends(watch(Some("s-1")), server.port));
            // test-wait: observe that nothing is read and nothing returns without an event.
            tokio::time::sleep(Duration::from_millis(300)).await;
            assert!(!waiting.is_finished(), "{going}");
            assert_eq!(
                server.states_read(),
                1,
                "the live feed wakes it, nothing else"
            );
            server.change(table([state("finished", AFTER)]));
            assert_eq!(waiting.await.expect("ends"), ("s-1".to_owned(), 0));
        }
    }

    // Without a name, one that waits already ends it at once; ends from before the command and
    // sessions someone left unfinished don't.
    #[tokio::test]
    async fn any_session_ends_the_wait_by_needing_a_person_or_by_ending_anew() {
        let old = || state("finished", BEFORE);
        let waits = state("needs_approval", BEFORE);
        let server = serving(table([state("unknown", BEFORE), waits])).await;
        assert_eq!(ends(watch(None), server.port).await, ("s-2".to_owned(), 3));

        for (kind, code) in [("finished", 0), ("failed", 6)] {
            let server = serving(table([old(), state("working", BEFORE)])).await;
            let waiting = tokio::spawn(ends(watch(None), server.port));
            server.read_states(1).await;
            // A session that ended before is listed late, and ends nothing.
            server.change(table([old(), state("working", BEFORE), old()]));
            server.read_states(2).await;
            assert!(!waiting.is_finished());
            server.change(table([old(), state(kind, AFTER), old()]));
            assert_eq!(waiting.await.expect("ends"), ("s-2".to_owned(), code));
        }
    }

    #[test]
    fn a_turn_ending_during_the_first_read_counts() {
        let states = table([state("finished", AFTER)]);
        let states = serde_json::from_value(states).expect("table");
        let found = watch(None).find(&states).expect("reads");
        assert_eq!(found.expect("new end").code, 0);
    }

    #[test]
    fn a_second_end_counts_when_no_table_showed_the_turn() {
        let states = |at| serde_json::from_value(table([state("finished", at)])).expect("table");
        let mut watch = watch(None);
        assert!(watch.find(&states(BEFORE)).expect("reads").is_none());
        let found = watch.find(&states(AFTER)).expect("reads");
        assert_eq!(found.expect("a new end").code, 0);
    }

    #[test]
    fn a_prefix_names_one_session_and_cannot_switch_to_another() {
        let one = table([state("working", BEFORE)]);
        let mut two = table([state("working", BEFORE), state("finished", AFTER)]);
        two["sessions"][id(2)]["native_id"] = json!("s-10");
        let both = serde_json::from_value(two.clone()).unwrap();
        assert!(matches!(
            watch(Some("s-")).find(&both),
            Err(NameError::Ambiguous(_))
        ));
        assert!(watch(Some("s-1")).find(&both).unwrap().is_none());
        let mut waiting = watch(Some("s-"));
        let first = serde_json::from_value(one).unwrap();
        assert!(waiting.find(&first).unwrap().is_none());
        assert!(watch(Some("000")).find(&first).unwrap().is_none());
        two["sessions"].as_object_mut().unwrap().remove(&id(1));
        let other = serde_json::from_value(two).unwrap();
        assert!(matches!(waiting.find(&other), Err(NameError::Missing(_))));
    }

    #[test]
    fn a_named_session_that_is_deleted_is_unknown_but_one_a_restart_lists_late_is_not() {
        let states = |states: Vec<Value>| serde_json::from_value(table(states)).expect("table");
        let (none, working) = (states(vec![]), states(vec![state("working", BEFORE)]));
        let mut watch = watch(Some("s-1"));
        assert!(watch.find(&working).expect("listed").is_none());
        watch.can_be_late = true;
        assert!(watch.find(&none).expect("late").is_none());
        assert!(watch.find(&working).expect("listed").is_none());
        watch.find(&none).expect_err("deleted");
    }

    #[tokio::test]
    async fn a_subagent_that_waits_ends_it_once_as_its_session() {
        let mut waits = state("needs_approval", BEFORE);
        waits["in_subagent"] = json!(id(1));
        let mut states = table([state("needs_approval", BEFORE), waits]);
        states["sessions"][id(1)]["root"] = json!(id(2));
        let server = serving(states).await;
        assert_eq!(ends(watch(None), server.port).await, ("s-2".to_owned(), 3));
    }

    #[tokio::test]
    async fn a_restart_of_the_server_is_waited_through() {
        let server = serving(table([state("working", BEFORE)])).await;
        let waiting = tokio::spawn(ends(watch(Some("s-1")), server.port));
        server.read_states(1).await;
        let server = server.restart(loading()).await;
        server.read_states(1).await;
        // It lists the session late.
        server.change(table([]));
        server.read_states(2).await;
        server.change(table([state("asked_question", AFTER)]));
        assert_eq!(waiting.await.expect("ends"), ("s-1".to_owned(), 4));
    }

    #[tokio::test]
    async fn a_session_deleted_while_the_server_restarts_isnt_waited_for_for_ever() {
        let server = serving(table([state("working", BEFORE)])).await;
        let mut watch = watch(Some("s-1"));
        watch.late_max = Duration::from_millis(50);
        let port = server.port;
        let waiting = tokio::spawn(async move {
            let key = SignInKey::new("synthetic-key");
            tokio::time::timeout(Duration::from_secs(20), watch.follow(port, &key)).await
        });
        server.read_states(1).await;
        let _server = server.restart(table([])).await;
        let ended = waiting.await.expect("runs").expect("in time");
        ended.expect_err("it is gone");
    }

    #[tokio::test]
    async fn a_session_of_a_server_that_still_loads_is_waited_for() {
        let server = serving(loading()).await;
        let waiting = tokio::spawn(ends(watch(Some("s-1")), server.port));
        server.read_states(1).await;
        server.change(table([state("finished", BEFORE)]));
        assert_eq!(waiting.await.expect("ends"), ("s-1".to_owned(), 0));
    }

    #[tokio::test]
    async fn a_session_scry_doesnt_know_is_a_wrong_argument() {
        let server = serving(table([state("working", BEFORE)])).await;
        let key = SignInKey::new("synthetic-key");
        let args = WaitArgs {
            session: Some("s-9".into()),
            timeout: None,
            json: false,
        };
        let code = wait(args, server.port, &key).await.expect("waits");
        assert_eq!(format!("{code:?}"), format!("{:?}", ExitCode::from(2)));
        let error = watch(Some("s-9\u{1b}[2J")).follow(server.port, &key).await;
        assert_eq!(
            error.expect_err("unknown").to_string(),
            "scry sees no session s-9\\u{1b}[2J in the last day"
        );
    }

    #[tokio::test]
    async fn the_time_runs_out_with_124() {
        let server = serving(table([state("working", BEFORE)])).await;
        let args = WaitArgs {
            session: None,
            timeout: Some(0),
            json: false,
        };
        let key = SignInKey::new("synthetic-key");
        let code = wait(args, server.port, &key).await.expect("waits");
        assert_eq!(format!("{code:?}"), format!("{:?}", ExitCode::from(124)));
    }
}
