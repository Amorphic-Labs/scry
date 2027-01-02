use std::io::ErrorKind;
use std::sync::Arc;

use scry_pipeline::DatabaseCursor;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::*;
use crate::capture::write_executable;

/// A fetch time in 1970, so the cache is stale.
const STALE_MS: u64 = 1;
/// A fetch time in 2100, so the cache is fresh.
const FRESH_MS: u64 = 4_102_444_800_000;
/// A synthetic Anthropic API key elsewhere in the file; no account has it.
const SECRET: &str = "sk-ant-api03-SYNTHETICxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx";

fn quota_stream() -> StreamName {
    "claude-code.quota".parse().expect("a valid stream")
}

/// `cachedUsageUtilization` with `fetched_at_ms` and a five-hour window at `percent`.
fn cached_usage(fetched_at_ms: u64, percent: u32) -> String {
    format!(
        r#"{{"accountUuid":"00000000-0000-4000-8000-000000000001","fetchedAtMs":{fetched_at_ms},"utilization":{{"five_hour":{{"utilization":{percent},"resets_at":"2026-11-02T20:00:00Z"}}}}}}"#
    )
}

/// A `.claude.json` holding `cached` among keys scry must never read.
fn global_config(cached: &str) -> String {
    format!(
        r#"{{"numStartups":12,"primaryApiKey":"{SECRET}","oauthAccount":{{"emailAddress":"person@example.com"}},"cachedUsageUtilization":{cached},"projects":{{}}}}"#
    )
}

/// A running quota source over `cache`, and its records.
struct Running {
    records: mpsc::Receiver<Captured>,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), SourceError>>,
}

impl Running {
    /// The source reading every 20 ms.
    fn start(
        cache: PathBuf,
        usage: impl Into<Option<UsageRequest>>,
        resume: Vec<AgentCursor>,
    ) -> Self {
        Self::start_reading_every(cache, usage, resume, Duration::from_millis(20))
    }

    fn start_reading_every(
        cache: PathBuf,
        usage: impl Into<Option<UsageRequest>>,
        resume: Vec<AgentCursor>,
        read_every: Duration,
    ) -> Self {
        let mut source = UsageCacheSource::new(quota_stream(), cache, usage.into());
        source.read_every = read_every;
        let source = Arc::new(source);
        let (sink, records) = mpsc::channel(16);
        let cancel = CancellationToken::new();
        let ctx = SourceCtx::new(resume.into(), sink, cancel.clone());
        let task = tokio::spawn(async move { source.run(ctx).await });
        Self {
            records,
            cancel,
            task,
        }
    }

    async fn next(&mut self) -> Captured {
        timeout(Duration::from_secs(10), self.records.recv())
            .await
            .expect("a record in time")
            .expect("the source runs")
    }

    /// Whether another record arrives within 200 ms.
    async fn is_quiet(&mut self) -> bool {
        timeout(Duration::from_millis(200), self.records.recv())
            .await
            .is_err()
    }

    async fn stop(self) {
        self.cancel.cancel();
        self.task
            .await
            .expect("no panic")
            .expect("stops cleanly on cancel");
    }
}

/// A usage request whose `claude` doesn't exist, so a stale cache's request fails at once.
fn missing_claude() -> UsageRequest {
    UsageRequest::new(PathBuf::from("/nonexistent/claude"), None)
}

#[tokio::test]
async fn only_the_cached_usage_key_reaches_the_record() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = home.path().join(".claude.json");
    let cached = cached_usage(FRESH_MS, 41);
    std::fs::write(&cache, global_config(&cached)).expect("writes");
    let mut running = Running::start(cache, missing_claude(), Vec::new());

    let record = running.next().await;

    assert_eq!(record.stream, quota_stream());
    assert_eq!(&*record.body, cached.as_bytes());
    let body = String::from_utf8(record.body.into_vec()).expect("utf-8");
    assert!(!body.contains(SECRET) && !body.contains("person@example.com"));
    assert_eq!(
        record.position,
        Position::Database {
            partition: None,
            watermark: FRESH_MS.to_string().into()
        }
    );
    running.stop().await;
}

#[tokio::test]
async fn a_sample_is_emitted_only_when_its_fetch_time_advances() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = home.path().join(".claude.json");
    std::fs::write(&cache, global_config(&cached_usage(1_000, 10))).expect("writes");
    let mut running = Running::start(cache.clone(), missing_claude(), Vec::new());
    assert_eq!(
        &*running.next().await.body,
        cached_usage(1_000, 10).as_bytes()
    );

    // Rewritten with the same fetch time, as when another key of the file changes.
    std::fs::write(&cache, global_config(&cached_usage(1_000, 99))).expect("writes");
    assert!(running.is_quiet().await);
    // A file mid-rewrite doesn't parse and is skipped.
    std::fs::write(&cache, "{\"cachedUsageUtilization\":").expect("writes");
    assert!(running.is_quiet().await);

    std::fs::write(&cache, global_config(&cached_usage(2_000, 20))).expect("writes");
    assert_eq!(
        &*running.next().await.body,
        cached_usage(2_000, 20).as_bytes()
    );
    running.stop().await;
}

#[tokio::test]
async fn a_restart_resumes_after_the_acknowledged_fetch_time() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = home.path().join(".claude.json");
    std::fs::write(&cache, global_config(&cached_usage(1_000, 10))).expect("writes");
    let acknowledged = AgentCursor::Database(DatabaseCursor {
        stream: quota_stream(),
        partition: None,
        watermark: "1000".into(),
    });
    let mut running = Running::start(cache.clone(), missing_claude(), vec![acknowledged]);
    assert!(running.is_quiet().await);

    std::fs::write(&cache, global_config(&cached_usage(1_001, 11))).expect("writes");
    assert_eq!(
        running.next().await.position,
        Position::Database {
            partition: None,
            watermark: "1001".into()
        }
    );
    running.stop().await;
}

#[tokio::test]
async fn another_streams_cursor_is_not_resumed() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = home.path().join(".claude.json");
    std::fs::write(&cache, global_config(&cached_usage(1_000, 10))).expect("writes");
    let other = AgentCursor::Database(DatabaseCursor {
        stream: "claude-code.other".parse().expect("a valid stream"),
        partition: None,
        watermark: "5000".into(),
    });
    let mut running = Running::start(cache, missing_claude(), vec![other]);

    assert_eq!(
        running.next().await.position,
        Position::Database {
            partition: None,
            watermark: "1000".into()
        }
    );
    running.stop().await;
}

/// A fake `claude` named `name` in `dir` that records its arguments, its `CLAUDE_CONFIG_DIR`
/// and its input, and runs the shell commands `on_usage` for the usage request.
fn scripted_claude(dir: &Path, name: &str, on_usage: &str) -> PathBuf {
    let binary = dir.join(name);
    let dir = dir.display();
    write_executable(
        &binary,
        &format!(
            r#"#!/bin/sh
printf '%s\n' "$@" > '{dir}/args'
printf '%s' "${{CLAUDE_CONFIG_DIR-unset}}" > '{dir}/config-dir'
while IFS= read -r line; do
  printf '%s\n' "$line" >> '{dir}/input'
  case "$line" in *get_usage*) {on_usage} ;; esac
done
"#
        ),
    );
    binary
}

/// A fake `claude` in `dir` that answers the usage request after refreshing `cache` to
/// `refreshed`.
fn fake_claude(dir: &Path, cache: &Path, refreshed: &str) -> PathBuf {
    let cache = cache.display();
    scripted_claude(
        dir,
        "claude",
        &format!(
            r#"printf '%s' '{refreshed}' > '{cache}'; printf '%s\n' '{{"type":"control_response","response":{{"subtype":"success","request_id":"scry-usage","response":{{}}}}}}'"#
        ),
    )
}

#[tokio::test]
async fn a_stale_cache_is_refreshed_through_the_usage_request_without_a_prompt() {
    let home = tempfile::tempdir().expect("tempdir");
    let config_dir = home.path().join("config");
    std::fs::create_dir(&config_dir).expect("creates");
    let cache = config_dir.join(".claude.json");
    std::fs::write(&cache, global_config(&cached_usage(STALE_MS, 10))).expect("writes");
    let refreshed = global_config(&cached_usage(FRESH_MS, 55));
    let binary = fake_claude(home.path(), &cache, &refreshed);
    let usage = UsageRequest::new(binary, Some(config_dir.clone()));
    let mut running = Running::start(cache, usage, Vec::new());

    let stale = running.next().await;
    let fresh = running.next().await;

    assert_eq!(&*stale.body, cached_usage(STALE_MS, 10).as_bytes());
    assert_eq!(&*fresh.body, cached_usage(FRESH_MS, 55).as_bytes());
    // The cache is fresh now, so no second request follows.
    assert!(running.is_quiet().await);
    running.stop().await;

    let read = |name: &str| std::fs::read_to_string(home.path().join(name)).expect("recorded");
    let args: Vec<String> = read("args").lines().map(str::to_owned).collect();
    let settings_at = args
        .iter()
        .position(|arg| arg == "--settings")
        .expect("--settings");
    let settings: serde_json::Value =
        serde_json::from_str(&args[settings_at + 1]).expect("settings are JSON");
    assert_eq!(settings["disableAllHooks"], true);
    assert_eq!(settings["env"]["CLAUDE_CODE_ENABLE_TELEMETRY"], "0");
    for flag in ["--print", "--no-session-persistence", "--strict-mcp-config"] {
        assert!(args.iter().any(|arg| arg == flag), "{flag} in {args:?}");
    }
    assert_eq!(read("config-dir"), config_dir.display().to_string());
    // Control requests only: no user message, so no prompt reaches the API.
    let input = read("input");
    let subtypes: Vec<String> = input
        .lines()
        .map(|line| {
            let line: serde_json::Value = serde_json::from_str(line).expect("JSON lines");
            assert_eq!(line["type"], "control_request", "{line}");
            line["request"]["subtype"]
                .as_str()
                .expect("a subtype")
                .to_owned()
        })
        .collect();
    assert_eq!(subtypes, ["initialize", "get_usage"]);
}

/// In a project's folder, `claude` would run the `apiKeyHelper` of the project's settings.
#[tokio::test]
async fn the_usage_request_runs_claude_in_the_agents_empty_folder() {
    let dir = tempfile::tempdir().expect("tempdir");
    let empty = tempfile::tempdir().expect("tempdir");
    let empty_folder = empty.path().canonicalize().expect("a real path");
    let on_usage = format!("pwd -P > '{}/folder'; exit", dir.path().display());
    let binary = scripted_claude(dir.path(), "claude", &on_usage);

    let sent = UsageRequest::new(binary, None).send(&empty_folder).await;

    assert!(
        matches!(sent, Err(UsageRequestError::Unanswered)),
        "{sent:?}"
    );
    let folder = std::fs::read_to_string(dir.path().join("folder")).expect("recorded");
    assert_eq!(Path::new(folder.trim_end()), empty_folder);
}

/// Waits up to 10 s for the fake `claude` in `dir` to have received `count` usage requests.
async fn wait_for_usage_requests(dir: &Path, count: usize) {
    for _ in 0..200 {
        if usage_request_count(dir) >= count {
            return;
        }
        // test-wait: poll the fake command's request count for at most 200 attempts.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "the fake claude received {} usage requests, not {count}",
        usage_request_count(dir)
    );
}

/// How many usage requests the fake `claude` in `dir` got.
fn usage_request_count(dir: &Path) -> usize {
    std::fs::read_to_string(dir.join("input"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("get_usage"))
        .count()
}

#[tokio::test]
async fn a_fresh_cache_starts_nothing() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = home.path().join(".claude.json");
    std::fs::write(&cache, global_config(&cached_usage(FRESH_MS, 10))).expect("writes");
    let binary = fake_claude(home.path(), &cache, "{}");
    let usage = UsageRequest::new(binary, None);
    let mut running = Running::start(cache, usage, Vec::new());

    running.next().await;
    assert!(running.is_quiet().await);
    running.stop().await;

    assert!(!home.path().join("args").exists());
}

#[tokio::test]
async fn without_a_usage_request_a_stale_cache_is_still_read() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = home.path().join(".claude.json");
    std::fs::write(&cache, global_config(&cached_usage(1_000, 10))).expect("writes");
    let mut running = Running::start(cache.clone(), None, Vec::new());
    assert_eq!(
        &*running.next().await.body,
        cached_usage(1_000, 10).as_bytes()
    );

    // Refreshed by a Claude Code process of the person's own.
    std::fs::write(&cache, global_config(&cached_usage(2_000, 20))).expect("writes");
    assert_eq!(
        &*running.next().await.body,
        cached_usage(2_000, 20).as_bytes()
    );
    running.stop().await;
}

#[tokio::test]
async fn a_cache_the_request_leaves_stale_is_requested_once_per_request_interval() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = home.path().join(".claude.json");
    let stale = global_config(&cached_usage(STALE_MS, 10));
    std::fs::write(&cache, &stale).expect("writes");
    let binary = fake_claude(home.path(), &cache, &stale);
    let usage = UsageRequest::new(binary, None);
    let mut running = Running::start(cache, usage, Vec::new());

    running.next().await;
    wait_for_usage_requests(home.path(), 1).await;
    // Ten more reads, all of a stale cache, within one request interval.
    assert!(running.is_quiet().await);
    running.stop().await;

    assert_eq!(usage_request_count(home.path()), 1);
}

#[tokio::test]
async fn requests_are_a_read_interval_apart_whatever_the_request_interval() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = home.path().join(".claude.json");
    let stale = global_config(&cached_usage(STALE_MS, 10));
    std::fs::write(&cache, &stale).expect("writes");
    let binary = fake_claude(home.path(), &cache, &stale);
    let usage = UsageRequest {
        every: Duration::from_millis(1),
        ..UsageRequest::new(binary, None)
    };
    let mut running =
        Running::start_reading_every(cache, usage, Vec::new(), Duration::from_secs(60));

    running.next().await;
    wait_for_usage_requests(home.path(), 1).await;
    assert!(running.is_quiet().await);
    running.stop().await;

    assert_eq!(usage_request_count(home.path()), 1);
}

#[tokio::test]
async fn a_failed_request_leaves_the_source_reading() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = home.path().join(".claude.json");
    std::fs::write(&cache, global_config(&cached_usage(STALE_MS, 10))).expect("writes");
    let usage = UsageRequest::new(home.path().join("absent"), None);
    let mut running = Running::start(cache.clone(), usage, Vec::new());
    running.next().await;

    std::fs::write(&cache, global_config(&cached_usage(FRESH_MS, 20))).expect("writes");
    assert_eq!(
        &*running.next().await.body,
        cached_usage(FRESH_MS, 20).as_bytes()
    );
    running.stop().await;
}

#[tokio::test(start_paused = true)]
async fn the_request_is_due_only_for_a_cache_over_10_minutes_old_every_5_minutes() {
    let minutes_ago = |minutes: u64| now_unix_ms() - minutes * 60 * 1000;
    let usage = UsageRequest::new(PathBuf::from("claude"), None);
    let requested = now();
    tokio::time::advance(Duration::from_secs(4 * 60 + 59)).await;
    let cases = [
        ("9 minutes old", minutes_ago(9), None, false),
        ("11 minutes old", minutes_ago(11), None, true),
        ("requested just now", STALE_MS, Some(now()), false),
        ("requested 4 min 59 s ago", STALE_MS, Some(requested), false),
    ];
    for (case, fetched_at_ms, last_request, is_due) in cases {
        assert_eq!(
            usage.is_due(LastFetch::AtMs(fetched_at_ms), last_request),
            is_due,
            "{case}"
        );
    }

    tokio::time::advance(Duration::from_secs(2)).await;
    assert!(
        usage.is_due(LastFetch::AtMs(STALE_MS), Some(requested)),
        "requested 5 min 1 s ago"
    );
}

#[tokio::test]
async fn a_read_without_a_usage_cache_starts_nothing() {
    // A cursor resumed from a stale sample, as after a restart once the login logged out.
    let resumed = || {
        vec![AgentCursor::Database(DatabaseCursor {
            stream: quota_stream(),
            partition: None,
            watermark: STALE_MS.to_string().into(),
        })]
    };
    for (case, file, resume) in [
        ("no .claude.json", None, Vec::new()),
        (
            "no cache key",
            Some(r#"{"numStartups":1,"projects":{}}"#),
            Vec::new(),
        ),
        (
            "mid-rewrite",
            Some("{\"cachedUsageUtilization\":"),
            Vec::new(),
        ),
        ("no .claude.json, resumed", None, resumed()),
        (
            "no cache key, resumed",
            Some(r#"{"numStartups":1,"projects":{}}"#),
            resumed(),
        ),
        (
            "mid-rewrite, resumed",
            Some("{\"cachedUsageUtilization\":"),
            resumed(),
        ),
    ] {
        let home = tempfile::tempdir().expect("tempdir");
        let cache = home.path().join(".claude.json");
        if let Some(file) = file {
            std::fs::write(&cache, file).expect("writes");
        }
        let binary = fake_claude(
            home.path(),
            &cache,
            &global_config(&cached_usage(FRESH_MS, 55)),
        );
        let mut running = Running::start(cache, UsageRequest::new(binary, None), resume);

        assert!(running.is_quiet().await, "{case}");
        running.stop().await;

        assert!(!home.path().join("args").exists(), "{case}");
    }
}

/// `.claude.json` of a login that never fetched its usage, as one that has only run
/// `claude --print`.
const UNCACHED_LOGIN: &str =
    r#"{"numStartups":1,"oauthAccount":{"emailAddress":"person@example.com"},"projects":{}}"#;

#[tokio::test]
async fn a_login_that_never_fetched_its_usage_is_asked_for_it() {
    let home = tempfile::tempdir().expect("tempdir");
    let cache = home.path().join(".claude.json");
    std::fs::write(&cache, UNCACHED_LOGIN).expect("writes");
    let fetched = cached_usage(FRESH_MS, 55);
    let binary = fake_claude(home.path(), &cache, &global_config(&fetched));
    let mut running = Running::start(cache, UsageRequest::new(binary, None), Vec::new());

    let sample = running.next().await;
    assert_eq!(&*sample.body, fetched.as_bytes());
    assert!(running.is_quiet().await);
    running.stop().await;

    assert_eq!(usage_request_count(home.path()), 1);
}

#[tokio::test]
async fn a_login_whose_answer_leaves_no_cache_is_asked_once() {
    let refusal = r#"printf '%s\n' '{"type":"control_response","response":{"subtype":"error","request_id":"scry-usage","error":"no plan"}}'"#;
    for case in ["answered", "refused"] {
        let home = tempfile::tempdir().expect("tempdir");
        let cache = home.path().join(".claude.json");
        std::fs::write(&cache, UNCACHED_LOGIN).expect("writes");
        let binary = match case {
            "refused" => scripted_claude(home.path(), "claude", refusal),
            _ => fake_claude(home.path(), &cache, UNCACHED_LOGIN),
        };
        let usage = UsageRequest {
            every: Duration::from_millis(1),
            ..UsageRequest::new(binary, None)
        };
        let mut running = Running::start(cache, usage, Vec::new());

        wait_for_usage_requests(home.path(), 1).await;
        // Ten more reads, each past the request interval.
        assert!(running.is_quiet().await, "{case}");
        running.stop().await;

        assert_eq!(usage_request_count(home.path()), 1, "{case}");
    }
}

#[tokio::test]
async fn a_cache_gone_after_a_request_starts_no_more() {
    for (case, left) in [
        ("logged out", r#"{"numStartups":1,"projects":{}}"#),
        ("mid-rewrite", "{\"cachedUsageUtilization\":"),
    ] {
        let home = tempfile::tempdir().expect("tempdir");
        let cache = home.path().join(".claude.json");
        std::fs::write(&cache, global_config(&cached_usage(STALE_MS, 10))).expect("writes");
        let usage = UsageRequest {
            every: Duration::from_millis(1),
            ..UsageRequest::new(fake_claude(home.path(), &cache, left), None)
        };
        let mut running = Running::start(cache, usage, Vec::new());

        running.next().await;
        wait_for_usage_requests(home.path(), 1).await;
        // Ten more reads, none of which finds a cache.
        assert!(running.is_quiet().await, "{case}");
        running.stop().await;

        assert_eq!(usage_request_count(home.path()), 1, "{case}");
    }
}

#[tokio::test]
async fn a_claude_that_cannot_start_is_not_tried_again() {
    for (case, is_present) in [("missing", false), ("not executable", true)] {
        let home = tempfile::tempdir().expect("tempdir");
        let cache = home.path().join(".claude.json");
        std::fs::write(&cache, global_config(&cached_usage(STALE_MS, 10))).expect("writes");
        let binary = home.path().join("claude");
        if is_present {
            std::fs::write(&binary, "#!/bin/sh\n").expect("writes");
        }
        let usage = UsageRequest {
            every: Duration::from_millis(1),
            ..UsageRequest::new(binary, None)
        };
        let mut running = Running::start(cache.clone(), usage, Vec::new());
        running.next().await;
        // A sample written after the first is emitted only once the first request has failed.
        std::fs::write(&cache, global_config(&cached_usage(STALE_MS + 1, 10))).expect("writes");
        running.next().await;

        // `claude` becomes executable, and the cache stays stale for ten more reads.
        fake_claude(
            home.path(),
            &cache,
            &global_config(&cached_usage(FRESH_MS, 55)),
        );
        assert!(running.is_quiet().await, "{case}");
        running.stop().await;

        assert!(!home.path().join("args").exists(), "{case}");
    }
}

#[test]
fn only_a_claude_that_is_missing_or_not_executable_stops_the_requests() {
    let start = |kind: ErrorKind| UsageRequestError::Start {
        binary: PathBuf::from("claude"),
        source: std::io::Error::from(kind),
    };
    let cases = [
        // Which start errors last is `scry_pipeline::is_lasting_start_error`'s table.
        (start(ErrorKind::NotFound), true),
        (start(ErrorKind::ExecutableFileBusy), false),
        (UsageRequestError::Refused("rate limited".to_owned()), false),
        (UsageRequestError::Timeout, false),
        (UsageRequestError::Unanswered, false),
    ];
    for (error, stops) in cases {
        assert_eq!(error.lasts_until_restart(), stops, "{error:?}");
    }
}

/// Answers the usage request with an error whose reason is "rate limited".
const REFUSE: &str = r#"printf '%s\n' '{"type":"control_response","response":{"subtype":"error","request_id":"scry-usage","error":"rate limited"}}'"#;

#[tokio::test]
async fn a_failed_request_is_sent_again_after_the_request_interval() {
    // Refused, and ended without an answer.
    for on_usage in [REFUSE, "exit 0"] {
        let home = tempfile::tempdir().expect("tempdir");
        let cache = home.path().join(".claude.json");
        std::fs::write(&cache, global_config(&cached_usage(STALE_MS, 10))).expect("writes");
        let usage = UsageRequest {
            every: Duration::from_millis(1),
            ..UsageRequest::new(scripted_claude(home.path(), "claude", on_usage), None)
        };
        let mut running = Running::start(cache, usage, Vec::new());

        running.next().await;
        wait_for_usage_requests(home.path(), 2).await;
        running.stop().await;
    }
}

#[tokio::test]
async fn a_missing_silent_or_refusing_claude_fails_the_request_only() {
    let home = tempfile::tempdir().expect("tempdir");
    let missing = UsageRequest::new(home.path().join("absent"), None);
    assert!(matches!(
        missing.send(Path::new("/")).await,
        Err(UsageRequestError::Start { .. })
    ));
    let script = |name: &str, body: &str| {
        let path = home.path().join(name);
        write_executable(&path, &format!("#!/bin/sh\n{body}\n"));
        UsageRequest::new(path, None)
    };
    assert!(matches!(
        script("silent", "exit 0").send(Path::new("/")).await,
        Err(UsageRequestError::Unanswered | UsageRequestError::Exchange(_))
    ));
    let refusing = UsageRequest::new(scripted_claude(home.path(), "refusing", REFUSE), None);
    assert!(matches!(
        refusing.send(Path::new("/")).await,
        Err(UsageRequestError::Refused(reason)) if reason == "rate limited"
    ));
}

#[test]
fn only_the_usage_requests_answer_counts_and_an_error_carries_its_reason() {
    assert!(matches!(
        usage_answer(
            r#"{"type":"control_response","response":{"subtype":"success","request_id":"scry-usage","response":{}}}"#
        ),
        Some(Ok(()))
    ));
    assert!(matches!(
        usage_answer(
            r#"{"type":"control_response","response":{"subtype":"error","request_id":"scry-usage","error":"x"}}"#
        ),
        Some(Err(UsageRequestError::Refused(reason))) if reason == "x"
    ));
    for line in [
        r#"{"type":"control_response","response":{"subtype":"success","request_id":"scry-initialize"}}"#,
        // An answer of an unknown kind, or an error without its reason, isn't the answer.
        r#"{"type":"control_response","response":{"subtype":"pending","request_id":"scry-usage"}}"#,
        r#"{"type":"control_response","response":{"subtype":"error","request_id":"scry-usage"}}"#,
        r#"{"type":"system","subtype":"init"}"#,
        "not json",
    ] {
        assert!(usage_answer(line).is_none(), "{line}");
    }
}

#[test]
fn the_cache_parses_only_with_a_whole_number_fetch_time() {
    assert!(Login::parse(br#"{"cachedUsageUtilization":{"fetchedAtMs":12}}"#).is_some());
    for file in [
        &br#"{"cachedUsageUtilization":{"fetchedAtMs":"12"}}"#[..],
        br#"{"cachedUsageUtilization":{}}"#,
        br#"{"cachedUsageUtilization":null}"#,
        br#"{"other":1}"#,
        b"[]",
    ] {
        assert!(
            Login::parse(file).is_none(),
            "{}",
            String::from_utf8_lossy(file)
        );
    }
}
