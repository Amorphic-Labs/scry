//! The quota source on `claude-code.quota`.
//!
//! It reads `cachedUsageUtilization` from `.claude.json`, read-only, and whether the file names
//! an account, and emits the key's value unchanged whenever its `fetchedAtMs` advances. Any Claude
//! Code process on the login refreshes that cache at most once a minute.
//!
//! With `[agent] check_quota` on, a read that finds the cache over 10 minutes old starts `claude`
//! in SDK stream-json mode and sends the usage control request, never a prompt, then reads the
//! file again: the reply carries no fetch time, so it is never a sample itself. A login with no
//! cache, as one that has only run `claude --print`, is asked too, until `claude` answers and
//! still leaves none. A read that finds no login, as mid-rewrite or after a logout, starts
//! nothing, and requests are at least one read interval apart, whatever the request interval.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use scry_pipeline::{
    AgentCursor, Captured, Position, Source, SourceCtx, SourceDescriptor, SourceError, async_trait,
};
use scry_schema::StreamName;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::json;
use serde_json::value::RawValue;
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::{Instant, timeout};
use tracing::warn;

use super::CONFIG_DIR_ENV;

/// How often `.claude.json` is read; Claude Code rewrites the cache at most once a minute.
const READ_EVERY: Duration = Duration::from_secs(60);

/// The cache's age past which the source sends the usage request.
const STALE_AFTER_MS: u64 = 10 * 60 * 1000;

/// How long after one usage request the next may go, while the cache stays stale.
const REQUEST_EVERY: Duration = Duration::from_mins(5);

/// How long the usage request may take, from start to answer.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// How long `claude` gets to exit once its input is closed, before it is killed.
const EXIT_TIMEOUT: Duration = Duration::from_secs(5);

/// The request id the usage control request carries, to find its answer.
const USAGE_REQUEST_ID: &str = "scry-usage";

/// The two control requests the Agent SDK sends for its usage call, as JSON lines:
/// `initialize`, then `get_usage` without the local transcript scan (2.1.312).
fn control_requests() -> String {
    let initialize = json!({
        "type": "control_request",
        "request_id": "scry-initialize",
        "request": { "subtype": "initialize" },
    });
    let usage = json!({
        "type": "control_request",
        "request_id": USAGE_REQUEST_ID,
        "request": { "subtype": "get_usage", "skip_behaviors": true },
    });
    format!("{initialize}\n{usage}\n")
}

/// Flag settings for the usage process. They outrank user, project and local settings
/// (2.1.312 applies settings `env` in that order), so this one process runs no hooks and
/// exports no OTel, and the request sends nothing into scry.
const QUIET_SETTINGS: &str =
    r#"{"disableAllHooks":true,"env":{"CLAUDE_CODE_ENABLE_TELEMETRY":"0"}}"#;

/// Reads the quota cache and, given a usage request, refreshes it while it is stale.
pub(crate) struct UsageCacheSource {
    descriptor: SourceDescriptor,
    /// `.claude.json`.
    cache: PathBuf,
    /// How it refreshes a stale cache; `None` only reads, so it contacts no one.
    usage: Option<UsageRequest>,
    read_every: Duration,
}

impl UsageCacheSource {
    /// A source emitting on `stream` from the cache in `cache`.
    pub(crate) fn new(stream: StreamName, cache: PathBuf, usage: Option<UsageRequest>) -> Self {
        Self {
            descriptor: SourceDescriptor {
                streams: Box::new([stream]),
            },
            cache,
            usage,
            read_every: READ_EVERY,
        }
    }

    /// The `fetchedAtMs` of the last sample the collector acknowledged.
    fn resumed_fetched_at_ms(&self, resume: &[AgentCursor]) -> Option<u64> {
        resume.iter().find_map(|cursor| match cursor {
            AgentCursor::Database(cursor) if self.descriptor.streams.contains(&cursor.stream) => {
                cursor.watermark.parse().ok()
            }
            AgentCursor::Database(_) | AgentCursor::File(_) => None,
        })
    }

    /// Reads the cache and emits it when its fetch time is past `emitted_ms`, which then moves
    /// to it; when the login's usage was last fetched, `None` when the read found no login.
    async fn emit_if_advanced(
        &self,
        ctx: &SourceCtx,
        emitted_ms: &mut Option<u64>,
    ) -> Result<Option<LastFetch>, SourceError> {
        let cache = match Login::read(&self.cache).await {
            Some(Login::Cached(cache)) => cache,
            Some(Login::Uncached) => return Ok(Some(LastFetch::Never)),
            None => return Ok(None),
        };
        if emitted_ms.is_none_or(|emitted| cache.fetched_at_ms > emitted) {
            ctx.emit(cache.to_record(&self.descriptor.streams[0]))
                .await
                .map_err(SourceError::new)?;
            *emitted_ms = Some(cache.fetched_at_ms);
        }
        Ok(Some(LastFetch::AtMs(cache.fetched_at_ms)))
    }
}

#[async_trait]
impl Source for UsageCacheSource {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.descriptor
    }

    async fn run(&self, ctx: SourceCtx) -> Result<(), SourceError> {
        let mut emitted_ms = self.resumed_fetched_at_ms(ctx.resume());
        let mut last_request: Option<Instant> = None;
        let mut can_start = true;
        // Whether `claude` answered for a login and still left no cache, as it may for one that
        // pays per call: asking again would start `claude` every few minutes for nothing.
        let mut is_answered_uncached = false;
        loop {
            // Emit the cache when another process, or the request below, refreshed it.
            let last_fetch = self.emit_if_advanced(&ctx, &mut emitted_ms).await?;

            // Fetch usage that is stale or was never fetched, then read the cache again at once. A
            // read that finds no login, as one logged out since, starts nothing. One mid-rewrite
            // waits for the next read.
            if can_start
                && let (Some(usage), Some(last_fetch)) = (&self.usage, last_fetch)
                && !(is_answered_uncached && last_fetch == LastFetch::Never)
                && usage.is_due(last_fetch, last_request)
            {
                last_request = Some(now());
                let mut is_answered = false;
                tokio::select! {
                    () = ctx.cancellation().cancelled() => return Ok(()),
                    sent = usage.send(ctx.empty_folder()) => match sent {
                        Ok(()) => is_answered = true,
                        // Warnings despite crates/STYLE.md Tracing 5: until source health carries
                        // failed requests, the agent's log is where they are counted and read.
                        Err(error) if error.lasts_until_restart() => {
                            // A `claude` that isn't there or can't be executed stays so for
                            // the run; a restart tries again.
                            can_start = false;
                            warn!(
                                error = &error as &dyn std::error::Error,
                                "usage requests stopped until restart"
                            );
                        }
                        Err(error) => {
                            is_answered = matches!(error, UsageRequestError::Refused(_));
                            warn!(error = &error as &dyn std::error::Error, "usage request failed");
                        }
                    }
                }
                let last_fetch = self.emit_if_advanced(&ctx, &mut emitted_ms).await?;
                is_answered_uncached = is_answered && last_fetch == Some(LastFetch::Never);
            }

            tokio::select! {
                () = ctx.cancellation().cancelled() => return Ok(()),
                () = tokio::time::sleep(self.read_every) => {}
            }
        }
    }
}

/// When a login's usage was last fetched, as its cache says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LastFetch {
    /// In milliseconds since the Unix epoch, by the clock of the process that fetched it.
    AtMs(u64),
    /// The login has no cache.
    Never,
}

/// The login `.claude.json` holds.
enum Login {
    /// Its usage is cached.
    Cached(Cache),
    /// It names an account and has no usage cache.
    Uncached,
}

/// The usage cache as `.claude.json` holds it.
struct Cache {
    /// When a Claude Code process wrote it, in milliseconds since the Unix epoch, by its clock.
    fetched_at_ms: u64,
    /// The key's value, byte for byte.
    body: Box<[u8]>,
}

/// The keys of `.claude.json` scry reads: the usage cache, and only whether there is an account.
#[derive(Deserialize)]
struct GlobalConfig<'a> {
    #[serde(rename = "cachedUsageUtilization", borrow)]
    cached_usage: Option<&'a RawValue>,
    #[serde(rename = "oauthAccount")]
    account: Option<IgnoredAny>,
}

/// The cache's fetch time.
#[derive(Deserialize)]
struct FetchStamp {
    #[serde(rename = "fetchedAtMs")]
    fetched_at_ms: u64,
}

impl Login {
    /// The login in `path`; `None` when the file is missing, names no account and has no cache, or
    /// doesn't parse, as while Claude Code rewrites it, or when the cache has no `fetchedAtMs`.
    async fn read(path: &Path) -> Option<Self> {
        let file = tokio::fs::read(path).await.ok()?;
        Self::parse(&file)
    }

    fn parse(file: &[u8]) -> Option<Self> {
        let config = serde_json::from_slice::<GlobalConfig<'_>>(file).ok()?;
        let Some(cached) = config.cached_usage else {
            return config.account.map(|IgnoredAny| Self::Uncached);
        };
        let stamp = serde_json::from_str::<FetchStamp>(cached.get()).ok()?;
        Some(Self::Cached(Cache {
            fetched_at_ms: stamp.fetched_at_ms,
            body: cached.get().as_bytes().into(),
        }))
    }
}

impl Cache {
    /// The sample as a record on `stream`, its fetch time as the watermark.
    fn to_record(&self, stream: &StreamName) -> Captured {
        Captured {
            stream: stream.clone(),
            body: self.body.clone(),
            position: Position::Database {
                partition: None,
                watermark: self.fetched_at_ms.to_string().into(),
            },
            attributes: std::collections::BTreeMap::new(),
        }
    }
}

/// The usage request: `claude` started in SDK stream-json mode on the login's own config
/// folder, never a copy, so a token refresh it makes lands where every other process reads.
pub(crate) struct UsageRequest {
    binary: PathBuf,
    /// The config folder to name as `CLAUDE_CONFIG_DIR`, when the site moved it; otherwise the
    /// process inherits the agent's environment.
    config_dir: Option<PathBuf>,
    /// How long after one request the next may go; `REQUEST_EVERY`.
    every: Duration,
}

/// Why the usage request failed: it got no answer, or an error answer.
#[derive(Debug, Error)]
pub(crate) enum UsageRequestError {
    /// The binary couldn't be started.
    #[error("cannot start {binary}")]
    Start {
        /// The binary.
        binary: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Writing the request or reading the answer failed.
    #[error("cannot exchange control messages with claude")]
    Exchange(#[source] std::io::Error),
    /// No answer within the request's timeout.
    #[error("claude didn't answer the usage request in time")]
    Timeout,
    /// The process ended without answering.
    #[error("claude ended without answering the usage request")]
    Unanswered,
    /// The answer was an error, with its reason.
    #[error("claude refused the usage request: {0}")]
    Refused(String),
}

impl UsageRequestError {
    /// Whether the failure lasts until a restart: only a start of `claude` can, by
    /// [`scry_pipeline::is_lasting_start_error`]'s rule.
    fn lasts_until_restart(&self) -> bool {
        matches!(self, Self::Start { source, .. } if scry_pipeline::is_lasting_start_error(source))
    }
}

/// One line of `claude`'s stream-json output, as far as the usage answer needs it.
#[derive(Deserialize)]
struct OutputLine {
    #[serde(rename = "type")]
    kind: String,
    response: Option<ControlResponse>,
}

/// The answer to one control request.
#[derive(Deserialize)]
#[serde(tag = "subtype", rename_all = "snake_case")]
enum ControlResponse {
    Success {
        request_id: String,
    },
    Error {
        request_id: String,
        /// The reason.
        error: String,
    },
}

impl UsageRequest {
    pub(crate) const fn new(binary: PathBuf, config_dir: Option<PathBuf>) -> Self {
        Self {
            binary,
            config_dir,
            every: REQUEST_EVERY,
        }
    }

    /// Whether to send the request now: the usage was never fetched or, at `last_fetch`, over 10
    /// minutes ago, and the last request, at `last_request`, is at least `every` ago.
    fn is_due(&self, last_fetch: LastFetch, last_request: Option<Instant>) -> bool {
        let is_stale = match last_fetch {
            LastFetch::AtMs(at) => now_unix_ms().saturating_sub(at) > STALE_AFTER_MS,
            LastFetch::Never => true,
        };
        is_stale && last_request.is_none_or(|at| now().duration_since(at) >= self.every)
    }

    /// Starts `claude`, sends the usage control request and waits for its answer, failing
    /// with the reason of an error answer; `claude` exits once its input closes, or is killed. It
    /// runs in `empty_folder`, since `QUIET_SETTINGS` don't outrank a project's `apiKeyHelper`,
    /// which is a command.
    async fn send(&self, empty_folder: &Path) -> Result<(), UsageRequestError> {
        let mut command = Command::new(&self.binary);
        // Without `--strict-mcp-config`, `claude` would start every MCP server the user configured
        // to answer one question about quota. Claude Code refuses the flag on a machine whose
        // administrator manages its MCP servers; there the request fails, and quota comes only
        // from what Claude Code caches on its own.
        command
            .args([
                "--print",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--no-session-persistence",
                "--strict-mcp-config",
                "--settings",
                QUIET_SETTINGS,
            ])
            .current_dir(empty_folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(config_dir) = &self.config_dir {
            command.env(CONFIG_DIR_ENV, config_dir);
        }
        let mut child = command.spawn().map_err(|source| UsageRequestError::Start {
            binary: self.binary.clone(),
            source,
        })?;
        let mut input = child.stdin.take().expect("stdin is piped");
        let output = child.stdout.take().expect("stdout is piped");

        let exchange = async {
            input
                .write_all(control_requests().as_bytes())
                .await
                .map_err(UsageRequestError::Exchange)?;
            let mut lines = BufReader::new(output).lines();
            while let Some(line) = lines
                .next_line()
                .await
                .map_err(UsageRequestError::Exchange)?
            {
                if let Some(answer) = usage_answer(&line) {
                    return answer;
                }
            }
            Err(UsageRequestError::Unanswered)
        };
        let answered = timeout(REQUEST_TIMEOUT, exchange)
            .await
            .unwrap_or(Err(UsageRequestError::Timeout));

        // Closing its input ends the session; a process that lingers is killed on drop.
        drop(input);
        let _ = timeout(EXIT_TIMEOUT, child.wait()).await;
        answered
    }
}

/// The usage control request's answer, when `line` is it: success, or an error with its reason.
fn usage_answer(line: &str) -> Option<Result<(), UsageRequestError>> {
    let line = serde_json::from_str::<OutputLine>(line).ok()?;
    if line.kind != "control_response" {
        return None;
    }
    match line.response? {
        ControlResponse::Success { request_id } if request_id == USAGE_REQUEST_ID => Some(Ok(())),
        ControlResponse::Error { request_id, error } if request_id == USAGE_REQUEST_ID => {
            Some(Err(UsageRequestError::Refused(error)))
        }
        ControlResponse::Success { .. } | ControlResponse::Error { .. } => None,
    }
}

/// The monotonic clock, for spacing usage requests.
fn now() -> Instant {
    #[expect(
        clippy::disallowed_methods,
        reason = "the agent-side quota source spaces its requests in real time; no normalizer reads it"
    )]
    Instant::now()
}

/// The wall clock, in milliseconds since the Unix epoch, to compare with the cache's
/// `fetchedAtMs`, which Claude Code stamps with its own wall clock.
fn now_unix_ms() -> u64 {
    #[expect(
        clippy::disallowed_methods,
        reason = "the cache's age is measured against the wall clock that stamped it"
    )]
    let now = SystemTime::now();
    now.duration_since(UNIX_EPOCH).map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

#[cfg(test)]
mod tests;
