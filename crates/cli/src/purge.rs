//! `scry purge`: asks the running server to purge one session, or one secret, through
//! `POST /api/v0/purges/sessions` or `/secrets` on its API port. The server does the work in the
//! background; this prints the purge's id. A secret purge first reads every raw record for the
//! secret's copies, which takes longer the more raw there is, so this waits for the answer as
//! long as the server takes.

use std::fmt::{self, Write as _};
use std::io::{self, Read};
use std::path::PathBuf;

use anyhow::{Context as _, bail, ensure};
use chrono::Utc;
use clap::Subcommand;
use scry_schema::SessionId;
use scry_server::{Purge, SecretPurgeRequest, SessionPurgeRequest, SessionRef, SignInKey};
use serde::Deserialize;

use crate::loopback::{
    FIND_THE_SESSION, exchange, get, path_segment, read_answer, refusal, unreachable,
};
use crate::print;
use crate::site::Site;
use crate::terminal::{Failure, Next, Printable, is_confirmed};
use crate::{files, stdin, up};

/// How to pipe a secret to `scry purge secret`, which starts each refusal to read it.
const PIPE_THE_SECRET: &str = "pipe the secret to standard input, such as \
     `read -rs secret; printf %s \"$secret\" | scry purge secret --rule <rule>` in bash or zsh \
     (one line only; for a private key, which has several, purge the sessions that hold it)";

/// `scry purge`'s subcommands.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub(crate) enum PurgeCommand {
    #[command(flatten)]
    Start(PurgeRequest),
    /// Record a deleted or expired session again, after `scry down`. The next start reads what its
    /// agent still holds of it; what scry deleted beyond that doesn't come back.
    TakeBack {
        /// The session, by the id it was deleted by.
        #[arg(value_name = "ID")]
        session: SessionId,
    },
    /// Go on with the list of deleted sessions as it is, after a start that stopped because scry
    /// can't tell which sessions were deleted. Those it doesn't name can come back.
    ConfirmList {
        /// Don't ask first.
        #[arg(long)]
        yes: bool,
    },
}

/// What `scry purge` removes.
#[derive(Debug, PartialEq, Eq, Subcommand)]
pub(crate) enum PurgeRequest {
    /// One session: its raw records and every row, link and index entry derived from them.
    Session {
        /// The session: the id the web app shows, the agent's own, or the start of either. Any but
        /// the first is looked up, and purged once you confirm the session it names.
        #[arg(value_name = "ID")]
        session: SessionRef,
        /// Also drop its tokens and cost from every total, which otherwise stay as a deleted
        /// session's, without any of its text. Works on a session deleted before too.
        #[arg(long)]
        drop_usage: bool,
    },
    /// One secret the sanitizer tagged, read from standard input, masked in the body and attributes
    /// of every log and span; the content around it stays.
    ///
    /// A copy in a record's resource, such as the process's command line, stays: purging its
    /// session removes it, and nothing removes it from a record of no session, such as a Codex
    /// metric. Scope and link attributes, status messages and names aren't scanned.
    Secret {
        /// The sanitizer rule that tagged it, such as `github-pat`.
        #[arg(long)]
        rule: String,
    },
}

/// What `GET /api/v0/sessions/{session_id}` answers, as far as the question before a purge needs it.
#[derive(Debug, Deserialize)]
struct Found {
    session: FoundSession,
}

#[derive(Debug, Deserialize)]
struct FoundSession {
    id: SessionId,
    harness: String,
    title: Option<String>,
    start: String,
}

impl fmt::Display for FoundSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            id,
            harness,
            title,
            start,
        } = self;
        write!(f, "the {} session {id}", Printable(harness))?;
        if let Some(title) = title {
            write!(f, ", \"{}\",", Printable(title))?;
        }
        write!(f, " of {}", Printable(start))
    }
}

#[derive(Debug, thiserror::Error)]
#[error("`{named}` isn't a session's whole id, and a purge can't be undone: it names {session}")]
struct NotWholeIdError {
    named: SessionRef,
    session: FoundSession,
}

/// The id of the session `named` finds on the server whose API listens on `port`, once the person
/// at the terminal confirms it: a purge can't be undone, and a mistyped or cut-off id may name a
/// session nobody meant. Without a terminal it is refused with the whole command to run.
async fn confirmed(
    port: u16,
    key: &SignInKey,
    named: &SessionRef,
    drop_usage: bool,
    input: stdin::Input<impl Read + Send>,
) -> anyhow::Result<SessionId> {
    let path = format!("/api/v0/sessions/{}", path_segment(&named.to_string()));
    let response = exchange(port, get(&path, Some(key)).as_bytes())
        .await
        .with_context(|| unreachable(port))?;
    let (status, body) = read_answer(&response)?;
    if status != 200 {
        return Err(refusal("purge", status, body, FIND_THE_SESSION));
    }
    let Found { session } =
        serde_json::from_str(body).context("the server's session doesn't parse")?;
    let (flag, kept) = if drop_usage {
        (" --drop-usage", "")
    } else {
        ("", " but its tokens and cost")
    };
    let whole = Next::run(
        "",
        format!("scry purge session {}{flag}", session.id),
        " purges it",
    );
    if matches!(input, stdin::Input::Piped(_)) {
        let named = named.clone();
        bail!(Failure::of(NotWholeIdError { named, session }, whole));
    }
    let question = format_args!(
        "`{named}` names {session}. A purge removes everything scry stores of it{kept} and can't be \
         undone.\nType `yes` to purge it: "
    );
    if !is_confirmed(question, io::stdin().lock(), io::stderr())? {
        bail!(Failure::new(
            "nothing purged: the answer wasn't `yes`",
            whole
        ));
    }
    Ok(session.id)
}

/// Starts `request`'s purge on the server whose API listens on `port`, reading a secret from
/// `input`, and prints the purge's id. Fails when the server doesn't answer, finds nothing to
/// purge, or fails to start it, naming the server's reason.
pub(crate) async fn purge(
    port: u16,
    key: &SignInKey,
    request: &PurgeRequest,
    input: stdin::Input<impl Read + Send>,
) -> anyhow::Result<()> {
    let sent = match request {
        PurgeRequest::Session {
            session,
            drop_usage,
        } => SessionPurgeRequest {
            session_id: match session.id() {
                Some(id) => id,
                None => confirmed(port, key, session, *drop_usage, input).await?,
            },
            drop_usage: *drop_usage,
        }
        .to_http(key),
        PurgeRequest::Secret { rule } => SecretPurgeRequest {
            rule: rule.clone(),
            value: stdin::read_value(input, PIPE_THE_SECRET)?,
        }
        .to_http(key),
    };
    let response = exchange(port, &sent)
        .await
        .with_context(|| unreachable(port))?;
    let (status, body) = read_answer(&response)?;
    if status != 202 {
        let next = match request {
            PurgeRequest::Session { .. } => FIND_THE_SESSION,
            PurgeRequest::Secret { .. } => Next::run(
                "check the value, and take the rule from the mark that hides it on its session's \
                 page, which ",
                "scry open",
                " opens",
            ),
        };
        return Err(refusal("purge", status, body, next));
    }
    let Purge { id, .. } =
        serde_json::from_str(body).context("the server's purge doesn't parse")?;
    print(format_args!(
        "Purge {id} started. It runs in the background; `GET /api/v0/purges/{id}` shows how far \
         it has come.\n"
    ))
}

#[derive(Debug, thiserror::Error)]
#[error("session {session} isn't deleted")]
struct NotDeletedError {
    session: SessionId,
}

/// Takes `session` off the list of deleted sessions, once scry is down, and deletes the agent's
/// cursors, so the next start reads its files from their beginning. Fails when it isn't deleted.
pub(crate) async fn take_back(site: &Site, session: SessionId) -> anyhow::Result<()> {
    let _lock = up::DownLock::take_stopped(site).await?;
    #[expect(
        clippy::disallowed_methods,
        reason = "the list notes when the session was asked back"
    )]
    let now = Utc::now();
    ensure!(
        site.deleted_sessions()?.take_back(session, now)?,
        Failure::of(
            NotDeletedError { session },
            Next::run("check the id with ", "scry purge take-back --help", "")
        )
    );
    // The event ids drop each line that was stored before.
    files::remove_dir_if_exists(&site.agent_state_dir())
}

/// When the last of what a purge removes is off the disk, which a backup copies as it is.
const LAST_BYTES: &str = "The last of it is off the disk about 15 minutes after the purge ends; a \
     backup taken before then still holds it.";

/// What `request`'s purge doesn't reach, for the person who asked: of `backups`, the folders of the
/// backups someone took, each of which may hold what it removes.
pub(crate) fn what_stays(request: &PurgeRequest, backups: &[PathBuf]) -> String {
    let mut text = match request {
        PurgeRequest::Session { drop_usage, .. } => format!(
            "scry deletes the session from its databases, and its snapshots from before an upgrade \
             go too. It stays deleted when you resume it or restore a backup, until \
             `scry purge take-back`.{}\n\
             {LAST_BYTES}\n\
             These keep what they hold of it:\n\
             - the agent's own session file, which scry never changes\n\
             - its subagents' sessions and its forks: delete each by its own id\n",
            if *drop_usage {
                ""
            } else {
                " Its tokens and cost stay in the totals; `--drop-usage` drops them too."
            }
        ),
        PurgeRequest::Secret { .. } => format!(
            "scry masks the secret in its databases, and its snapshots from before an upgrade go \
             too.\n\
             {LAST_BYTES}\n\
             These keep what they hold of it:\n\
             - the agent's own session files, which scry never changes\n"
        ),
    };
    for folder in backups {
        writeln!(
            text,
            "- your backup {}: delete the folder to be rid of it",
            folder.display()
        )
        .expect("writing to a String cannot fail");
    }
    text.push_str("- any copy or snapshot another program made\n");
    text
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    fn piped(text: &str) -> stdin::Input<&[u8]> {
        stdin::Input::Piped(text.as_bytes())
    }

    /// An answer to a secret purge that started.
    const STARTED: &str = "HTTP/1.1 202 Accepted\r\n\r\n{\"id\":\"0b6e0000-0000-4000-8000-000000000000\",\
                           \"requested_by\":\"local\",\"requested_at\":\"2026-11-05T00:00:00Z\",\
                           \"ended_at\":null,\"steps_done\":0,\"steps_total\":null,\"stall\":null,\
                           \"target\":{\"kind\":\"secret\",\"rule\":\"github-pat\",\
                           \"session_count\":0,\"masked_span_count\":1,\"masked\":[]}}";

    /// The request `purge` sends for `request` with `input`, and its result when the server
    /// answers `response` `delay` after it reads the request.
    async fn purge_answered_with(
        request: &PurgeRequest,
        input: &str,
        response: &'static str,
        delay: Duration,
    ) -> (String, anyhow::Result<()>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("binds");
        let port = listener.local_addr().expect("a bound address").port();
        let server = tokio::spawn(async move {
            let (mut connection, _) = listener.accept().await.expect("accepts");
            let mut sent = vec![0; 4096];
            let n = connection.read(&mut sent).await.expect("reads the request");
            // test-wait: simulate a slow server response for the request deadline.
            tokio::time::sleep(delay).await;
            connection
                .write_all(response.as_bytes())
                .await
                .expect("answers");
            String::from_utf8(sent[..n].to_vec()).expect("a text request")
        });
        let key = SignInKey::new("synthetic-key");
        let purged = purge(port, &key, request, piped(input)).await;
        (server.await.expect("the server task ends"), purged)
    }

    #[tokio::test]
    async fn a_secret_purge_sends_the_value_from_stdin_in_the_body_alone() {
        let request = PurgeRequest::Secret {
            rule: "github-pat".to_owned(),
        };
        let (sent, purged) =
            purge_answered_with(&request, "s3cr3t-value\n", STARTED, Duration::ZERO).await;
        purged.expect("a started purge is a success");
        let (head, body) = sent.split_once("\r\n\r\n").expect("a head and a body");
        assert!(
            head.starts_with("POST /api/v0/purges/secrets HTTP/1.0"),
            "{head}"
        );
        assert!(!head.contains("s3cr3t"), "{head}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).expect("JSON"),
            json!({ "rule": "github-pat", "value": "s3cr3t-value" })
        );
    }

    #[tokio::test]
    async fn a_refused_purge_names_the_servers_reason() {
        let refused = "HTTP/1.1 404 Not Found\r\n\r\n{\"title\":\"Not found\",\
                       \"detail\":\"the session index holds no record of session ab\"}";
        let request = PurgeRequest::Session {
            drop_usage: false,
            session: SessionId::from_bytes([0xab; 16]).into(),
        };
        let (sent, purged) = purge_answered_with(&request, "", refused, Duration::ZERO).await;
        assert!(
            sent.starts_with("POST /api/v0/purges/sessions HTTP/1.0"),
            "{sent}"
        );
        let error = purged.expect_err("a refusal is an error").to_string();
        assert!(error.contains("no record of session"), "{error}");
    }

    #[tokio::test]
    async fn the_start_of_an_id_purges_nothing_until_it_is_confirmed() {
        let found = "HTTP/1.1 200 OK\r\n\r\n{\"session\":{\"id\":\"0197abab0197abab0197abab0197abab\",\
                     \"harness\":\"codex\",\"title\":\"Fix \\u001b[2J auth\",\
                     \"start\":\"2026-11-05T00:00:00Z\",\"cwd\":null}}";
        let request = PurgeRequest::Session {
            session: "0197/..?x".parse().expect("one word"),
            drop_usage: true,
        };
        let (sent, purged) = purge_answered_with(&request, "yes\n", found, Duration::ZERO).await;
        // It asks which session that is, and no more: the answer above is the only one it gets.
        assert!(
            sent.starts_with("GET /api/v0/sessions/0197%2F..%3Fx HTTP/1.0\r\n"),
            "{sent}"
        );
        let error = crate::terminal::report(&purged.expect_err("nobody confirmed it"));
        assert!(
            error.contains("it names the codex session 0197abab0197abab0197abab0197abab, \"Fix \\u{1b}[2J auth\","),
            "{error}"
        );
        assert!(
            error.ends_with(
                "`scry purge session 0197abab0197abab0197abab0197abab --drop-usage` purges it"
            ),
            "{error}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_secret_purge_waits_however_long_the_find_takes() {
        let request = PurgeRequest::Secret {
            rule: "github-pat".to_owned(),
        };
        // An hour, as a find over a large raw may take before the server answers.
        let find_time = Duration::from_secs(3600);
        let (_, purged) = purge_answered_with(&request, "s3cr3t-value", STARTED, find_time).await;
        purged.expect("a purge started after a long find is a success");
    }

    #[tokio::test]
    async fn a_secret_typed_at_a_terminal_is_refused_with_how_to_pipe_it() {
        let request = PurgeRequest::Secret {
            rule: "github-pat".to_owned(),
        };
        // Refused before any request is sent, so no server listens on the port.
        let key = SignInKey::new("synthetic-key");
        let error = purge(0, &key, &request, stdin::Input::<&[u8]>::Terminal)
            .await
            .expect_err("a terminal is refused")
            .to_string();
        assert!(error.starts_with(PIPE_THE_SECRET), "{error}");
        assert!(error.contains("| scry purge secret --rule"), "{error}");
    }

    #[test]
    fn a_purge_names_each_backup_it_cannot_reach() {
        let backups = [
            "/state/backups/20261101000000",
            "/state/backups/20261102000000",
        ]
        .map(PathBuf::from);
        let session = |drop_usage| PurgeRequest::Session {
            session: SessionId::from_bytes([0xab; 16]).into(),
            drop_usage,
        };
        let text = what_stays(&session(false), &backups);
        for backup in &backups {
            assert!(
                text.contains(&format!("- your backup {}:", backup.display())),
                "{text}"
            );
        }
        assert!(text.contains("tokens and cost stay"), "{text}");
        assert!(!what_stays(&session(true), &[]).contains("tokens"));
    }
}
