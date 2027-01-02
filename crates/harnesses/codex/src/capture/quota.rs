//! The quota poll, with `[agent] check_quota` on: `account/rateLimits/read` from a `codex
//! app-server` started over stdio, as T3 Code's provider probe does, every 5 minutes while
//! `auth.json` holds a `ChatGPT` login and until `codex` is found missing or not executable. It runs with the login's own `CODEX_HOME`, never a
//! copy, so a token refresh lands in the `auth.json` every other Codex process reads, and with its
//! `[otel]` exporters off, so the poll sends no telemetry of its own into scry.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use scry_pipeline::{
    Captured, Position, Source, SourceCtx, SourceDescriptor, SourceError, async_trait,
};
use scry_schema::StreamName;
use serde::Deserialize;
use serde::de::IgnoredAny;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{ChildStdout, Command};
use tokio::time::{MissedTickBehavior, timeout};
use tracing::warn;

use crate::{QUOTA, QUOTA_ACCOUNT};

/// The `-c` overrides that turn the app-server's three exporters off.
const OTEL_OFF: [&str; 3] = [
    "otel.exporter=none",
    "otel.trace_exporter=none",
    "otel.metrics_exporter=none",
];

/// How often the poll runs.
const POLL_EVERY: Duration = Duration::from_mins(5);

/// How long one poll may take, from starting the app-server to its answer.
const POLL_TIMEOUT: Duration = Duration::from_secs(30);

/// How long the app-server may take to exit once its stdin closes, before it is killed.
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// The most characters of an app-server error's message a refusal keeps.
const REASON_CHARS_MAX: usize = 300;

const INITIALIZE_ID: u64 = 1;
const READ_ID: u64 = 2;

/// Polls Codex's rate limits every `every` while `auth.json` holds a `ChatGPT` login, emitting
/// each answer on `codex.quota`; ends when `codex` is missing or not executable.
pub(crate) struct QuotaSource {
    binary: PathBuf,
    home: PathBuf,
    /// How often the poll runs; `POLL_EVERY`.
    every: Duration,
    stream: StreamName,
    descriptor: SourceDescriptor,
}

impl QuotaSource {
    /// A poll that runs `binary` with `CODEX_HOME` set to `home` every 5 minutes, when `home`'s
    /// `auth.json` holds a `ChatGPT` login.
    pub(crate) fn new(binary: PathBuf, home: PathBuf) -> Self {
        let stream = super::stream(QUOTA);
        Self {
            binary,
            home,
            every: POLL_EVERY,
            descriptor: SourceDescriptor {
                streams: Box::new([stream.clone()]),
            },
            stream,
        }
    }

    /// One poll's answer, the app-server's response line unchanged. The app-server runs in
    /// `empty_folder`, since it reads the `.codex/config.toml` of the project it starts in.
    async fn poll(&self, empty_folder: &Path) -> Result<Box<[u8]>, PollError> {
        timeout(POLL_TIMEOUT, self.read_rate_limits(empty_folder))
            .await
            .map_err(|_| PollError::Timeout)?
    }

    async fn read_rate_limits(&self, empty_folder: &Path) -> Result<Box<[u8]>, PollError> {
        let mut child = Command::new(&self.binary)
            .args(OTEL_OFF.iter().flat_map(|setting| ["-c", setting]))
            .arg("app-server")
            .env("CODEX_HOME", &self.home)
            .current_dir(empty_folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| PollError::Start {
                binary: self.binary.clone(),
                source,
            })?;
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let mut replies = BufReader::new(child.stdout.take().expect("stdout is piped")).lines();

        // The app-server takes requests once `initialize` has completed.
        let initialize = format!(
            r#"{{"id":{INITIALIZE_ID},"method":"initialize","params":{{"clientInfo":{{"name":"scry","title":null,"version":"{}"}}}}}}"#,
            env!("CARGO_PKG_VERSION")
        );
        send(&mut stdin, &initialize).await?;
        read_reply(&mut replies, INITIALIZE_ID).await?;
        send(&mut stdin, r#"{"method":"initialized"}"#).await?;
        send(
            &mut stdin,
            &format!(r#"{{"id":{READ_ID},"method":"account/rateLimits/read"}}"#),
        )
        .await?;
        let answer = read_reply(&mut replies, READ_ID).await?;

        // Closing stdin ends the app-server; one that lingers is killed when `child` drops.
        drop(stdin);
        let _ = timeout(EXIT_TIMEOUT, child.wait()).await;
        Ok(answer.into_bytes().into_boxed_slice())
    }

    /// The `ChatGPT` login `auth.json` holds now; `None` when the file is missing, unreadable or
    /// mid-rewrite, or holds another login, as an API key's.
    async fn read_login(&self) -> Option<ChatGptLogin> {
        let auth = tokio::fs::read(self.home.join("auth.json")).await.ok()?;
        serde_json::from_slice::<Auth>(&auth)
            .ok()?
            .into_chatgpt_login()
    }
}

/// `auth.json` through an allowlist of the keys the poll reads: serde skips every other key, and
/// every token but the account id, without copying its value, and reads the API key only for
/// whether one is set.
#[derive(Deserialize)]
struct Auth {
    #[serde(rename = "auth_mode")]
    mode: Option<String>,
    #[serde(rename = "OPENAI_API_KEY")]
    api_key: Option<IgnoredAny>,
    tokens: Option<ChatGptLogin>,
}

impl Auth {
    /// The `ChatGPT` login the file holds, if Codex reads it as one: its `auth_mode` is
    /// `chatgpt`, or it names none and sets no API key, since with no mode Codex prefers an API
    /// key to the tokens (`resolved_mode`, `login/src/auth/manager.rs:1948-1965` at
    /// `rust-v0.172.0`).
    fn into_chatgpt_login(self) -> Option<ChatGptLogin> {
        let is_chatgpt = match self.mode.as_deref() {
            Some(mode) => mode == "chatgpt",
            None => self.api_key.is_none(),
        };
        self.tokens.filter(|_| is_chatgpt)
    }
}

/// The `ChatGPT` login `auth.json`'s `tokens` holds, as far as the poll reads it.
#[derive(Deserialize)]
struct ChatGptLogin {
    account_id: Option<String>,
}

#[async_trait]
impl Source for QuotaSource {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    async fn run(&self, ctx: SourceCtx) -> Result<(), SourceError> {
        let mut ticks = tokio::time::interval(self.every);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = ctx.cancellation().cancelled() => return Ok(()),
                _ = ticks.tick() => {}
            }

            // The poll reads only a ChatGPT login's rate limits; the app-server refuses no login
            // and an API key's (`account_processor.rs:1209-1221` at `rust-v0.172.0`), so none
            // starts for either. A login that appears later is polled from the next tick on.
            let Some(login_before) = self.read_login().await else {
                continue;
            };
            let polled = tokio::select! {
                () = ctx.cancellation().cancelled() => return Ok(()),
                polled = self.poll(ctx.empty_folder()) => polled,
            };

            // Warnings despite crates/STYLE.md Tracing 5: until source health carries failed
            // polls, the agent's log is where they are counted and read.
            let body = match polled {
                Ok(body) => body,
                // A `codex` that isn't there or can't be executed stays so for the run; a
                // restart tries again.
                Err(error) if error.lasts_until_restart() => {
                    warn!(
                        error = &error as &dyn std::error::Error,
                        "quota polls stopped until restart"
                    );
                    return Ok(());
                }
                // Any other failure waits for the next poll; there is nothing to resend.
                Err(error) => {
                    warn!(
                        error = &error as &dyn std::error::Error,
                        "quota poll failed"
                    );
                    continue;
                }
            };

            // The answer is for the login the app-server started with, which only an account
            // unchanged across the poll names; a `/login` during it leaves the account unknown.
            let account_after = self.read_login().await.and_then(|login| login.account_id);
            let attributes = login_before
                .account_id
                .filter(|account| account_after.as_ref() == Some(account))
                .map(|account| (QUOTA_ACCOUNT.clone(), account))
                .into_iter()
                .collect();
            let record = Captured {
                stream: self.stream.clone(),
                body,
                position: Position::Live,
                attributes,
            };
            if ctx.emit(record).await.is_err() {
                return Ok(());
            }
        }
    }
}

/// One poll that got no answer.
#[derive(Debug, Error)]
enum PollError {
    #[error("cannot start {binary}")]
    Start {
        binary: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot write to the app-server")]
    Write(#[source] std::io::Error),
    #[error("cannot read from the app-server")]
    Read(#[source] std::io::Error),
    #[error("the app-server refused request {id}: {reason}")]
    Refused { id: u64, reason: String },
    #[error("the app-server exited before answering request {id}")]
    Exited { id: u64 },
    #[error("the poll took longer than {POLL_TIMEOUT:?}")]
    Timeout,
}

impl PollError {
    /// Whether the failure lasts until a restart: only a start of `codex` can, by
    /// [`scry_pipeline::is_lasting_start_error`]'s rule.
    fn lasts_until_restart(&self) -> bool {
        matches!(self, Self::Start { source, .. } if scry_pipeline::is_lasting_start_error(source))
    }
}

async fn send(stdin: &mut tokio::process::ChildStdin, message: &str) -> Result<(), PollError> {
    stdin
        .write_all(format!("{message}\n").as_bytes())
        .await
        .map_err(PollError::Write)
}

/// A JSON-RPC message's id and its error, if it is one; notifications have no id.
#[derive(Deserialize)]
struct Reply {
    id: Option<u64>,
    error: Option<ReplyError>,
}

/// A JSON-RPC error's reason (`app-server-protocol/src/rpc.rs:82-88` at `rust-v0.172.0`).
#[derive(Deserialize)]
struct ReplyError {
    /// Empty when an error names no reason, which still refuses the request.
    #[serde(default)]
    message: String,
}

/// The line answering request `id`, skipping notifications and other replies.
async fn read_reply(
    replies: &mut Lines<BufReader<ChildStdout>>,
    id: u64,
) -> Result<String, PollError> {
    while let Some(line) = replies.next_line().await.map_err(PollError::Read)? {
        let Ok(reply) = serde_json::from_str::<Reply>(&line) else {
            continue;
        };
        match reply {
            Reply {
                id: Some(reply_id), ..
            } if reply_id != id => {}
            Reply { id: None, .. } => {}
            Reply {
                error: Some(error), ..
            } => {
                return Err(PollError::Refused {
                    id,
                    reason: reason(&error.message),
                });
            }
            Reply { error: None, .. } => return Ok(line),
        }
    }
    Err(PollError::Exited { id })
}

/// An app-server error's `message` cut before `; body=` and to [`REASON_CHARS_MAX`] characters,
/// so the warning a refusal logs on every poll stays short.
fn reason(message: &str) -> String {
    // A failed usage fetch's message ends in the backend's whole HTTP response body
    // (`app-server/src/request_processors/account_processor.rs:1243` and
    // `backend-client/src/client.rs:425, 507` at `rust-v0.172.0`).
    let head = message
        .split_once("; body=")
        .map_or(message, |(head, _)| head);
    head.chars().take(REASON_CHARS_MAX).collect()
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use scry_pipeline::Roots;
    use tokio::sync::mpsc;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::capture::home;

    const ANSWER: &str = r#"{"id":2,"result":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":12,"windowDurationMins":300,"resetsAt":946684800}}}}"#;

    /// A fake `codex` in `dir` that records its arguments, `CODEX_HOME` and stdin there, and
    /// answers each request. The rate-limit read gets a notification and a reply to another
    /// request before `rate_limits_answer`, so a poll must skip both to find its own answer.
    fn fake_codex(dir: &Path, rate_limits_answer: &str) -> PathBuf {
        let binary = dir.join("codex");
        let record = dir.display();
        fs::write(
            &binary,
            format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$@\" > '{record}/args'\n\
                 printf '%s' \"$CODEX_HOME\" > '{record}/home'\n\
                 while IFS= read -r line; do\n\
                 printf '%s\\n' \"$line\" >> '{record}/stdin'\n\
                 case \"$line\" in\n\
                 *'\"id\":1'*) echo '{{\"id\":1,\"result\":{{\"userAgent\":\"codex/0.169.0\"}}}}' ;;\n\
                 *'\"id\":2'*) echo '{{\"method\":\"account/rateLimits/updated\",\"params\":{{}}}}'; echo '{{\"id\":7,\"result\":{{}}}}'; echo '{rate_limits_answer}' ;;\n\
                 esac\n\
                 done\n"
            ),
        )
        .expect("writes");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("chmod");
        binary
    }

    /// A fake `codex` in `dir` that runs the shell `prelude` and then hands over to an
    /// answering [`fake_codex`], which records into `dir/answering`.
    fn fake_codex_after(dir: &Path, prelude: &str) -> PathBuf {
        let answering = dir.join("answering");
        fs::create_dir_all(&answering).expect("creates");
        let answering = fake_codex(&answering, ANSWER);
        let binary = dir.join("codex");
        fs::write(
            &binary,
            format!(
                "#!/bin/sh\n{prelude}\nexec '{answering}' \"$@\"\n",
                answering = answering.display(),
            ),
        )
        .expect("writes");
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("chmod");
        binary
    }

    /// A poll of `binary` on `home` every 10 milliseconds.
    fn fast_source(binary: PathBuf, home: PathBuf) -> QuotaSource {
        QuotaSource {
            every: Duration::from_millis(10),
            ..QuotaSource::new(binary, home)
        }
    }

    /// Writes a `ChatGPT` login's `auth.json` with no account into `home`, so a poll runs there.
    fn log_in(home: &Path) {
        fs::create_dir_all(home).expect("creates");
        fs::write(home.join("auth.json"), r#"{"tokens":{}}"#).expect("writes");
    }

    /// The first record `source` emits once it runs.
    async fn first_record(source: QuotaSource) -> Captured {
        let (sink, mut records) = mpsc::channel(4);
        let cancel = CancellationToken::new();
        let ctx = SourceCtx::new(Box::new([]), sink, cancel.clone());
        let running = tokio::spawn(async move { source.run(ctx).await });
        let record = timeout(Duration::from_secs(10), records.recv())
            .await
            .expect("a sample within 10 s")
            .expect("one sample");
        cancel.cancel();
        running.await.expect("joins").expect("stops cleanly");
        record
    }

    #[tokio::test]
    async fn a_poll_runs_the_app_server_in_the_agents_empty_folder() {
        let dir = tempfile::tempdir().expect("tempdir");
        let empty = tempfile::tempdir().expect("tempdir");
        let empty_folder = empty.path().canonicalize().expect("a real path");
        let prelude = format!("pwd -P > '{}/folder'", dir.path().display());
        let binary = fake_codex_after(dir.path(), &prelude);
        let source = QuotaSource::new(binary, dir.path().to_owned());

        source.poll(&empty_folder).await.expect("answers");

        let folder = fs::read_to_string(dir.path().join("folder")).expect("recorded");
        assert_eq!(Path::new(folder.trim_end()), empty_folder);
    }

    #[tokio::test]
    async fn a_poll_runs_the_app_server_on_the_logins_own_home_with_otel_off() {
        let dir = tempfile::tempdir().expect("tempdir");
        let binary = fake_codex(dir.path(), ANSWER);
        // The login's home is `CODEX_HOME` when it is set, and `~/.codex` otherwise, which the
        // poll runs on here: `Roots` reads variables through a function pointer, which can't
        // return this test's temporary folder.
        let codex_home = Roots::new(
            PathBuf::from("/users/someone"),
            |name| (name == "CODEX_HOME").then(|| "/srv/codex-login".into()),
            None,
        );
        assert_eq!(home(&codex_home), PathBuf::from("/srv/codex-login"));
        let roots = Roots::new(dir.path().join("someone"), |_| None, None);
        let login = home(&roots);
        assert_eq!(login, dir.path().join("someone/.codex"));
        log_in(&login);
        let record = first_record(QuotaSource::new(binary, login.clone())).await;

        assert_eq!(record.stream.as_str(), QUOTA);
        assert_eq!(&*record.body, ANSWER.as_bytes());
        assert_eq!(record.position, Position::Live);
        // The login's `auth.json` names no account, so the record names none.
        assert!(record.attributes.is_empty());
        let read = |name: &str| fs::read_to_string(dir.path().join(name)).expect("recorded");
        assert_eq!(
            read("args").lines().collect::<Vec<_>>(),
            [
                "-c",
                "otel.exporter=none",
                "-c",
                "otel.trace_exporter=none",
                "-c",
                "otel.metrics_exporter=none",
                "app-server",
            ]
        );
        assert_eq!(read("home"), login.to_str().expect("UTF-8"));
        let methods: Vec<String> = read("stdin")
            .lines()
            .map(|line| {
                let message: serde_json::Value = serde_json::from_str(line).expect("JSON");
                message["method"].as_str().expect("a method").to_owned()
            })
            .collect();
        assert_eq!(
            methods,
            ["initialize", "initialized", "account/rateLimits/read"]
        );
    }

    #[tokio::test]
    async fn a_poll_adds_only_the_account_id_of_auth_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let binary = fake_codex(dir.path(), ANSWER);
        let record_with = |auth: &str| {
            let home = dir.path().join("home");
            fs::create_dir_all(&home).expect("creates");
            fs::write(home.join("auth.json"), auth).expect("writes");
            let source = QuotaSource::new(binary.clone(), home);
            async move { first_record(source).await }
        };

        // A ChatGPT login's file, every token in it synthetic.
        let chatgpt = record_with(
            r#"{"OPENAI_API_KEY":null,"tokens":{"id_token":"synthetic-id-token","access_token":"synthetic-access-token","refresh_token":"synthetic-refresh-token","account_id":"account-1"},"last_refresh":"2030-01-01T00:00:00Z"}"#,
        )
        .await;
        assert_eq!(&*chatgpt.body, ANSWER.as_bytes());
        assert_eq!(
            chatgpt.attributes,
            std::collections::BTreeMap::from([(QUOTA_ACCOUNT.clone(), "account-1".to_owned())])
        );
    }

    #[tokio::test]
    async fn only_a_login_codex_reads_as_chatgpts_is_polled() {
        // Codex's choice of login mode: `auth_mode` when set, else a personal access token's or
        // Bedrock's when one is set, else an API key's when one is set, else ChatGPT's
        // (`resolved_mode`, `login/src/auth/manager.rs:1948-1965` at `rust-v0.172.0`); the modes'
        // names are `AuthMode`'s serde names (`protocol/src/auth.rs` at `rust-v0.172.0`).
        let cases = [
            (r#"{"tokens":{"account_id":"account-1"}}"#, true),
            (r#"{"OPENAI_API_KEY":null,"tokens":{}}"#, true),
            (r#"{"auth_mode":"chatgpt","tokens":{}}"#, true),
            (
                r#"{"auth_mode":"chatgpt","OPENAI_API_KEY":"synthetic-api-key","tokens":{}}"#,
                true,
            ),
            // A file Codex's ChatGPT login wrote before it recorded the mode, with the API key
            // the login was exchanged for, which Codex then uses instead of the tokens.
            (
                r#"{"OPENAI_API_KEY":"synthetic-api-key","tokens":{}}"#,
                false,
            ),
            (r#"{"auth_mode":"apikey","tokens":{}}"#, false),
            (r#"{"auth_mode":"bedrockApiKey","tokens":{}}"#, false),
            (
                r#"{"OPENAI_API_KEY":"synthetic-api-key","tokens":null}"#,
                false,
            ),
            (r#"{"auth_mode":"chatgpt","tokens":null}"#, false),
            (r#"{"auth_mode":"chatgpt"}"#, false),
            ("{", false),
        ];
        let dir = tempfile::tempdir().expect("tempdir");
        let source = QuotaSource::new(PathBuf::from("codex"), dir.path().to_owned());
        assert!(source.read_login().await.is_none(), "no auth.json");
        for (auth, is_polled) in cases {
            fs::write(dir.path().join("auth.json"), auth).expect("writes");
            assert_eq!(source.read_login().await.is_some(), is_polled, "{auth}");
        }
    }

    #[tokio::test]
    async fn no_app_server_starts_until_a_chatgpt_login_appears() {
        let dir = tempfile::tempdir().expect("tempdir");
        let binary = fake_codex(dir.path(), ANSWER);
        let home = dir.path().join("home");
        fs::create_dir_all(&home).expect("creates");
        let (sink, mut records) = mpsc::channel(4);
        let cancel = CancellationToken::new();
        let ctx = SourceCtx::new(Box::new([]), sink, cancel.clone());
        let source = fast_source(binary, home.clone());
        let running = tokio::spawn(async move { source.run(ctx).await });

        // No `auth.json`, then an API key's, with no tokens or with a ChatGPT login's tokens
        // beside the key, which Codex uses instead: about ten ticks each start nothing, since
        // the app-server would refuse them.
        let args = dir.path().join("args");
        // test-wait: observe multiple poll intervals without starting the app server.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!args.exists(), "polled with no auth.json");
        for auth in [
            r#"{"OPENAI_API_KEY":"synthetic-api-key","tokens":null}"#,
            r#"{"OPENAI_API_KEY":"synthetic-api-key","tokens":{"account_id":"account-1"}}"#,
        ] {
            fs::write(home.join("auth.json"), auth).expect("writes");
            // test-wait: observe multiple poll intervals with this login and no server.
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!args.exists(), "polled {auth}");
        }

        // A ChatGPT login is polled from the next tick on, without a restart.
        log_in(&home);
        let record = timeout(Duration::from_secs(10), records.recv())
            .await
            .expect("a sample within 10 s")
            .expect("one sample");
        assert_eq!(&*record.body, ANSWER.as_bytes());
        cancel.cancel();
        running.await.expect("joins").expect("stops cleanly");
    }

    #[tokio::test]
    async fn a_codex_that_is_missing_or_not_executable_stops_the_polls() {
        let dir = tempfile::tempdir().expect("tempdir");
        log_in(dir.path());
        let not_executable = dir.path().join("codex");
        fs::write(&not_executable, "#!/bin/sh\n").expect("writes");
        fs::set_permissions(&not_executable, fs::Permissions::from_mode(0o644)).expect("chmod");
        for binary in [dir.path().join("missing"), not_executable] {
            // The source ends by itself, uncancelled, after the first failed start.
            let (sink, _records) = mpsc::channel(4);
            let ctx = SourceCtx::new(Box::new([]), sink, CancellationToken::new());
            let source = fast_source(binary.clone(), dir.path().to_owned());
            timeout(Duration::from_secs(10), source.run(ctx))
                .await
                .unwrap_or_else(|_| panic!("{} was tried again", binary.display()))
                .expect("stops cleanly");
        }
    }

    #[tokio::test]
    async fn a_login_during_the_poll_leaves_its_account_unknown() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        fs::create_dir_all(&home).expect("creates");
        let auth = home.join("auth.json");
        fs::write(&auth, r#"{"tokens":{"account_id":"account-1"}}"#).expect("writes");
        // A `/login` to another account lands while the app-server is running.
        let binary = fake_codex_after(
            dir.path(),
            &format!(
                r#"printf '%s' '{{"tokens":{{"account_id":"account-2"}}}}' > '{auth}'"#,
                auth = auth.display()
            ),
        );

        let record = first_record(QuotaSource::new(binary, home)).await;
        assert_eq!(&*record.body, ANSWER.as_bytes());
        assert!(record.attributes.is_empty(), "{:?}", record.attributes);
    }

    #[tokio::test]
    async fn a_failed_poll_waits_for_the_next_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The first poll's app-server exits before it answers; later ones answer.
        let failed_once = dir.path().join("failed-once");
        let binary = fake_codex_after(
            dir.path(),
            &format!(
                "if [ ! -e '{failed}' ]; then : > '{failed}'; exit 1; fi",
                failed = failed_once.display()
            ),
        );
        log_in(dir.path());
        let record = first_record(fast_source(binary, dir.path().to_owned())).await;
        assert!(failed_once.exists(), "the first poll ran and failed");
        assert_eq!(&*record.body, ANSWER.as_bytes());
    }

    #[tokio::test]
    async fn a_refused_or_failed_poll_has_no_answer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let refused = fake_codex(
            dir.path(),
            r#"{"id":2,"error":{"code":-32600,"message":"chatgpt authentication required to read rate limits"}}"#,
        );
        let home = dir.path().to_owned();
        assert!(matches!(
            QuotaSource::new(refused, home.clone()).poll(Path::new("/")).await,
            Err(PollError::Refused { id: READ_ID, reason })
                if reason == "chatgpt authentication required to read rate limits"
        ));
        // Codex's message for a usage fetch the backend answers with an error page
        // (`backend-client/src/client.rs:425` at `rust-v0.172.0`).
        let failed_fetch = fake_codex(
            dir.path(),
            r#"{"id":2,"error":{"code":-32603,"message":"failed to fetch codex rate limits: GET https://backend.example/wham/usage failed: 502 Bad Gateway; content-type=text/html; body=<html><body>Bad gateway</body></html>"}}"#,
        );
        assert!(matches!(
            QuotaSource::new(failed_fetch, home.clone()).poll(Path::new("/")).await,
            Err(PollError::Refused { id: READ_ID, reason })
                if reason == "failed to fetch codex rate limits: GET https://backend.example/wham/usage failed: 502 Bad Gateway; content-type=text/html"
        ));
        let unexplained = fake_codex(dir.path(), r#"{"id":2,"error":{"code":-32603}}"#);
        assert!(matches!(
            QuotaSource::new(unexplained, home.clone()).poll(Path::new("/")).await,
            Err(PollError::Refused { id: READ_ID, reason }) if reason.is_empty()
        ));
        assert!(matches!(
            QuotaSource::new(dir.path().join("missing"), home)
                .poll(Path::new("/"))
                .await,
            Err(PollError::Start { .. })
        ));
    }

    #[test]
    fn the_poll_runs_every_5_minutes() {
        let source = QuotaSource::new(PathBuf::from("codex"), PathBuf::from("/codex-home"));
        assert_eq!(source.every, Duration::from_mins(5));
    }

    #[test]
    fn only_a_missing_or_not_executable_codex_lasts_until_restart() {
        let start = |kind: std::io::ErrorKind| PollError::Start {
            binary: PathBuf::from("codex"),
            source: std::io::Error::from(kind),
        };
        let cases = [
            // Which start errors last is `scry_pipeline::is_lasting_start_error`'s table.
            (start(std::io::ErrorKind::NotFound), true),
            (start(std::io::ErrorKind::ExecutableFileBusy), false),
            (
                PollError::Refused {
                    id: READ_ID,
                    reason: "rate limited".to_owned(),
                },
                false,
            ),
            (PollError::Exited { id: READ_ID }, false),
            (PollError::Timeout, false),
        ];
        for (error, stops) in cases {
            assert_eq!(error.lasts_until_restart(), stops, "{error:?}");
        }
    }

    #[test]
    fn a_reason_stops_before_the_response_body_and_at_the_cap() {
        let fetch = "failed to fetch codex rate limits";
        let at_cap = "é".repeat(REASON_CHARS_MAX);
        let cases = [
            // Codex's messages for an error status and an undecodable body
            // (`backend-client/src/client.rs:425, 507` at `rust-v0.172.0`).
            (
                format!(
                    "{fetch}: GET https://backend.example/wham/usage failed: 502 Bad Gateway; content-type=text/html; body=<html>\n; body=</html>"
                ),
                format!(
                    "{fetch}: GET https://backend.example/wham/usage failed: 502 Bad Gateway; content-type=text/html"
                ),
            ),
            (
                format!(
                    r#"{fetch}: Decode error for https://backend.example/wham/usage: missing field `rate_limit` at line 1 column 20; content-type=application/json; body={{"user_id":"user-1"}}"#
                ),
                format!(
                    "{fetch}: Decode error for https://backend.example/wham/usage: missing field `rate_limit` at line 1 column 20; content-type=application/json"
                ),
            ),
            // A message without a body is kept whole, and a longer one is cut at the cap by
            // characters, never inside one.
            (
                "chatgpt authentication required to read rate limits".to_owned(),
                "chatgpt authentication required to read rate limits".to_owned(),
            ),
            (
                "x".repeat(REASON_CHARS_MAX + 1),
                "x".repeat(REASON_CHARS_MAX),
            ),
            (at_cap.clone(), at_cap.clone()),
            (format!("{at_cap}é"), at_cap),
        ];
        for (message, expected) in cases {
            assert_eq!(reason(&message), expected, "{message}");
        }
    }
}
