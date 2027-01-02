//! The end-to-end test and the `scry up` / `scry down` smoke test, run with `just test-e2e`. Each
//! runs the real `scry up` as a worktree of its own (`<slug>-e2e`, `<slug>-smoke`), so it gets
//! dedicated databases in the dev stores, its own pinned contrib collector and its own ports, and
//! `scry down --delete-data` removes them all at the end.

use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{Read as _, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output};
use std::thread::sleep;
use std::time::{Duration, Instant};

use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::collector::logs::v1::logs_service_client::LogsServiceClient;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::logs::v1::{LogRecord, ResourceLogs, ScopeLogs};
use opentelemetry_proto::tonic::resource::v1::Resource;
use scry_harness_synthetic::{CallEvent, Generated, TokenSeries};
use scry_pipeline::envelope::UNKNOWN_OTLP_STREAM;
use scry_sanitizer::{HOST_SECRET, SecretFingerprint};
use scry_store::{DatabaseName, Target, WorktreeSlug};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

#[path = "e2e/histories.rs"]
mod histories;

/// One `scry up` running as a worktree of its own, with its config and synthetic folder in a
/// temporary directory. Dropping it runs `scry down --delete-data`, so a failed test leaves
/// nothing behind.
struct Site {
    slug: String,
    dir: TempDir,
    up: Option<Child>,
    authorization: OnceCell<String>,
}

impl Site {
    /// The site `<SCRY_WORKTREE>-<suffix>`, cleared of anything a failed run left.
    fn new(suffix: &str) -> Self {
        let worktree =
            std::env::var("SCRY_WORKTREE").expect("SCRY_WORKTREE is set by `just test-e2e`");
        // Named as every site of the worktree is, so `just worktree-prune` knows its owner.
        let slug = format!("{}-{suffix}", WorktreeSlug::site_prefix(&worktree));
        let dir = tempfile::tempdir().expect("tempdir");
        // Units settle, and sessions' call lines and days' slow thresholds are stored, two seconds
        // after their last row instead of minutes, by passes 200 ms apart; the agent ignores one
        // value.
        let ignored = SecretFingerprint::of(ignored_secret().as_bytes());
        fs::write(
            dir.path().join("config.toml"),
            format!(
                "[server]\nidle_seconds = 2\ncall_lines_idle_seconds = 2\nslow_thresholds_idle_seconds = 2\npoll_ms = 200\nsession_poll_ms = 200\n\
                 [agent]\nignored_secrets = [\"{ignored}\"]\n"
            ),
        )
        .expect("writes config.toml");
        fs::create_dir_all(dir.path().join("synthetic/sessions"))
            .expect("creates the sessions folder");
        let site = Self {
            slug,
            dir,
            up: None,
            authorization: OnceCell::new(),
        };
        site.delete_data();
        site
    }

    /// `scry <args>` as this site, without the variables that would point its harness sources
    /// at a real login.
    fn scry(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_scry"));
        command
            .args(args)
            .env("SCRY_WORKTREE", &self.slug)
            .env("SCRY_CONFIG", self.dir.path().join("config.toml"))
            .env("SCRY_SYNTHETIC_DIR", self.dir.path().join("synthetic"))
            .env("CLAUDE_CONFIG_DIR", self.dir.path().join("claude-code"))
            .env("CODEX_HOME", self.dir.path().join("codex"))
            .env("SCRY_GEMINI_HOME", self.dir.path().join("gemini"))
            .env("GROK_HOME", self.dir.path().join("grok"))
            .env("SCRY_CURSOR_HOME", self.dir.path().join("cursor"))
            .env("SCRY_T3CODE_DIR", self.dir.path().join("t3code"));
        command
    }

    fn sessions(&self) -> PathBuf {
        self.dir.path().join("synthetic/sessions")
    }

    /// The folder of this site that outlives its data.
    fn run_dir(&self) -> PathBuf {
        let state = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .unwrap_or_else(|| {
                PathBuf::from(std::env::var_os("HOME").expect("home")).join(".local/state")
            });
        state.join("scry/worktrees").join(&self.slug)
    }

    /// The `n`th of the site's ten ports, as `scry` derives them from the slug with FNV-1a
    /// (`worktree_port_base` in `src/config.rs`): the agent's OTLP/HTTP is 1, the collector's
    /// OTLP/gRPC 2, the API 5.
    fn port(&self, n: u16) -> u16 {
        // A copy, since the binary-only crate exports nothing to its tests;
        // `a_worktree_uses_the_dev_stores_and_derives_every_other_port` in `src/config.rs` pins
        // the hash and the layout it repeats.
        let hash = self.slug.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        20_000 + u16::try_from(hash % 1276).expect("below 1276") * 10 + n
    }

    /// Starts `scry up`, logging to `up.log`, and waits for the API to answer.
    fn start(&mut self) {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.path().join("up.log"))
            .expect("opens up.log");
        let up = self
            .scry(&["up"])
            .stdout(log.try_clone().expect("clones the log"))
            .stderr(log)
            .spawn()
            .expect("starts scry up");
        self.up = Some(up);
        self.wait_for("the API answers", || {
            http(self.port(5), "GET", "/api/v0/health", &[], "")
                .is_some_and(|(status, _)| status == 200)
        });
        // The HTTP listener can be healthy while the first count is still loading.
        self.wait_for("the first usage count is available", || {
            http(
                self.port(5),
                "GET",
                "/api/v0/usage/total?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z",
                &[("Authorization", self.authorization())],
                "",
            )
            .is_some_and(|(status, _)| status == 200)
        });
    }

    /// Kills `scry up` with SIGKILL, mid-stream, as a crash would.
    fn kill(&mut self) {
        let mut up = self.up.take().expect("scry up runs");
        up.kill().expect("kills scry up");
        up.wait().expect("reaps scry up");
    }

    /// Runs `scry down --delete-data`, then waits for `scry up` to end and returns its status.
    fn stop(&mut self) -> ExitStatus {
        self.delete_data();
        self.up
            .take()
            .expect("scry up runs")
            .wait()
            .expect("waits for scry up")
    }

    fn delete_data(&self) {
        let down = self
            .scry(&["down", "--delete-data", "--yes"])
            .output()
            .expect("runs scry down");
        assert!(down.status.success(), "scry down failed:\n{}", text(&down));
    }

    /// Polls `done` every half second for up to two minutes, failing with [`Self::report`].
    fn wait_for(&self, what: &str, done: impl FnMut() -> bool) {
        assert!(
            poll(done),
            "timed out waiting until {what}; {}",
            self.report()
        );
    }

    /// What a failed wait says of the site: each link queue entry left, oldest first, and `scry
    /// up`'s log, which names the units that failed to link.
    fn report(&self) -> String {
        let database =
            DatabaseName::for_target(&Target::Worktree(self.slug.parse().expect("a valid slug")));
        let queue = Command::new("docker")
            .args(["exec", "scry-dev-postgres-1", "psql", "-U", "scry", "-d"])
            .arg(database.as_str())
            .args([
                "-c",
                "SELECT linker, unit_kind, encode(unit, 'hex') AS unit, \
                    encode(session, 'hex') AS session, pass, ended, generation, \
                    now() - first_seen_at AS queued_for, now() - last_seen_at AS unchanged_for \
                 FROM link_queue ORDER BY first_seen_at, generation",
            ])
            .output()
            .expect("runs psql");
        let log = fs::read_to_string(self.dir.path().join("up.log")).unwrap_or_default();
        format!(
            "the link queue holds:\n{}scry up logged:\n{log}",
            text(&queue)
        )
    }

    /// The `Authorization` header that signs this site's requests in, with the key
    /// `scry open --key` prints.
    fn authorization(&self) -> &str {
        self.authorization.get_or_init(|| {
            let key = self.scry(&["open", "--key"]).output().expect("runs scry");
            assert!(key.status.success(), "{}", text(&key));
            let key = String::from_utf8(key.stdout).expect("text");
            format!("Bearer {}", key.trim())
        })
    }

    /// The API's answer to `GET path`, as JSON.
    fn api(&self, path: &str) -> Value {
        let headers = [("Authorization", self.authorization())];
        let (status, body) =
            http(self.port(5), "GET", path, &headers, "").expect("the API answers");
        assert_eq!(status, 200, "{path}: {body}");
        serde_json::from_str(&body).expect("the API answers JSON")
    }

    /// The `scry.tokens` totals over the generated day, per series, read page by page.
    fn tokens(&self, generated: &Generated) -> BTreeMap<TokenSeries, u64> {
        self.tokens_in(&day_range(generated))
    }

    fn tokens_in(&self, range: &str) -> BTreeMap<TokenSeries, u64> {
        let path = format!("/api/v0/metrics/scry.tokens?{range}&limit=1000");
        let mut pages = vec![self.api(&path)];
        let mut page_tokens = BTreeSet::new();
        while let Some(token) = pages
            .last()
            .and_then(|page| page["next_page_token"].as_str())
            .map(str::to_owned)
        {
            // A token that comes back would read its pages again, and again.
            assert!(
                !page_tokens.contains(&token),
                "the page token {token} repeats"
            );
            pages.push(self.api(&format!("{path}&page_token={token}")));
            page_tokens.insert(token);
        }
        let tokens_at = pages[0]["values"]
            .as_array()
            .expect("values")
            .iter()
            .position(|value| value["name"] == "tokens")
            .expect("a `tokens` value");
        let names = pages[0]["dimensions"].as_array().expect("dimension names");
        let position = |name: &str| {
            names
                .iter()
                .position(|named| named == name)
                .unwrap_or_else(|| panic!("scry.tokens has no dimension {name}"))
        };
        let [model_at, kind_at, harness_at, speed_at] =
            ["model", "kind", "harness", "speed"].map(position);
        let mut totals = BTreeMap::new();
        for series in pages
            .iter()
            .flat_map(|page| page["series"].as_array().expect("series"))
        {
            let dimension_values = series["dimensions"].as_array().expect("dimensions");
            // The API answers null for an unknown dimension, which the generator keys as "".
            let dimension_at = |at: usize| match &dimension_values[at] {
                Value::Null => String::new(),
                value => value.as_str().expect("a string or null").to_owned(),
            };
            let [point] = series["points"].as_array().expect("points").as_slice() else {
                panic!("one total per series: {series}");
            };
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "token totals are exact integers below 2^53"
            )]
            let total = point["values"][tokens_at].as_f64().expect("a number") as u64;
            // Series that differ only in the dimensions the generator doesn't vary fold into one.
            let key = TokenSeries {
                model: dimension_at(model_at),
                kind: dimension_at(kind_at),
                harness: dimension_at(harness_at),
                speed: dimension_at(speed_at),
            };
            *totals.entry(key).or_default() += total;
        }
        totals
    }

    /// Waits on the existing deadline, retaining both token maps for a failed comparison.
    fn wait_for_tokens(&self, range: &str, expected: &BTreeMap<TokenSeries, u64>) {
        let mut observed = BTreeMap::new();
        assert!(
            poll(|| {
                observed = self.tokens_in(range);
                &observed == expected
            }),
            "timed out waiting for fixture totals; expected: {expected:#?}; last observed: {observed:#?}; {}",
            self.report()
        );
    }

    /// Starts a real replay and observes that exact run finish, including a nonempty listing.
    fn replay(&self) {
        let (status, body) = http(
            self.port(7),
            "POST",
            "/api/v0/admin/replay",
            &[
                ("Authorization", self.authorization()),
                ("Content-Type", "application/json"),
            ],
            &serde_json::to_string(&scry_server::ReplayRequest::All {})
                .expect("the replay request serializes"),
        )
        .expect("the admin listener answers");
        assert_eq!(status, 202, "{body}");
        let started: Value = serde_json::from_str(&body).expect("a replay response");
        let id = started["id"].as_str().expect("the replay id");
        self.wait_for("the requested replay finishes", || {
            self.api("/api/v0/pipeline/replays?limit=1000")["items"]
                .as_array()
                .expect("replay runs")
                .iter()
                .any(|run| {
                    run["id"] == id
                        && !run["ended_at"].is_null()
                        && run["steps_total"].as_u64().is_some_and(|count| count > 0)
                        && run["steps_done"] == run["steps_total"]
                })
        });
    }

    /// Checks that the MCP tool's totals over a range are the ones `tokens` adds up to.
    fn assert_mcp_tokens(&self, from: &str, to: &str, tokens: &BTreeMap<TokenSeries, u64>) {
        let request = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": { "name": "get_costs", "arguments": { "from": from, "to": to } },
        });
        let (status, body) = http(
            self.port(5),
            "POST",
            "/mcp",
            &[
                ("Authorization", self.authorization()),
                ("Content-Type", "application/json"),
                ("Accept", "application/json, text/event-stream"),
            ],
            &request.to_string(),
        )
        .expect("MCP answers");
        assert_eq!(status, 200, "{body}");
        let answer: Value = serde_json::from_str(&body).expect("MCP answers JSON");
        assert!(answer.get("error").is_none(), "{answer}");
        assert_ne!(answer["result"]["isError"], true, "{answer}");
        let text = answer["result"]["content"][0]["text"].as_str();
        let costs: Value = serde_json::from_str(text.expect("a text")).expect("JSON");
        for (name, kinds) in [
            ("input", &["input_uncached"][..]),
            ("cache_read", &["cache_read"]),
            (
                "cache_write",
                &[
                    "cache_write_5m",
                    "cache_write_1h",
                    "cache_write_unspecified",
                ],
            ),
            ("output", &["output"]),
        ] {
            let total: u64 = tokens
                .iter()
                .filter(|(series, _)| kinds.contains(&series.kind.as_str()))
                .map(|(_, count)| count)
                .sum();
            assert_eq!(costs["total"]["tokens"][name], total, "MCP and API {name}");
        }
    }

    /// Sends `events` to the agent as the synthetic harness's OTLP/HTTP export.
    fn send(&self, events: &[CallEvent]) {
        self.export_logs(&scry_harness_synthetic::logs_request(events));
    }

    /// Exports the OTLP/JSON logs `request` to the agent over OTLP/HTTP.
    fn export_logs(&self, request: &Value) {
        let (status, body) = http(
            self.port(1),
            "POST",
            "/v1/logs",
            &[("Content-Type", "application/json")],
            &request.to_string(),
        )
        .expect("the agent answers");
        assert_eq!(status, 200, "{body}");
    }

    /// Runs `sql` with `params` in the site's ClickHouse database and returns the TSV rows.
    fn clickhouse(&self, sql: &str, params: &[(&str, &str)]) -> String {
        let database =
            DatabaseName::for_target(&Target::Worktree(self.slug.parse().expect("a valid slug")));
        let query = params
            .iter()
            .fold(String::new(), |mut query, (name, value)| {
                write!(query, "&param_{name}={}", percent_encoded(value))
                    .expect("writes to a String");
                query
            });
        let password = std::env::var("SCRY_CLICKHOUSE_PASSWORD").expect("set by `just test-e2e`");
        let port: u16 = std::env::var("SCRY_CLICKHOUSE_PORT")
            .expect("set by `just test-e2e`")
            .parse()
            .expect("a port");
        let (status, body) = http(
            port,
            "POST",
            &format!("/?database={}{query}", database.as_str()),
            &[
                ("X-ClickHouse-User", "scry"),
                ("X-ClickHouse-Key", &password),
            ],
            sql,
        )
        .expect("ClickHouse answers");
        assert_eq!(status, 200, "{sql}\n{body}");
        body
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        if let Some(mut up) = self.up.take() {
            let _ = self.scry(&["down", "--delete-data", "--yes"]).output();
            let _ = up.kill();
            let _ = up.wait();
        }
    }
}

/// Whether `done` holds within two minutes, polled every half second.
#[expect(
    clippy::disallowed_methods,
    reason = "the wait ends at a wall-clock deadline, however long `done` takes"
)]
fn poll(mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(120);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        // test-wait: poll readiness until the two-minute deadline.
        sleep(Duration::from_millis(500));
    }
    false
}

/// Whether the pipeline lag answer `lag` has no row left to normalize: none lags, and every
/// cursor's rows were read, since `lag_rows` sums only the cursors whose read succeeded.
fn is_caught_up(lag: &Value) -> bool {
    lag["lag_rows"] == 0
        && lag["cursors"]
            .as_array()
            .expect("cursors")
            .iter()
            .all(|cursor| cursor["rows_error"].is_null())
}

/// A metric read's range over the generated day, as its query string's `from` and `to`: RFC 3339
/// in UTC with a `Z`, which a query string carries unencoded, as it does a page token.
fn day_range(generated: &Generated) -> String {
    let rfc3339 = "%Y-%m-%dT%H:%M:%SZ";
    let day = &generated.day;
    format!(
        "from={}&to={}",
        day.start.format(rfc3339),
        day.end.format(rfc3339)
    )
}

/// Appends `lines` to `path`, each ended by a newline.
fn append(path: &Path, lines: &[String]) {
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("opens the transcript");
    for line in lines {
        writeln!(file, "{line}").expect("appends a line");
    }
}

/// The token every site's collector requires, from the dev stores' ClickHouse password.
fn collector_token() -> String {
    // A copy of `Secrets::collector_token` in `src/secrets.rs`, whose test
    // `the_collector_token_is_derived_from_clickhouses_password` pins the derivation it repeats.
    let password = std::env::var("SCRY_CLICKHOUSE_PASSWORD").expect("set by `just test-e2e`");
    Sha256::new()
        .chain_update(b"scry collector token\0")
        .chain_update(password)
        .finalize()
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").expect("writes to a String");
            hex
        })
}

/// A value the site's config ignores (`agent.ignored_secrets`), which rule `generic-api-key`
/// tags after `api_key = `; built at run time so no secret-shaped literal sits in the source.
fn ignored_secret() -> String {
    let alphabet = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    (0..24_usize)
        .map(|i| char::from(alphabet[(i * 7 + i * i * 3 + 5) % alphabet.len()]))
        .collect()
}

/// A plain HTTP/1.0 exchange on 127.0.0.1: the status and the body, or `None` when nothing
/// answers within ten seconds.
fn http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Option<(u16, String)> {
    let timeout = Some(Duration::from_secs(10));
    let mut stream =
        TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), Duration::from_secs(10))
            .ok()?;
    stream.set_read_timeout(timeout).ok()?;
    stream.set_write_timeout(timeout).ok()?;
    write!(stream, "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1\r\n").ok()?;
    for (name, value) in headers {
        write!(stream, "{name}: {value}\r\n").ok()?;
    }
    write!(stream, "Content-Length: {}\r\n\r\n{body}", body.len()).ok()?;
    let mut response = String::new();
    stream.read_to_string(&mut response).ok()?;
    let (head, body) = response.split_once("\r\n\r\n")?;
    let status = head.split(' ').nth(1)?.parse().ok()?;
    Some((status, body.to_owned()))
}

fn percent_encoded(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The fixture's own exclusive buckets, with no normalizer or metric SQL in the expectation.
fn add_tokens(
    totals: &mut BTreeMap<TokenSeries, u64>,
    harness: &str,
    model: &str,
    speed: &str,
    buckets: [Option<u64>; 5],
) {
    for (kind, count) in [
        "input_uncached",
        "cache_read",
        "cache_write_5m",
        "cache_write_1h",
        "output",
    ]
    .into_iter()
    .zip(buckets)
    {
        if let Some(count) = count {
            *totals
                .entry(TokenSeries {
                    model: model.to_owned(),
                    kind: kind.to_owned(),
                    harness: harness.to_owned(),
                    speed: speed.to_owned(),
                })
                .or_default() += count;
        }
    }
}

fn fixture_totals(
    claude: &scry_harness_claude_code::fixture::Fixture,
    codex: &scry_harness_codex::Fixture,
    telemetry: Telemetry,
) -> BTreeMap<TokenSeries, u64> {
    let mut totals = BTreeMap::new();
    let mut counted = BTreeSet::new();
    for transcript in claude.transcripts() {
        for line in &transcript.lines {
            let line: Value = serde_json::from_str(line).expect("a generated transcript line");
            let message = &line["message"];
            let Some(request) = line["requestId"].as_str() else {
                continue;
            };
            if message["stop_reason"].is_null() || !counted.insert(request.to_owned()) {
                continue;
            }
            let usage = &message["usage"];
            // Iterations replace top-level usage, including their own model and cache facts.
            let entries = usage["iterations"]
                .as_array()
                .filter(|entries| !entries.is_empty())
                .map_or(std::slice::from_ref(usage), Vec::as_slice);
            for entry in entries {
                let count = |name: &str| entry[name].as_u64();
                let model = entry["model"]
                    .as_str()
                    .or_else(|| message["model"].as_str())
                    .expect("a fixture model");
                let cache = &entry["cache_creation"];
                let five_minutes = cache["ephemeral_5m_input_tokens"]
                    .as_u64()
                    .or_else(|| count("cache_creation_input_tokens"));
                add_tokens(
                    &mut totals,
                    "claude-code",
                    model,
                    usage["speed"].as_str().unwrap_or(""),
                    [
                        count("input_tokens"),
                        count("cache_read_input_tokens"),
                        five_minutes,
                        cache["ephemeral_1h_input_tokens"].as_u64(),
                        count("output_tokens"),
                    ],
                );
            }
        }
    }
    let otel_speeds = match telemetry {
        Telemetry::Enabled => codex_fixture_speeds(codex),
        Telemetry::Disabled => BTreeMap::new(),
    };
    // `calls` exposes the join-check calls alone; the rollout also has three compaction cases.
    for rollout in codex.rollouts.values() {
        let header: Value = serde_json::from_str(rollout.lines().next().expect("a session header"))
            .expect("a generated header");
        let thread = header["payload"]["id"].as_str().expect("a thread id");
        let mut speed = "";
        for line in rollout.lines() {
            let line: Value = serde_json::from_str(line).expect("a generated rollout line");
            if line["payload"]["type"] == "thread_settings_applied" {
                speed = match line["payload"]["thread_settings"]["service_tier"].as_str() {
                    Some("priority") => "fast",
                    Some("default" | "flex") => "standard",
                    None => "",
                    other => panic!("unexpected generated tier {other:?}"),
                };
            }
            if line["type"] != "token_usage_record" {
                continue;
            }
            let usage = &line["payload"]["usage"];
            let count = |name: &str| usage[name].as_u64().expect("a fixture token count");
            let input = count("input_tokens");
            let read = count("cached_input_tokens");
            let write = count("cache_write_input_tokens");
            let at = line["timestamp"].as_str().expect("a call timestamp");
            add_tokens(
                &mut totals,
                "codex",
                "gpt-test",
                otel_speeds.get(&(thread, at)).copied().unwrap_or(speed),
                [
                    Some(input - read - write),
                    Some(read),
                    Some(write),
                    None,
                    Some(count("output_tokens")),
                ],
            );
        }
    }
    totals
}

fn codex_fixture_logs(
    codex: &scry_harness_codex::Fixture,
) -> impl Iterator<Item = BTreeMap<&str, &Value>> {
    codex.logs["resourceLogs"]
        .as_array()
        .expect("resources")
        .iter()
        .flat_map(|resource| resource["scopeLogs"].as_array().expect("scopes"))
        .flat_map(|scope| scope["logRecords"].as_array().expect("logs"))
        .map(|log| {
            log["attributes"]
                .as_array()
                .expect("attributes")
                .iter()
                .map(|attribute| {
                    (
                        attribute["key"].as_str().expect("an attribute key"),
                        &attribute["value"],
                    )
                })
                .collect()
        })
}

fn codex_fixture_speeds(codex: &scry_harness_codex::Fixture) -> BTreeMap<(&str, &str), &str> {
    let mut speeds = BTreeMap::new();
    for attributes in codex_fixture_logs(codex) {
        let text = |name| {
            attributes
                .get(name)
                .and_then(|value| value["stringValue"].as_str())
        };
        if text("event.kind") != Some("response.completed") {
            continue;
        }
        let speed = match text("service_tier") {
            Some("priority") => "fast",
            None | Some("default" | "flex") => "standard",
            other => panic!("unexpected generated tier {other:?}"),
        };
        // This generator stamps each call and its OTel event with the same thread and time.
        let key = (
            text("conversation.id").expect("a thread id"),
            text("event.timestamp").expect("an event timestamp"),
        );
        assert!(speeds.insert(key, speed).is_none(), "unique fixture events");
    }
    speeds
}

#[derive(Clone, Copy)]
enum Telemetry {
    Enabled,
    Disabled,
}

// A cursor whose rows couldn't be read adds nothing to `lag_rows`, so it keeps the pipeline lagging.
#[test]
fn the_pipeline_is_caught_up_only_once_every_cursor_was_read_and_none_lags() {
    let read = |rows: u64| json!({"rows": rows, "rows_error": null});
    let unread = json!({"rows": null, "rows_error": "cannot read the rows"});
    let cases = [
        (json!({"lag_rows": 0, "cursors": []}), true),
        (json!({"lag_rows": 0, "cursors": [read(0), read(0)]}), true),
        (json!({"lag_rows": 3, "cursors": [read(0), read(3)]}), false),
        (json!({"lag_rows": 0, "cursors": [read(0), unread]}), false),
    ];
    for (lag, expected) in cases {
        assert_eq!(is_caught_up(&lag), expected, "{lag}");
    }
}

#[test]
fn fixture_totals_follow_serialized_iterations_rather_than_call_metadata() {
    let mut claude = scry_harness_claude_code::fixture::Fixture::new();
    let native = claude.totals();
    // Only the serialized transcripts are sent; changing their summary must not change totals.
    for call in &mut claude.calls {
        call.tokens = scry_schema::TokenBuckets::default();
    }
    let home = tempfile::tempdir().expect("fixture home");
    let codex = scry_harness_codex::Fixture::new(home.path().to_owned());
    let totals = fixture_totals(&claude, &codex, Telemetry::Enabled);
    for (kind, count) in [
        ("input_uncached", native.input_uncached),
        ("cache_read", native.cache_read),
        ("cache_write_5m", native.cache_write_5m),
        ("cache_write_1h", native.cache_write_1h),
        ("output", native.output),
    ] {
        let key = TokenSeries {
            model: "claude-opus-5-5".to_owned(),
            kind: kind.to_owned(),
            harness: "claude-code".to_owned(),
            speed: "standard".to_owned(),
        };
        assert_eq!(totals.get(&key).copied(), count, "{kind}");
    }
}

#[test]
fn fixture_totals_follow_codex_completed_event_tiers_when_telemetry_is_sent() {
    let claude = scry_harness_claude_code::fixture::Fixture::new();
    let home = tempfile::tempdir().expect("fixture home");
    let mut codex = scry_harness_codex::Fixture::new(home.path().to_owned());
    let actual: BTreeMap<_, _> = fixture_totals(&claude, &codex, Telemetry::Enabled)
        .into_iter()
        .filter(|(key, _)| key.harness == "codex")
        .collect();
    let rollout_calls: BTreeSet<_> = codex
        .rollouts
        .values()
        .flat_map(|rollout| rollout.lines())
        .map(|line| serde_json::from_str::<Value>(line).expect("a generated rollout line"))
        .filter(|line| line["type"] == "token_usage_record")
        .map(|line| {
            (
                line["payload"]["thread_id"]
                    .as_str()
                    .expect("a thread id")
                    .to_owned(),
                line["timestamp"]
                    .as_str()
                    .expect("a call timestamp")
                    .to_owned(),
            )
        })
        .collect();
    let mut expected = BTreeMap::new();
    for attributes in codex_fixture_logs(&codex) {
        let text = |name| {
            attributes
                .get(name)
                .and_then(|value| value["stringValue"].as_str())
        };
        if text("event.kind") != Some("response.completed") {
            continue;
        }
        let key = (
            text("conversation.id").expect("a thread id").to_owned(),
            text("event.timestamp")
                .expect("an event timestamp")
                .to_owned(),
        );
        // Warm-ups have no serialized rollout call; token values do not identify them.
        if !rollout_calls.contains(&key) {
            continue;
        }
        let count = |name| {
            attributes[name]["intValue"]
                .as_str()
                .expect("a fixture count")
                .parse::<u64>()
                .expect("a token count")
        };
        let input = count("input_token_count");
        let output = count("output_token_count");
        let read = count("cached_token_count");
        let write = count("cache_write_token_count");
        let speed = match text("service_tier") {
            Some("priority") => "fast",
            None => "standard",
            other => panic!("unexpected generated tier {other:?}"),
        };
        add_tokens(
            &mut expected,
            "codex",
            text("model").expect("a model"),
            speed,
            [
                Some(input - read - write),
                Some(read),
                Some(write),
                None,
                Some(output),
            ],
        );
    }
    assert!(!expected.is_empty());
    assert_eq!(actual, expected);
    let without_telemetry = fixture_totals(&claude, &codex, Telemetry::Disabled);
    assert!(
        without_telemetry
            .keys()
            .any(|key| key.harness == "codex" && key.speed.is_empty())
    );
    codex.logs["resourceLogs"] = json!([]);
    assert_eq!(
        fixture_totals(&claude, &codex, Telemetry::Enabled),
        without_telemetry
    );
}

fn export_harness_fixtures(
    site: &Site,
    claude: &scry_harness_claude_code::fixture::Fixture,
    codex: &scry_harness_codex::Fixture,
    telemetry: Telemetry,
) {
    if matches!(telemetry, Telemetry::Disabled) {
        return;
    }
    site.export_logs(&claude.otlp_logs);
    site.export_logs(&codex.logs);
    export_codex_traces(site, codex);
    export_harness_hooks(site, claude, codex);
}

fn export_codex_traces(site: &Site, codex: &scry_harness_codex::Fixture) {
    let (status, body) = http(
        site.port(1),
        "POST",
        "/v1/traces",
        &[("Content-Type", "application/json")],
        &codex.traces.to_string(),
    )
    .expect("the agent accepts traces");
    assert_eq!(status, 200, "{body}");
}

fn export_harness_hooks(
    site: &Site,
    claude: &scry_harness_claude_code::fixture::Fixture,
    codex: &scry_harness_codex::Fixture,
) {
    export_fixture_hooks(
        site,
        "claude-code",
        1_793_638_800_000_000_000,
        claude.hooks.iter().map(|hook| hook.body.as_str()),
    );
    export_fixture_hooks(
        site,
        "codex",
        946_684_800_000_000_000,
        codex.hooks.iter().map(String::as_str),
    );
}

fn export_fixture_hooks<'a>(
    site: &Site,
    harness: &str,
    start_ns: u64,
    hooks: impl Iterator<Item = &'a str>,
) {
    for (index, body) in hooks.enumerate() {
        let id = format!("fixture-{harness}-{index}");
        // A resend keeps the fixture's original receive time, as a spooled hook does.
        let received_at =
            (start_ns + u64::try_from(index).expect("a small index") * 1_000_000_000).to_string();
        let (status, answer) = http(
            site.port(6),
            "POST",
            &format!("/v1/hooks/{harness}"),
            &[("scry-hook-id", &id), ("scry-received-at", &received_at)],
            body,
        )
        .expect("the hook receiver answers");
        assert_eq!(status, 202, "{answer}");
    }
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]
fn assert_fixture_surfaces(
    site: &Site,
    codex: &scry_harness_codex::Fixture,
    expected: &BTreeMap<TokenSeries, u64>,
    range: &str,
) {
    for harness in ["claude-code", "codex"] {
        let sum = |kind: &str| {
            expected
                .iter()
                .filter(|(key, _)| key.harness == harness && key.kind == kind)
                .map(|(_, count)| *count)
                .sum::<u64>()
        };
        let expected = format!(
            "{}\t{}\t{}\t{}\n",
            sum("input_uncached"),
            sum("cache_read"),
            sum("cache_write_5m") + sum("cache_write_1h"),
            sum("output")
        );
        assert_eq!(site.clickhouse(
            "SELECT sum(check_input_uncached), sum(check_cache_read), \
             sum(ifNull(check_cache_write_5m, 0) + ifNull(check_cache_write_1h, 0)), sum(check_output) \
             FROM core_llm_call_otel WHERE stream = {stream:String}",
            &[("stream", &format!("{harness}.otel"))],
        ), expected, "{harness} OTel buckets agree with owning transcripts");
    }
    assert_eq!(
        site.clickhouse(
            "SELECT count() > 0 FROM core_session_end WHERE stream = 'claude-code.hook'",
            &[],
        ),
        "1\n",
        "hook-owned session ends are stored"
    );
    assert_eq!(
        site.clickhouse("SELECT count() > 0 FROM core_codex_llm_call_span", &[]),
        "1\n",
        "Codex trace facets are stored"
    );
    // Linking settles eventually: no row lags, no unit waits, and no row is unlinked, at once. The
    // unlinked rows are read last, so they count every row the settled reads saw normalized.
    let unlinked_rows = format!("/api/v0/metrics/pipeline.unlinked_rows?{range}");
    let (mut lag, mut links, mut unlinked) = (Value::Null, Value::Null, Value::Null);
    assert!(
        poll(|| {
            lag = site.api("/api/v0/pipeline/lag");
            links = site.api("/api/v0/pipeline/links");
            unlinked = site.api(&unlinked_rows);
            is_caught_up(&lag) && links["units_queued"] == 0 && unlinked["series"] == json!([])
        }),
        "fixture links unsettled: lag {lag}, links {links}, unlinked {unlinked}; {}",
        site.report()
    );
    // Every try's usage span links to its own call, in each unit's current links
    // (`current_links_sql`'s newest-batch rule).
    let stored: BTreeSet<(String, String, String)> = site
        .clickhouse(
            "SELECT DISTINCT span.trace_id, span.span_id, call.request_id \
             FROM core_link AS link \
             INNER JOIN core_codex_llm_call_span AS span ON span.event_id = link.child_event_id \
             INNER JOIN core_llm_call AS call \
                ON call.event_id = assumeNotNull(link.parent_event_id) \
             WHERE link.kind = 'span_of' AND span.kind = 'handle_responses_usage' \
             AND (link.linker, link.unit, link.linker_version, link.generation, \
                link._block_number) IN (\
                SELECT linker, unit, newest.1, newest.2, newest.3 FROM (\
                SELECT linker, unit, max((linker_version, generation, _block_number)) AS newest \
                FROM core_link WHERE kind = 'batch' GROUP BY linker, unit))",
            &[],
        )
        .lines()
        .map(|line| {
            let mut fields = line.split('\t').map(str::to_owned);
            let mut field = || fields.next().expect("three columns");
            (field(), field(), field())
        })
        .collect();
    let truth: BTreeSet<(String, String, String)> = codex
        .usage_span_calls
        .iter()
        .map(|((trace, span), call)| (trace.to_string(), span.to_string(), call.to_string()))
        .collect();
    assert_eq!(stored, truth, "each Codex try's spans link to its own call");
    assert_eq!(
        site.clickhouse(
            "SELECT relation, root_session_id = session_id, root_session_id = parent_session_id, \
             count() FROM core_session_fact FINAL \
             WHERE harness = 'claude-code' AND relation IS NOT NULL GROUP BY ALL ORDER BY relation",
            &[],
        ),
        "fork\t1\t0\t1\nsubagent\t0\t1\t1\n",
        "the fixture's subagent belongs to the main session, and its fork roots a tree of its own"
    );
}

const AGY_SESSION: &str = "00000000-0000-4000-8000-000000000042";

fn write_antigravity_metadata(root: &Path) {
    let index = rusqlite::Connection::open(root.join("conversation_summaries.db"))
        .expect("summary database");
    index.execute_batch(
        "CREATE TABLE conversation_summaries (conversation_id TEXT, last_modified_time TEXT, title TEXT, workspace_uris TEXT);"
    ).expect("summary schema");
    index.execute(
        "INSERT INTO conversation_summaries VALUES (?1, '2026-12-09 00:00:09.000000000+00:00', 'Read sample', '[\"file:///work/demo\"]')",
        [AGY_SESSION],
    ).expect("summary");
    let dir = root.join("conversations");
    fs::create_dir_all(&dir).expect("conversation directory");
    let db = rusqlite::Connection::open(dir.join(format!("{AGY_SESSION}.db")))
        .expect("conversation database");
    db.execute_batch(
        "CREATE TABLE trajectory_meta (cascade_id TEXT);
         CREATE TABLE steps (idx INTEGER, step_type INTEGER, status INTEGER, metadata BLOB);
         CREATE TABLE gen_metadata (idx INTEGER, data BLOB);",
    )
    .expect("conversation schema");
    db.execute("INSERT INTO trajectory_meta VALUES (?1)", [AGY_SESSION])
        .expect("identity");
    // Synthetic agy 1.6.1: step 1 ran from .050 to .700; its generator
    // names steps [1,2,3], reports a first token at 120 ms and a priced response.
    // An earlier partial measurement must not double usage. Step 4 has an old
    // execution with the wrong creation second and must stay untimed.
    db.execute_batch(
        "INSERT INTO steps VALUES (1, 15, 3, X'0a0b0880b4e2d8061080e1eb173a0c0880b4e2d8061080cee4cd024a041828480c620474657374');
         INSERT INTO steps SELECT 4, step_type, status, metadata FROM steps WHERE idx = 1;
         INSERT INTO gen_metadata VALUES (0, X'12030102032204746573740a00'),
            (1, X'12030102032204746573740a1d5a07080010809c9c399a011167656d696e692d342d687964726f67656e'),
            (2, X'1201042204746573740a1d5a07080010809c9c399a011167656d696e692d342d687964726f67656e');"
    ).expect("planner and generation");
}

#[test]
#[ignore = "needs the services"]
fn antigravity_keeps_one_copy_of_each_step_across_replay() {
    let mut site = Site::new("agy");
    let root = site.dir.path().join("gemini/antigravity-cli");
    let logs = root
        .join("brain")
        .join(AGY_SESSION)
        .join(".system_generated/logs");
    // Exercise the response price on a day when Hydrogen was available.
    let transcript = include_str!("../../harnesses/antigravity/tests/fixtures/agy-1.5.30.jsonl")
        .replace("2026-01-01", "2026-12-09");
    fs::create_dir_all(logs.join("chunks/transcript_full")).expect("creates transcript folder");
    write_antigravity_metadata(&root);
    for path in [
        "transcript_full.jsonl",
        "transcript.jsonl",
        "chunks/transcript_full/00000000.jsonl",
    ] {
        fs::write(logs.join(path), &transcript).expect("writes transcript");
    }
    let partial = site
        .dir
        .path()
        .join("gemini/antigravity-cli/brain/partial/.system_generated/logs");
    fs::create_dir_all(&partial).expect("creates a second conversation");
    let recovered = concat!(
        "broken\n",
        r#"{"step_index":1,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","created_at":"2026-12-09T00:00:01Z","content":"Recovered"}"#,
        "\n",
    );
    fs::write(partial.join("transcript_full.jsonl"), recovered).expect("writes partial transcript");
    site.start();
    let range = "from=2026-12-09T00:00:00Z&to=2026-12-10T00:00:00Z";
    let expected = [
        ("gemini-4-hydrogen", "input_uncached", 130),
        ("gemini-4-hydrogen", "cache_read", 0),
        ("gemini-4-hydrogen", "output", 40),
        ("gemini-test", "input_uncached", 25),
        ("gemini-test", "cache_read", 110),
        ("gemini-test", "output", 10),
    ]
    .map(|(model, kind, count)| {
        (
            TokenSeries {
                model: model.into(),
                kind: kind.into(),
                harness: "antigravity".into(),
                speed: String::new(),
            },
            count,
        )
    })
    .into();
    site.wait_for_tokens(range, &expected);
    let session_ids = "SELECT native_id FROM core_session \
        WHERE harness = 'antigravity' ORDER BY native_id";
    let sessions = || site.clickhouse(session_ids, &[]);
    let expected_sessions = format!("{AGY_SESSION}\npartial\n");
    site.wait_for("both Antigravity sessions land once", || {
        sessions() == expected_sessions
    });
    assert_eq!(
        site.clickhouse(
            "SELECT count() FROM raw_otel_logs WHERE stream = 'antigravity.transcript'",
            &[]
        ),
        format!(
            "{}\n",
            transcript.lines().count() + recovered.lines().count()
        )
    );
    let timed = || {
        site.clickhouse(
            "SELECT count(), uniqExact(llm_call_id), countIf(ttft_ms = 120 AND output_reasoning = 12) \
             FROM core_antigravity_generation",
            &[],
        )
    };
    site.wait_for("two revisions and a stale execution land once", || {
        timed() == "3\t2\t2\n"
    });
    site.replay();
    site.wait_for_tokens(range, &expected);
    assert_eq!(sessions(), expected_sessions);
    assert_eq!(timed(), "3\t2\t2\n");
    assert_eq!(
        site.clickhouse(
            "SELECT count(), uniqExact(turn_id), sum(input_uncached), sum(cache_read), sum(output) \
             FROM core_llm_call WHERE stream = 'antigravity.transcript'",
            &[]
        ),
        "3\t2\t155\t110\t50\n"
    );
    let tools = site.clickhouse(
        "SELECT count() FROM core_tool_call AS tool \
         INNER JOIN core_tool_call_end USING (tenant_id, event_id) \
         WHERE tool.stream = 'antigravity.transcript'",
        &[],
    );
    assert_eq!(tools, "2\n");
    assert_antigravity_tools(&site);
}

fn assert_antigravity_tools(site: &Site) {
    let id = site.clickhouse(
        "SELECT lower(hex(event_id)) FROM core_session \
         WHERE harness = 'antigravity' AND native_id != 'partial'",
        &[],
    );
    let path = format!("/api/v0/sessions/{}", id.trim());
    assert_antigravity_measurements(site, &path);
    site.wait_for("the replay publishes both tool steps", || {
        site.api(&format!("{path}/timeline"))["items"]
            .as_array()
            .is_some_and(|steps| {
                steps
                    .iter()
                    .filter(|step| step["detail"]["kind"] == "tool_call")
                    .count()
                    == 2
            })
    });
    let timeline = site.api(&format!("{path}/timeline"));
    let turns: Vec<_> = timeline["items"]
        .as_array()
        .expect("steps")
        .iter()
        .filter(|step| step["detail"]["kind"] == "turn")
        .collect();
    assert_eq!(turns.len(), 2);
    for turn in turns {
        assert_eq!(turn["status"], "unknown");
        assert_eq!(turn["end"], Value::Null);
    }

    // This range includes both executions but excludes their planner step.
    let calls =
        site.api("/api/v0/metrics/tools.calls?from=2026-12-09T00:00:01Z&to=2026-12-09T00:00:03Z");
    let tool_at = calls["dimensions"]
        .as_array()
        .expect("dimensions")
        .iter()
        .position(|name| name == "tool")
        .expect("tool dimension");
    let mut tools: Vec<_> = calls["series"]
        .as_array()
        .expect("series")
        .iter()
        .map(|series| series["dimensions"][tool_at].as_str().expect("tool name"))
        .collect();
    tools.sort_unstable();
    assert_eq!(tools, ["read_file", "run_command"]);

    let messages = site.api(&format!("{path}/messages"));
    let blocks: Vec<_> = messages["items"]
        .as_array()
        .expect("messages")
        .iter()
        .flat_map(|message| {
            message["content"]["blocks"]
                .as_array()
                .expect("stored content")
        })
        .collect();
    for (name, start, end, failed) in [
        (
            "read_file",
            "2026-12-09T00:00:01Z",
            "2026-12-09T00:00:02Z",
            false,
        ),
        (
            "run_command",
            "2026-12-09T00:00:02Z",
            "2026-12-09T00:00:03Z",
            true,
        ),
    ] {
        let tool = timeline["items"]
            .as_array()
            .expect("steps")
            .iter()
            .find(|step| step["detail"]["name"] == name)
            .expect("tool step");
        assert_eq!(tool["start"], start);
        assert_eq!(tool["end"], end);
        let call = blocks
            .iter()
            .find(|block| block["type"] == "tool_use" && block["name"] == name)
            .expect("the planner message carries the call");
        assert_eq!(call["tool_call_id"], tool["id"]);
        let result = blocks
            .iter()
            .find(|block| block["type"] == "tool_result" && block["tool_call_id"] == tool["id"])
            .expect("the conversation links each result to its call");
        assert_eq!(result["is_error"], failed);
        assert_eq!(result["content"]["kind"], "stored");
        assert_eq!(result["content"]["row_id"], tool["id"]);
    }
}

fn assert_antigravity_measurements(site: &Site, path: &str) {
    site.wait_for(
        "session facts include only the explicit title and single workspace",
        || {
            let header = site.api(path);
            header["session"]["title"] == "Read sample" && header["session"]["cwd"] == "/work/demo"
        },
    );
    site.wait_for("the call and its timing agree", || {
        let timeline = site.api(&format!("{path}/timeline"));
        timeline["items"]
            .as_array()
            .expect("steps")
            .iter()
            .any(|step| {
                let detail = &step["detail"];
                detail["kind"] == "llm_call"
                    && detail["duration_ms"] == 650
                    && detail["ttft_ms"] == 120
                    && detail["requested_model"] == "gemini-test"
                    && detail["served_model"] == "gemini-4-hydrogen"
                    && detail["cost_estimated_nano_usd"]["unknown"] == 495_000
            })
    });
    let coverage = site.api("/api/v0/metrics/latency.coverage?from=2026-12-09T00:00:00Z&to=2026-12-10T00:00:00Z&group_by=harness&filter=harness:antigravity");
    let counts = coverage["series"][0]["points"][0]["values"]
        .as_array()
        .expect("coverage");
    assert_eq!(&counts[..3], &[json!(3.0), json!(1.0), json!(1.0)]);
}

#[test]
#[ignore = "needs the services"]
fn grok_build_replays_the_cli_and_sdk_without_counting_turn_totals_as_calls() {
    let mut site = Site::new("grok");
    let dir = site.dir.path().join("grok/sessions/%2Fwork%2Fsample/demo");
    fs::create_dir_all(&dir).expect("creates the CLI session");
    let updates = include_str!("../../harnesses/grok-build/tests/fixtures/updates.jsonl");
    for file in ["updates.jsonl", "chat_history.jsonl"] {
        fs::write(dir.join(file), updates).expect("writes the conversation");
    }
    let store = site
        .dir
        .path()
        .join("cursor/projects/example/sdk-agent-store/local");
    fs::create_dir_all(&store).expect("creates SDK store");
    rusqlite::Connection::open(store.join("index.db")).expect("creates index").execute_batch(
        r#"CREATE TABLE runs (run_id TEXT PRIMARY KEY, agent_id TEXT, turn_number INTEGER, status TEXT,
            model TEXT, usage_json TEXT, result TEXT, started_at TEXT, finished_at TEXT, cancelled_at TEXT, expired_at TEXT);
           INSERT INTO runs VALUES ('run-1', 'agent-a', 1, 'CANCELLED', 'other-model',
            '{"inputTokens":999,"outputTokens":44}', NULL, '2026-01-01T01:00:00Z', NULL, '2026-01-01T01:00:05Z', NULL);"#
    ).expect("writes SDK run");
    site.start();
    let calls = [(1, 100, 50, 20, 150), (2, 165, 60, 30, 700), (12, 10, 0, 5, 450)].map(
        |(sequence, input, cache, output, duration_ms)| {
            json!({
                "timeUnixNano": format!("{}000000000", 1_767_225_600 + sequence),
                "eventName": "grok_code.api_request",
                "attributes": [
                    {"key":"session.id","value":{"stringValue":"demo"}},
                    {"key":"event.sequence","value":{"intValue":sequence}},
                    {"key":"model","value":{"stringValue":"grok-test"}},
                    {"key":"turn_number","value":{"intValue":0}},
                    {"key":"input_tokens","value":{"intValue":input}},
                    {"key":"cache_read_tokens","value":{"intValue":cache}},
                    {"key":"cache_creation_tokens","value":{"intValue":if sequence == 1 { 5 } else { 0 }}},
                    {"key":"stop_reason","value":{"stringValue":"end_turn"}},
                    {"key":"output_tokens","value":{"intValue":output}},
                    {"key":"duration_ms","value":{"intValue":duration_ms}}
                ]
            })
        },
    );
    let export = json!({"resourceLogs":[{
        "resource":{"attributes":[{"key":"service.name","value":{"stringValue":"grok-cli"}}]},
        "scopeLogs":[{"scope":{"name":"ai.xai.grok_code"},"logRecords":calls}]
    }]});
    site.export_logs(&export);
    site.export_logs(&export);
    let range = "from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z";
    let expected = [
        ("input_uncached", 160),
        ("cache_read", 110),
        ("cache_write_unspecified", 5),
        ("output", 55),
    ]
    .map(|(kind, count)| {
        (
            TokenSeries {
                model: "grok-test".into(),
                kind: kind.into(),
                harness: "grok-build".into(),
                speed: String::new(),
            },
            count,
        )
    })
    .into();
    site.wait_for_tokens(range, &expected);
    let sessions =
        "SELECT native_id FROM core_session WHERE harness = 'grok-build' ORDER BY native_id";
    site.wait_for("CLI and SDK sessions", || {
        site.clickhouse(sessions, &[]) == "agent-a\ndemo\n"
    });
    assert_eq!(
        site.clickhouse(
            "SELECT count() FROM raw_otel_logs WHERE stream = 'grok-build.updates'",
            &[]
        ),
        format!("{}\n", updates.lines().count())
    );
    site.replay();
    site.wait_for_tokens(range, &expected);
    assert_eq!(site.clickhouse(sessions, &[]), "agent-a\ndemo\n");
    // The settle loops store what the checks below read, after the rows land.
    site.wait_for("both sessions' facts and call lines", || {
        site.clickhouse(
            "SELECT (SELECT uniqExact(session_id) FROM core_session_fact), \
               (SELECT uniqExact(llm_call_id) FROM core_llm_call_line)",
            &[],
        ) == "2\t3\n"
    });
    assert_grok_usage(&site);
    assert_grok_conversation(&site);
    assert_grok_turns(&site);
    assert_grok_latency(&site, range);
}

fn assert_grok_latency(site: &Site, range: &str) {
    let metric = |name: &str| {
        site.api(&format!(
            "/api/v0/metrics/latency.{name}?{range}&group_by=harness"
        ))
    };
    let values = |name: &str| {
        let response = metric(name);
        let series = &response["series"][0];
        assert_eq!(series["dimensions"], json!(["grok-build"]));
        let point = &series["points"][0];
        assert_eq!(point["samples"], 3);
        response["values"]
            .as_array()
            .expect("metric columns")
            .iter()
            .enumerate()
            .map(|(index, column)| {
                (
                    column["name"].as_str().expect("column name").to_owned(),
                    point["values"][index].clone(),
                )
            })
            .collect::<BTreeMap<_, _>>()
    };
    // The SDK run lasts five seconds. It is a turn, not a fourth model call.
    assert_eq!(values("turn_ms")["p50"], 5_000.0);
    let requests = values("request_ms");
    assert_eq!(requests["p50"], 450.0);
    assert_eq!(requests["p95"], 675.0);
    assert_eq!(requests["p99"], 695.0);
    let coverage = values("coverage");
    assert_eq!(coverage["call_count"], 3.0);
    assert_eq!(coverage["timed_count"], 3.0);
    assert_eq!(coverage["ttft_count"], 0.0);
    for name in ["ttft_ms", "turn_ttft_ms", "output_tokens_per_s"] {
        assert_eq!(metric(name)["series"], json!([]), "{name}");
    }
}

fn assert_grok_usage(site: &Site) {
    assert_eq!(
        site.clickhouse(
            "SELECT count(), sum(output) FROM core_llm_call WHERE stream = 'grok-build.otel'",
            &[]
        ),
        "3\t55\n"
    );
    assert_eq!(site.clickhouse(
        "SELECT attributes['grok-build.input_tokens'] FROM core_turn_end WHERE stream = 'grok-build.sdk'", &[]), "999\n");
    assert_eq!(
        site.clickhouse(
            "SELECT turn_start, uniqExact(llm_call_id), max(call_prompt_tokens)
         FROM core_llm_call_line WHERE stream = 'grok-build.otel'
         GROUP BY turn_start ORDER BY turn_start",
            &[]
        ),
        "2026-01-01 00:00:00.123000000\t2\t165\n2026-01-01 00:00:11.000000000\t1\t10\n"
    );
    assert_eq!(
        site.clickhouse(
            "SELECT DISTINCT call_prompt_tokens FROM core_llm_call_line
         WHERE stream = 'grok-build.otel' AND cache_write_unspecified = 5",
            &[]
        ),
        "100\n"
    );
}

#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]
fn assert_grok_turns(site: &Site) {
    for (session, model, input, output) in [
        ("demo", "grok-test", 265, 50),
        ("agent-a", "other-model", 999, 44),
    ] {
        let id = site.clickhouse(
            "SELECT lower(hex(event_id)) FROM core_session WHERE native_id = {native:String}",
            &[("native", session)],
        );
        if session == "agent-a" {
            // No final response: only the recorded cancellation can close the interval.
            let path = format!("/api/v0/sessions/{}", id.trim());
            site.wait_for("the SDK run's end on its session", || {
                let detail = site.api(&path);
                detail["session"]["status"] == "cancelled" && detail["tree"]["duration_ms"] == 5_000
            });
        }
        let path = format!("/api/v0/sessions/{}/timeline", id.trim());
        site.wait_for("turn totals on the session timeline", || {
            site.api(&path)["items"].as_array().is_some_and(|steps| {
                steps.iter().any(|step| {
                    let detail = &step["detail"];
                    detail["kind"] == "turn"
                        && detail["requested_model"] == model
                        && detail["reported_input_tokens"] == input
                        && detail["reported_output_tokens"] == output
                })
            })
        });
    }
}

fn assert_grok_conversation(site: &Site) {
    let id = site.clickhouse(
        "SELECT lower(hex(event_id)) FROM core_session WHERE native_id = 'demo'",
        &[],
    );
    let path = format!("/api/v0/sessions/{}", id.trim());
    site.wait_for("both Grok Build tools on the timeline", || {
        site.api(&format!("{path}/timeline"))["items"]
            .as_array()
            .is_some_and(|steps| {
                steps
                    .iter()
                    .filter(|step| step["detail"]["kind"] == "tool_call")
                    .count()
                    == 2
            })
    });
    let messages = site.api(&format!("{path}/messages"));
    let timeline = site.api(&format!("{path}/timeline"));
    let steps = timeline["items"].as_array().expect("steps");
    let session = site.api(&format!("{path}?include_tree=true"));
    for owner in ["session", "tree"] {
        let tokens = &session[owner]["tokens"];
        assert_eq!(tokens["cache_write_unspecified"], 5, "{owner}");
        assert_eq!(tokens["input_uncached"], 160, "{owner}");
    }
    assert!(steps.iter().any(|step| {
        step["detail"]["tokens"]["cache_write_unspecified"] == 5
            && step["detail"]["stop_reason"] == "end_turn"
    }));
    // The CLI reused promptIndex 0 after a rewind. The first two requests
    // belong to the original turn; the third belongs to its replacement.
    for (input, count) in [(265, 2), (10, 1)] {
        let turn = steps
            .iter()
            .find(|step| step["detail"]["reported_input_tokens"] == input)
            .expect("a distinct turn for each prompt");
        assert_eq!(steps.iter().filter(|step| step["detail"]["kind"] == "llm_call"
            && step["turn_id"] == turn["id"]).count(), count);
    }
    let blocks: Vec<_> = messages["items"]
        .as_array()
        .expect("messages")
        .iter()
        .flat_map(|message| message["content"]["blocks"].as_array().expect("content"))
        .collect();
    for (name, failed, start, end) in [
        (
            "bash",
            false,
            "2026-01-01T00:00:02Z",
            "2026-01-01T00:00:05Z",
        ),
        (
            "read_file",
            true,
            "2026-01-01T00:00:03Z",
            "2026-01-01T00:00:04Z",
        ),
    ] {
        let tool = blocks
            .iter()
            .find(|block| block["type"] == "tool_use" && block["name"] == name)
            .expect("assistant tool use");
        let id = tool["tool_call_id"].as_str().expect("tool id");
        let step = steps
            .iter()
            .find(|step| step["id"] == id)
            .expect("tool step");
        assert_eq!(step["start"], start);
        assert_eq!(step["end"], end);
        let result = blocks
            .iter()
            .find(|block| block["type"] == "tool_result" && block["tool_call_id"] == id)
            .expect("the result links to that call");
        assert_eq!(result["is_error"], failed);
        assert_eq!(result["content"]["row_id"], id);
    }
}

/// Both real generators, using only this site's synthetic roots and its collector.
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]
fn run_harness_fixtures(telemetry: Telemetry) {
    let suffix = match telemetry {
        Telemetry::Enabled => "harnesses",
        Telemetry::Disabled => "surface-off",
    };
    let mut site = Site::new(suffix);
    let claude = scry_harness_claude_code::fixture::Fixture::new();
    let codex = scry_harness_codex::Fixture::new(site.dir.path().join("codex"));
    let expected = fixture_totals(&claude, &codex, telemetry);
    assert!(!expected.is_empty(), "the generators contain model calls");
    site.start();
    claude
        .write(&site.dir.path().join("claude-code"))
        .expect("writes Claude transcripts");
    codex.write_rollouts().expect("writes Codex rollouts");
    export_harness_fixtures(&site, &claude, &codex, telemetry);
    let from = "2000-01-01T00:00:00Z";
    let to = "2026-11-03T00:00:00Z";
    let range = format!("from={from}&to={to}");
    site.wait_for_tokens(&range, &expected);
    // Restart only the collector this test created; the installed collector is untouched.
    let restarted = Command::new("docker")
        .args(["restart", &format!("scry-wt-{}-collector-1", site.slug)])
        .output()
        .expect("restarts the test collector");
    assert!(restarted.status.success(), "{}", text(&restarted));
    let copied = site
        .dir
        .path()
        .join("claude-code")
        .join(claude.main.path.with_file_name("restart-copy.jsonl"));
    fs::copy(
        site.dir.path().join("claude-code").join(&claude.main.path),
        &copied,
    )
    .expect("copies a transcript after collector restart");
    site.wait_for("the restarted collector delivers a newly discovered file", || {
        site.clickhouse(
            "SELECT count() > 0 FROM raw_otel_logs WHERE LogAttributes['scry.file'] = {file:String}",
            &[("file", copied.to_str().expect("a UTF-8 fixture path"))],
        ) == "1\n"
    });
    // A distinct export must reach raw after restart; unchanged API totals alone could be stale.
    let mut restarted_logs = claude.otlp_logs.clone();
    restarted_logs["resourceLogs"][0]["resource"]["attributes"]
        .as_array_mut()
        .expect("fixture resource attributes")
        .push(json!({"key": "e2e.phase", "value": {"stringValue": "collector-restarted"}}));
    if matches!(telemetry, Telemetry::Enabled) {
        site.export_logs(&restarted_logs);
        site.wait_for("the restarted collector delivers a distinct fixture export", || {
            site.clickhouse(
                "SELECT count() > 0 FROM raw_otel_logs WHERE ResourceAttributes['e2e.phase'] = 'collector-restarted'",
                &[],
            ) == "1\n"
        });
    }
    export_harness_fixtures(&site, &claude, &codex, telemetry);
    site.wait_for(
        "collector restart and repeated exports keep exact totals",
        || site.tokens_in(&range) == expected,
    );
    site.replay();
    site.wait_for(
        "replay preserves both harness totals and settles links",
        || {
            site.tokens_in(&range) == expected
                && site.api("/api/v0/pipeline/links")["units_queued"] == 0
        },
    );
    site.assert_mcp_tokens(from, to, &expected);
    if matches!(telemetry, Telemetry::Enabled) {
        assert_fixture_surfaces(&site, &codex, &expected, &range);
    } else {
        assert_eq!(
            site.clickhouse("SELECT count() FROM core_llm_call_otel", &[]),
            "0\n"
        );
        let coverage = site.api(&format!(
            "/api/v0/metrics/latency.coverage?{range}&group_by="
        ));
        let names = coverage["values"].as_array().expect("coverage value names");
        let index = |name| {
            names
                .iter()
                .position(|value| value["name"] == name)
                .expect("a coverage value")
        };
        let series = coverage["series"].as_array().expect("coverage series");
        assert_eq!(series.len(), 1);
        let values = &series[0]["points"][0]["values"];
        assert_eq!(values[index("call_count")], 21.0);
        assert_eq!(values[index("timed_count")], 0.0);
        assert_eq!(values[index("ttft_count")], 0.0);
    }
    assert!(site.stop().success());
}

#[test]
#[ignore = "needs the services"]
fn both_harnesses_keep_exact_tokens_through_collector_restart_and_replay() {
    run_harness_fixtures(Telemetry::Enabled);
}

#[test]
#[ignore = "needs the services"]
fn both_harnesses_keep_tokens_and_report_coverage_without_otel_or_hooks() {
    run_harness_fixtures(Telemetry::Disabled);
}

#[test]
#[ignore = "needs the services"]
fn late_logs_hooks_and_traces_leave_the_transcripts_tokens_intact() {
    #[derive(Clone, Copy)]
    enum Signal {
        Logs,
        Hooks,
        Traces,
    }
    use Signal::{Hooks, Logs, Traces};

    // Each prefix adds one source to a settled session. The three orders cover
    // every subset, including logs without traces and traces without logs.
    let range = "from=2000-01-01T00:00:00Z&to=2026-11-03T00:00:00Z";
    for order in [
        [Logs, Hooks, Traces],
        [Hooks, Traces, Logs],
        [Traces, Logs, Hooks],
    ] {
        let mut site = Site::new("late");
        let claude = scry_harness_claude_code::fixture::Fixture::new();
        let codex = scry_harness_codex::Fixture::new(site.dir.path().join("codex"));
        site.start();
        claude
            .write(&site.dir.path().join("claude-code"))
            .expect("writes transcripts");
        codex.write_rollouts().expect("writes rollouts");
        let mut expected = fixture_totals(&claude, &codex, Telemetry::Disabled);
        site.wait_for_tokens(range, &expected);
        let settled = || {
            is_caught_up(&site.api("/api/v0/pipeline/lag"))
                && site.api("/api/v0/pipeline/links")["units_queued"] == 0
        };
        site.wait_for("transcripts settle without live signals", settled);
        for signal in order {
            let evidence = match signal {
                Logs => {
                    site.export_logs(&claude.otlp_logs);
                    site.export_logs(&codex.logs);
                    expected = fixture_totals(&claude, &codex, Telemetry::Enabled);
                    "SELECT uniqExact(stream) = 2 FROM core_llm_call_otel"
                }
                Hooks => {
                    export_harness_hooks(&site, &claude, &codex);
                    let hook_count = format!("{}\n", codex.hooks.len());
                    site.wait_for("all Codex hooks reached raw storage", || {
                        site.clickhouse(
                            "SELECT uniqExact(LogAttributes['scry.hook_id']) FROM raw_otel_logs \
                             WHERE stream = 'codex.hook'",
                            &[],
                        ) == hook_count
                    });
                    "SELECT count() > 0 FROM core_session_end WHERE stream = 'claude-code.hook'"
                }
                Traces => {
                    export_codex_traces(&site, &codex);
                    "SELECT count() > 0 FROM core_codex_llm_call_span"
                }
            };
            site.wait_for(evidence, || {
                site.clickhouse(evidence, &[]) == "1\n" && settled()
            });
            site.wait_for_tokens(range, &expected);
        }
        assert_fixture_surfaces(&site, &codex, &expected, range);
        assert!(site.stop().success());
    }
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]
fn a_damaged_list_can_be_rebuilt_from_finished_purges() {
    let mut site = Site::new("recover");
    let dir = site.run_dir();
    let list = dir.join("deleted-sessions.jsonl");
    let checksum = list.with_extension("sha256");
    // A worktree keeps its list even when its databases are dropped.
    let saved = tempfile::tempdir_in(&dir).expect("a folder on the same disk");
    for file in [&list, &checksum, &list.with_file_name("last-deletion.json")] {
        if file.exists() {
            fs::rename(file, saved.path().join(file.file_name().expect("a name")))
                .expect("moves an earlier run's file");
        }
    }
    site.start();
    let generated = Generated::new();
    let mut roots = generated.transcripts.iter().filter(|t| !t.has_parent);
    let gone = roots.next().expect("one session");
    let kept = roots.next().expect("another session");
    let path = |id: &str| site.sessions().join(format!("{id}.jsonl"));
    let (gone_path, kept_path) = (path(&gone.session), path(&kept.session));
    append(&gone_path, &gone.lines[..2]);
    let session = || {
        site.clickhouse(
            "SELECT lower(hex(event_id)) FROM core_session WHERE native_id = {id:String}",
            &[("id", &gone.session)],
        )
    };
    site.wait_for("the session arrives", || !session().is_empty());
    let id = session();
    let purge = site
        .scry(&["purge", "session", id.trim()])
        .output()
        .expect("purges");
    assert!(purge.status.success(), "{}", text(&purge));
    site.wait_for("the purge finishes", || {
        site.api("/api/v0/purges")["items"][0]["ended_at"].is_string()
    });
    site.kill();
    fs::write(&list, "").expect("loses the list's contents");
    let refused = site.scry(&["up"]).output().expect("tries to start");
    assert!(!refused.status.success());
    let error = text(&refused);
    assert!(
        error.contains("deleted-sessions.sha256")
            && error.contains("move both files")
            && error.contains("after the backup"),
        "{error}"
    );

    fs::rename(&list, saved.path().join("damaged")).expect("moves the damaged list");
    fs::rename(&checksum, saved.path().join("checksum")).expect("moves its checksum");
    site.start();
    assert!(
        fs::read_to_string(&list)
            .expect("rebuilt list")
            .contains(id.trim())
    );
    assert!(checksum.is_file());
    append(&gone_path, &gone.lines[2..]);
    append(&kept_path, &kept.lines);
    site.wait_for("the neighboring session arrives", || {
        site.clickhouse("SELECT count() FROM core_session_end", &[]) == "1\n"
            && is_caught_up(&site.api("/api/v0/pipeline/lag"))
    });
    assert_eq!(
        site.clickhouse("SELECT native_id FROM core_session", &[])
            .trim(),
        kept.session
    );
    assert_eq!(
        site.clickhouse(
            "SELECT count() FROM raw_otel_logs WHERE stream = 'synthetic.transcript' \
             AND JSONExtractString(Body, 'session_id') = {id:String}",
            &[("id", &gone.session)]
        ),
        "0\n"
    );
    assert!(site.stop().success());
    fs::remove_file(list).expect("removes the test list");
    fs::remove_file(checksum).expect("removes its checksum");
}

#[test]
#[ignore = "needs the services"]
fn a_start_that_lost_the_list_asks_before_it_reads_old_sessions() {
    let mut site = Site::new("lost");
    let list = site.run_dir().join("deleted-sessions.jsonl");
    let pair = [list.clone(), list.with_extension("sha256")];
    let witness = list.with_file_name("last-deletion.json");
    // A worktree keeps them when its databases are dropped, an earlier run's too.
    let forget = || {
        for file in pair.iter().chain([&witness]) {
            drop(fs::remove_file(file));
        }
    };
    forget();
    site.start();
    let generated = Generated::new();
    let mut roots = generated.transcripts.iter().filter(|t| !t.has_parent);
    let gone = roots.next().expect("one session");
    let kept = roots.next().expect("another session");
    let path = |id: &str| site.sessions().join(format!("{id}.jsonl"));
    let (gone_path, kept_path) = (path(&gone.session), path(&kept.session));
    append(&gone_path, &gone.lines);
    let stored =
        |site: &Site| site.clickhouse("SELECT native_id FROM core_session ORDER BY native_id", &[]);
    site.wait_for("the session arrives", || !stored(&site).is_empty());
    let id = site.clickhouse("SELECT lower(hex(event_id)) FROM core_session", &[]);
    let purge = site
        .scry(&["purge", "session", id.trim()])
        .output()
        .expect("purges");
    assert!(purge.status.success(), "{}", text(&purge));
    site.wait_for("the purge finishes", || {
        site.api("/api/v0/purges")["items"][0]["ended_at"].is_string()
    });
    // The new databases know of no purge, so only the witness is left to tell of the deletion.
    assert!(site.stop().success());
    let copies = pair
        .clone()
        .map(|file| fs::read(file).expect("reads the list"));
    for file in &pair {
        fs::remove_file(file).expect("loses the list");
    }
    for _ in 0..2 {
        let refused = site.scry(&["up"]).output().expect("tries to start");
        assert!(!refused.status.success());
        let error = text(&refused);
        assert!(
            error.contains("that one held 1 session, this one 0. ")
                && error.contains("scry purge confirm-list"),
            "{error}"
        );
        assert_eq!(
            site.clickhouse("SELECT count() FROM raw_otel_logs", &[]),
            "0\n",
            "nothing was read"
        );
    }

    // The list put back is the whole of it, also beside stores it never knew.
    for (file, bytes) in pair.iter().zip(&copies) {
        fs::write(file, bytes).expect("puts the list back");
    }
    append(&kept_path, &kept.lines);
    site.start();
    site.wait_for("the other session arrives", || {
        site.clickhouse("SELECT count() FROM core_session_end", &[]) == "1\n"
            && is_caught_up(&site.api("/api/v0/pipeline/lag"))
    });
    assert_eq!(stored(&site).trim(), kept.session);
    let unasked = site.scry(&["purge", "confirm-list", "--yes"]).output();
    assert!(!unasked.expect("runs").status.success(), "nothing asked");
    assert!(site.stop().success());

    for file in &pair {
        fs::remove_file(file).expect("loses the list again");
    }
    let refused = site.scry(&["up"]).output().expect("tries to start");
    assert!(!refused.status.success());
    let confirmed = site.scry(&["purge", "confirm-list", "--yes"]).output();
    let confirmed = confirmed.expect("confirms");
    assert!(confirmed.status.success(), "{}", text(&confirmed));
    site.start();
    site.wait_for("both sessions arrive", || {
        stored(&site).lines().count() == 2
    });
    assert!(site.stop().success());
    // The answer held for that list alone, which is the one scry knows now.
    site.start();
    assert!(site.stop().success());
    forget();
}

#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario, whose checks depend on the steps before them"
)]
fn the_api_counts_every_token_exactly_once_through_a_restart_and_a_replay() {
    let generated = Generated::new();
    let mut site = Site::new("e2e");
    site.start();
    let sessions = site.sessions();
    let (children, roots): (Vec<_>, Vec<_>) = generated
        .transcripts
        .iter()
        .partition(|transcript| transcript.has_parent);
    let file = |session: &str| sessions.join(format!("{session}.jsonl"));
    let (early, late) = generated
        .call_events
        .split_at(generated.call_events.len() / 2);

    // The children's first halves and the first half of the OTLP events, which a harness
    // retrying its export sends twice; ClickHouse's insert deduplication absorbs the identical
    // second batch at raw.
    for transcript in &children {
        append(
            &file(&transcript.session),
            &transcript.lines[..transcript.lines.len() / 2],
        );
    }
    site.send(early);
    site.send(early);

    // Kill scry once tokens flow, and grow the children's files while the agent is down.
    site.wait_for("the first tokens reach the API", || {
        !site.tokens(&generated).is_empty()
    });
    site.kill();
    for transcript in &children {
        append(
            &file(&transcript.session),
            &transcript.lines[transcript.lines.len() / 2..],
        );
    }

    // After the restart the parents arrive, after their children; one transcript arrives again
    // under another name, and every OTLP event is sent once more.
    site.start();
    for transcript in &roots {
        append(&file(&transcript.session), &transcript.lines);
    }
    append(&sessions.join("copy.jsonl"), &roots[0].lines);
    site.send(late);
    site.send(&generated.call_events);

    // Totals per (model, kind, harness, speed) equal the generator's, exactly.
    site.wait_for("the API's totals equal the generator's", || {
        site.tokens(&generated) == generated.totals
    });

    // Every unit settles and every subagent session links to its root. A metric answers no
    // series for a kind with no rows, so no unlinked row of the day leaves none.
    let unlinked_rows = format!(
        "/api/v0/metrics/pipeline.unlinked_rows?{}",
        day_range(&generated)
    );
    site.wait_for("every unit is linked", || {
        site.api("/api/v0/pipeline/lag")["lag_rows"] == 0
            && site.api("/api/v0/pipeline/links")["units_queued"] == 0
            && site.api(&unlinked_rows)["series"]
                .as_array()
                .expect("series")
                .is_empty()
    });

    // The agent reports its disks and the server ClickHouse's memory every 30 s, the collector its
    // own metrics every 60 s, and every point scry reports about itself maps.
    site.wait_for("every emitter's own points are normalized", || {
        site.clickhouse(
            "SELECT uniqExact(stream) FROM core_scry_metric \
             WHERE stream IN ('scry.agent', 'scry.collector', 'scry.server')",
            &[],
        )
        .trim()
            == "3"
    });
    // ClickHouse's memory and the cap `deploy/compose.yaml` sets reach the server's report.
    site.wait_for("the server reports ClickHouse's memory and its cap", || {
        site.clickhouse(
            "SELECT uniqExact(metric) FROM core_scry_metric WHERE metric IN \
             ('scry.server.clickhouse_memory_bytes', 'scry.server.clickhouse_memory_limit_bytes')",
            &[],
        )
        .trim()
            == "2"
    });
    // scry's own memory, which needs no container, reaches the server's report.
    site.wait_for("the server reports scry's own memory", || {
        site.clickhouse(
            "SELECT count() > 0 FROM core_scry_metric \
             WHERE metric = 'scry.server.part_memory_bytes' \
               AND metric_attributes['part'] = 'scry'",
            &[],
        )
        .trim()
            == "1"
    });
    // The server's own points reach raw every 30 s, so from its second report on it reads their
    // ingest lag.
    site.wait_for(
        "the server reports the ingest lag of its own points",
        || {
            site.clickhouse(
                "SELECT count() > 0 FROM core_scry_metric \
             WHERE metric = 'scry.server.ingest_lag_p95_ms' \
               AND metric_attributes['stream'] = 'scry.server' \
               AND metric_attributes['table'] = 'raw_otel_metrics_gauge'",
                &[],
            )
            .trim()
                == "1"
        },
    );
    // `scry up` found the collector's and the stores' containers, so no report says it didn't.
    assert_eq!(
        site.clickhouse(
            "SELECT count() FROM core_scry_metric \
             WHERE metric = 'scry.server.part_unread' \
               AND metric_attributes['reason'] = 'not_running'",
            &[],
        ),
        "0\n"
    );
    assert_eq!(
        site.clickhouse(
            "SELECT sum(unmapped_count + malformed_count) FROM core_pipeline_range \
             WHERE stream IN ('scry.agent', 'scry.collector', 'scry.server')",
            &[],
        ),
        "0\n"
    );

    // Raw holds the replayed transcript and the resent OTLP events twice.
    let raw_counts = |stream: &str, unique: &str| {
        site.clickhouse(
            &format!(
                "SELECT count(), {unique} FROM raw_otel_logs \
                 WHERE ResourceAttributes['scry.stream'] = {{stream:String}}"
            ),
            &[("stream", stream)],
        )
    };
    let line_count: usize = generated
        .transcripts
        .iter()
        .map(|transcript| transcript.lines.len())
        .sum();
    let transcript_rows = raw_counts("synthetic.transcript", "0");
    let (transcript_rows, _) = transcript_rows
        .trim_end()
        .split_once('\t')
        .expect("two columns");
    assert!(
        transcript_rows.parse::<usize>().expect("a count") >= line_count + roots[0].lines.len(),
        "{transcript_rows} transcript rows in raw"
    );
    let otel_rows = raw_counts("synthetic.otel", "uniqExact(LogAttributes['call_id'])");
    let (otel_rows, calls_in_raw) = otel_rows.trim_end().split_once('\t').expect("two columns");
    assert!(
        otel_rows.parse::<usize>().expect("a count") > calls_in_raw.parse().expect("a count"),
        "{otel_rows} OTLP rows in raw for {calls_in_raw} calls"
    );

    // Each row once in core, whatever arrived twice in raw.
    let calls = generated.call_events.len();
    let counts = |table: &str| {
        site.clickhouse(
            &format!("SELECT count(), uniqExact(event_id) FROM {table}"),
            &[],
        )
    };
    assert_eq!(counts("core_llm_call"), format!("{calls}\t{calls}\n"));
    assert_eq!(counts("core_llm_call_otel"), format!("{calls}\t{calls}\n"));
    let sessions_count = generated.transcripts.len();
    assert_eq!(
        counts("core_session"),
        format!("{sessions_count}\t{sessions_count}\n")
    );
    assert_eq!(
        counts("core_session_end"),
        format!("{sessions_count}\t{sessions_count}\n")
    );
    let edges = children.len();
    assert_eq!(
        site.clickhouse(
            "SELECT uniqExact(child_event_id) FROM core_link WHERE kind = 'root_session'",
            &[]
        ),
        format!("{edges}\n")
    );

    // The synthetic secret in a wrapped line and in a passthrough record lands in raw
    // unchanged, every copy tagged.
    let secret = scry_harness_synthetic::secret();
    let line = generated
        .transcripts
        .iter()
        .flat_map(|transcript| &transcript.lines)
        .find(|line| line.contains(&secret))
        .expect("one line carries the secret");
    let tagged = site.clickhouse(
        "SELECT ResourceAttributes['scry.stream'] AS stream, \
         count() = countIf(arrayExists(key -> startsWith(key, 'scry.secret.'), mapKeys(LogAttributes))) \
         FROM raw_otel_logs WHERE Body IN ({line:String}, {secret:String}) GROUP BY stream ORDER BY stream",
        &[("line", line), ("secret", &secret)],
    );
    assert_eq!(tagged, "synthetic.otel\t1\nsynthetic.transcript\t1\n");

    // The policy `scry up` builds tags a host secret alone in a record, with no key or entropy
    // around it, and leaves the value the config ignores untagged. The query names each record
    // by its `e2e.case`, so no value reaches ClickHouse's query log. The two maps differ in the
    // host secret alone: the agent sends the text of the one that holds it and the exporter
    // writes the other's.
    let map_with = |key: &str| {
        json!({"kvlistValue": {"values": [
            {"key": "key", "value": {"arrayValue": {"values": [{"stringValue": key}]}}},
            {"key": "\u{8}<&>\\\" \u{2028}é", "value": {"arrayValue": {"values": [
                {"boolValue": true},
                {"intValue": "-7"},
                {"doubleValue": 2.0},
                {"doubleValue": 1e21},
                {"doubleValue": 1.5e-7},
                {"bytesValue": "//4="},
                {},
            ]}}},
            {"key": "a", "value": {"kvlistValue": {"values": []}}},
        ]}})
    };
    let records: Vec<Value> = [
        ("host-secret", json!({"stringValue": collector_token()})),
        (
            "ignored",
            json!({"stringValue": format!("api_key = \"{}\"", ignored_secret())}),
        ),
        ("map", map_with("plain")),
        ("map-with-secret", map_with(&collector_token())),
    ]
    .into_iter()
    .map(|(case, body)| {
        json!({
            "timeUnixNano": generated.call_events[0].time_unix_nanos.to_string(),
            "body": body,
            "attributes": [{"key": "e2e.case", "value": {"stringValue": case}}],
        })
    })
    .collect();
    site.export_logs(&json!({"resourceLogs": [{
        "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "e2e"}}]},
        "scopeLogs": [{"logRecords": records}],
    }]}));
    let unknown = [("stream", UNKNOWN_OTLP_STREAM)];
    site.wait_for("every record lands in raw", || {
        site.clickhouse(
            "SELECT count() FROM raw_otel_logs WHERE ResourceAttributes['scry.stream'] = {stream:String}",
            &unknown,
        ) == "4\n"
    });
    let host_secret_tag = format!("{HOST_SECRET} ");
    let tags = site.clickhouse(
        "SELECT LogAttributes['e2e.case'] AS e2e_case, \
         arrayExists((key, value) -> startsWith(key, 'scry.secret.') AND startsWith(value, {host_secret_tag:String}), \
                     mapKeys(LogAttributes), mapValues(LogAttributes)), \
         arrayExists(key -> startsWith(key, 'scry.secret.'), mapKeys(LogAttributes)) \
         FROM raw_otel_logs WHERE ResourceAttributes['scry.stream'] = {stream:String} ORDER BY e2e_case",
        &[unknown[0], ("host_secret_tag", &host_secret_tag)],
    );
    assert_eq!(
        tags,
        "host-secret\t1\t1\nignored\t0\t0\nmap\t0\t0\nmap-with-secret\t1\t1\n"
    );
    let body_of = |case: &str| {
        site.clickhouse(
            "SELECT Body FROM raw_otel_logs \
             WHERE ResourceAttributes['scry.stream'] = {stream:String} AND LogAttributes['e2e.case'] = {case:String} \
             FORMAT RawBLOB",
            &[unknown[0], ("case", case)],
        )
    };
    let secret_map = body_of("map-with-secret");
    assert!(
        secret_map.contains(&collector_token()),
        "the map's text is in raw"
    );
    assert_eq!(
        secret_map.replace(&collector_token(), "plain"),
        body_of("map"),
        "the agent writes a map as the exporter does"
    );

    site.replay();
    site.wait_for("tokens remain exact after replay", || {
        site.tokens(&generated) == generated.totals
            && site.api("/api/v0/pipeline/links")["units_queued"] == 0
    });
    assert_eq!(counts("core_llm_call"), format!("{calls}\t{calls}\n"));

    let up = site.stop();
    assert!(up.success(), "scry up ended with {up}");
}

// Raw tables are partitioned by day, and ClickHouse refuses an insert that touches more than
// 100 partitions by default; the collector would retry such a request forever.
#[test]
#[ignore = "needs the services"]
#[expect(
    clippy::literal_string_with_formatting_args,
    reason = "ClickHouse query parameters are spelled {name:Type}"
)]
fn the_collector_stores_a_request_whose_records_fall_on_more_days_than_the_partition_limit() {
    // One more than ClickHouse's default `max_partitions_per_insert_block`.
    const DAYS: u64 = 101;
    let mut site = Site::new("days");
    site.start();
    let stream = "test.days";
    let day_ns = 86_400 * 1_000_000_000_u64;
    let first_ns = 1_767_225_600 * 1_000_000_000_u64; // 2026-01-01T00:00:00Z
    let string = |text: String| AnyValue {
        value: Some(any_value::Value::StringValue(text)),
    };
    let records = (0..DAYS)
        .map(|day| LogRecord {
            time_unix_nano: first_ns + day * day_ns,
            body: Some(string(day.to_string())),
            ..LogRecord::default()
        })
        .collect();
    let request = ExportLogsServiceRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![KeyValue {
                    key: "scry.stream".to_owned(),
                    value: Some(string(stream.to_owned())),
                    ..KeyValue::default()
                }],
                ..Resource::default()
            }),
            scope_logs: vec![ScopeLogs {
                log_records: records,
                ..ScopeLogs::default()
            }],
            ..ResourceLogs::default()
        }],
    };
    // Straight to the collector, with the agent's token, so the request reaches its exporter
    // whole; through the agent, its envelope would overwrite `scry.stream`.
    let mut export = tonic::Request::new(request);
    export.metadata_mut().insert(
        "authorization",
        format!("Bearer {}", collector_token())
            .parse()
            .expect("hex is a valid header value"),
    );
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("builds a runtime")
        .block_on(async {
            LogsServiceClient::connect(format!("http://127.0.0.1:{}", site.port(2)))
                .await
                .expect("the collector answers")
                .export(export)
                .await
                .expect("the collector accepts the request");
        });

    let stored = || {
        site.clickhouse(
            "SELECT count(), uniqExact(toDate(Timestamp)) FROM raw_otel_logs \
             WHERE ResourceAttributes['scry.stream'] = {stream:String}",
            &[("stream", stream)],
        )
    };
    site.wait_for("the collector stores every record", || {
        stored() == format!("{DAYS}\t{DAYS}\n")
    });

    let up = site.stop();
    assert!(up.success(), "scry up ended with {up}");
}

#[test]
#[ignore = "needs the services"]
fn scry_up_runs_every_part_until_scry_down_stops_it() {
    let mut site = Site::new("smoke");
    site.start();
    let status = site.scry(&["status"]).output().expect("runs scry status");
    assert!(status.status.success(), "{}", text(&status));
    let report = String::from_utf8(status.stdout).expect("UTF-8");
    for part in ["clickhouse", "postgres", "collector", "agent", "server"] {
        assert!(
            report
                .lines()
                .any(|line| line.split_whitespace().collect::<Vec<_>>() == [part, "healthy"]),
            "{part} is not healthy:\n{report}"
        );
    }

    let up = site.stop();
    assert!(up.success(), "scry up ended with {up}");
    let status = site.scry(&["status"]).output().expect("runs scry status");
    let report = String::from_utf8(status.stdout).expect("UTF-8");
    for part in ["collector", "agent", "server"] {
        assert!(
            report
                .lines()
                .any(|line| line.starts_with(part) && line.ends_with("not running")),
            "{part} still runs:\n{report}"
        );
    }
}
