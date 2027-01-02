//! The running server's session states, as `scry wait` reads them and `scry statusline` prints them.

use std::collections::BTreeMap;

use scry_schema::{HarnessKind, NativeId, SessionId, SessionState};
use scry_server::SignInKey;
use serde::{Deserialize, Serialize};

use crate::loopback::{self, Unread};

/// The table `GET /sessions/states` answers with: each session of the last day.
#[derive(Debug, Deserialize)]
pub(crate) struct Table {
    /// Zero until the server has looked at every session.
    number: u64,
    pub(crate) sessions: BTreeMap<SessionId, Session>,
}

/// One session and its state.
#[derive(Clone, Debug, Deserialize)]
pub(crate) struct Session {
    pub(crate) harness: HarnessKind,
    pub(crate) native_id: NativeId,
    root: SessionId,
    pub(crate) state: SessionState,
}

/// A session as a command's `--json` prints it.
#[derive(Debug, Serialize)]
pub(crate) struct Printed<'a> {
    session_id: SessionId,
    harness: &'a HarnessKind,
    native_id: &'a NativeId,
    label: &'static str,
    #[serde(flatten)]
    state: &'a SessionState,
}

impl Session {
    pub(crate) fn printed(&self, session_id: SessionId) -> Printed<'_> {
        Printed {
            session_id,
            harness: &self.harness,
            native_id: &self.native_id,
            label: self.state.words().label,
            state: &self.state,
        }
    }
}

impl Table {
    pub(crate) async fn read(port: u16, key: &SignInKey) -> Result<Self, Unread> {
        let table: Self = loopback::read(port, "/api/v0/sessions/states", key).await?;
        if table.number == 0 {
            return Err(Unread::NotReady);
        }
        Ok(table)
    }

    /// Each session a person started. A subagent isn't another: its approval or question is its
    /// session's state too.
    pub(crate) fn roots(&self) -> impl Iterator<Item = (SessionId, &Session)> {
        self.sessions
            .iter()
            .filter(|(id, session)| {
                session.root == **id || !self.sessions.contains_key(&session.root)
            })
            .map(|(id, session)| (*id, session))
    }
}

/// `harness`'s name, as the web app shows it.
pub(crate) fn agent_name(harness: &HarnessKind) -> &str {
    match harness.as_str() {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "grok-build" => "Grok Build",
        other => other,
    }
}

/// A server that answers as a test tells it to.
#[cfg(test)]
pub(crate) mod fake {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::watch;
    use tokio::task::{JoinHandle, JoinSet};

    /// Each path's answer, without the path's query; a path that isn't here gets a 503.
    pub(crate) type Answers = BTreeMap<&'static str, Value>;

    pub(crate) const STATES: &str = "/api/v0/sessions/states";

    pub(crate) struct Server {
        pub(crate) port: u16,
        answers: watch::Sender<Answers>,
        asked: Arc<Mutex<Vec<String>>>,
        serving: JoinHandle<()>,
    }

    impl Server {
        pub(crate) async fn start(answers: Answers) -> Self {
            Self::start_on(0, answers).await
        }

        async fn start_on(port: u16, answers: Answers) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", port)).await.expect("binds");
            let port = listener.local_addr().expect("a bound address").port();
            let (answers, told) = watch::channel(answers);
            let asked = Arc::default();
            let heard = Arc::clone(&asked);
            let serving = tokio::spawn(async move {
                let mut connections = JoinSet::new();
                while let Ok((stream, _)) = listener.accept().await {
                    connections.spawn(answer(stream, told.clone(), Arc::clone(&heard)));
                }
            });
            Self {
                port,
                answers,
                asked,
                serving,
            }
        }

        /// Changes the sessions, and says so on the live feed.
        pub(crate) fn change(&self, states: Value) {
            self.answers.send_modify(|answers| {
                answers.insert(STATES, states);
            });
        }

        /// Each path and query asked for so far.
        pub(crate) fn asked(&self) -> Vec<String> {
            self.asked.lock().expect("no panic").clone()
        }

        /// How often the states were read.
        pub(crate) fn states_read(&self) -> usize {
            self.asked().iter().filter(|path| *path == STATES).count()
        }

        /// Waits until the states were read `count` times.
        pub(crate) async fn read_states(&self, count: usize) {
            let read = async {
                while self.states_read() < count {
                    tokio::task::yield_now().await;
                }
            };
            let read = tokio::time::timeout(std::time::Duration::from_secs(10), read);
            read.await.expect("the states are read");
        }

        /// Ends the server and its connections, then starts one with `states` on the same port.
        pub(crate) async fn restart(self, states: Value) -> Self {
            self.serving.abort();
            let _ = self.serving.await;
            Self::start_on(self.port, [(STATES, states)].into()).await
        }
    }

    async fn answer(
        stream: TcpStream,
        mut answers: watch::Receiver<Answers>,
        asked: Arc<Mutex<Vec<String>>>,
    ) -> Option<()> {
        let mut stream = BufReader::new(stream);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            stream.read_line(&mut request).await.ok()?;
        }
        let asked_for = request.split(' ').nth(1)?;
        asked.lock().expect("no panic").push(asked_for.to_owned());
        let path = asked_for.split('?').next()?;
        let ok = "HTTP/1.1 200 OK\r\n\r\n";
        if path == "/api/v0/live" {
            stream.write_all(ok.as_bytes()).await.ok()?;
            loop {
                answers.changed().await.ok()?;
                let event = "id: 1\ndata: {\"kind\":\"state_changed\",\"session_id\":\"x\"}\n\n";
                stream.write_all(event.as_bytes()).await.ok()?;
            }
        }
        let body = answers.borrow_and_update().get(path).map_or_else(
            || "HTTP/1.1 503 Service Unavailable\r\n\r\n{}".to_owned(),
            |body| format!("{ok}{body}"),
        );
        stream.write_all(body.as_bytes()).await.ok()
    }

    /// The state `kind` since `since`, with what some kinds need.
    pub(crate) fn state(kind: &str, since: &str) -> Value {
        json!({
            "kind": kind, "since": since, "in_subagent": null, "resets_at": null,
            "continues_at": null, "can_see_approvals": true, "more": 0,
            "work": { "kind": "command", "name": null, "since": since },
        })
    }

    /// Session number `number`'s id.
    pub(crate) fn id(number: u128) -> String {
        format!("{number:032x}")
    }

    /// A table of Claude Code sessions 1, 2 and so on, whose agent's own ids are `s-1`, `s-2`.
    pub(crate) fn table(states: impl IntoIterator<Item = Value>) -> Value {
        let sessions: BTreeMap<_, _> = (1..)
            .zip(states)
            .map(|(number, state)| {
                let session = json!({
                    "harness": "claude-code", "native_id": format!("s-{number}"),
                    "root": id(number), "state": state,
                });
                (id(number), session)
            })
            .collect();
        json!({ "number": 1, "sessions": sessions })
    }
}
