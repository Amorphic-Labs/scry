//! Invented histories through the whole of scry: the agent, the collector, the stores and the SQL
//! the pages add up. `crates/agent/src/tail/tests/histories.rs` reads many more of them without the
//! stores, which alone price a call.

use chrono::{DateTime, Utc};
use scry_known_totals::{
    Comparison, CountedFiles, Harness, History, HistoryFile, Model, Random, StoredCall, Tokens,
    Totals, Trouble, is_miscounted,
};
use scry_schema::{HarnessKind, NativeId, Owner, SessionId};

use super::*;

/// What the API says each session adds up to. It leaves out reasoning, which the view doesn't name.
const TOTALS_SQL: &str = "SELECT session_id, uniqExact(llm_call_id), sum(input_uncached), \
    sum(cache_read), sum(cache_write_5m), sum(cache_write_1h), sum(output), \
    sum(cost_estimated_nano_usd) \
    FROM llm_usage_lines GROUP BY session_id";

/// A site and the histories' files in it, with what scry must read and count of them.
struct Written {
    site: Site,
    /// What each file holds, decompressed.
    texts: BTreeMap<PathBuf, Vec<u8>>,
    totals: BTreeMap<String, Totals>,
}

impl Written {
    /// Adds `bytes`, which decompress to `text`, to the end of the file at `path` under `harness`'s
    /// folder.
    fn append(&mut self, harness: Harness, path: &Path, bytes: &[u8], text: &[u8]) {
        let path = self.site.dir.path().join(harness.as_str()).join(path);
        fs::create_dir_all(path.parent().expect("a folder")).expect("creates the folder");
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("opens the session file");
        file.write_all(bytes).expect("writes the session file");
        self.texts.entry(path).or_default().extend(text);
    }

    /// Expects `history`'s totals, its files whole or not.
    fn expect(&mut self, harness: Harness, history: &History) {
        for (session, totals) in history.totals() {
            let without_reasoning = Totals {
                reasoning: 0,
                ..totals
            };
            self.totals
                .insert(stored_id(harness, session), without_reasoning);
        }
    }

    /// Reports a compaction of Claude Code's `session`, whose call only OpenTelemetry tells, and
    /// expects it too.
    fn compact(&mut self, session: &str, at_ms: i64) {
        let tokens = Tokens {
            input_uncached: 300,
            cache_read: 9_000,
            output: 120,
            ..Tokens::default()
        };
        let attribute =
            |key: &str, text: String| json!({ "key": key, "value": { "stringValue": text } });
        self.site.export_logs(&json!({ "resourceLogs": [{
            "resource": { "attributes": [
                attribute("service.name", "claude-code".to_owned()),
                attribute("service.version", "2.1.358".to_owned()),
            ] },
            "scopeLogs": [{
                "scope": { "name": "com.anthropic.claude_code.events" },
                "logRecords": [{
                    "timeUnixNano": format!("{at_ms}000000"),
                    "body": { "stringValue": "claude_code.api_request" },
                    "attributes": [
                        attribute("event.name", "api_request".to_owned()),
                        attribute("session.id", session.to_owned()),
                        attribute("request_id", "req_compaction".to_owned()),
                        attribute("query_source", "compact".to_owned()),
                        attribute("model", Model::Opus.as_str().to_owned()),
                        attribute("input_tokens", tokens.input_uncached.to_string()),
                        attribute("cache_read_tokens", tokens.cache_read.to_string()),
                        attribute("output_tokens", tokens.output.to_string()),
                    ],
                }],
            }],
        }] }));
        let id = stored_id(Harness::ClaudeCode, session);
        *self.totals.get_mut(&id).expect("a session read") += Totals {
            calls: 1,
            tokens,
            reasoning: 0,
            cost_nano_usd: Model::Opus.cost_nano_usd(&tokens, at_ms),
        };
    }

    /// Waits until every line written so far that a tailer reads is stored.
    fn wait_until_read(&self) {
        let line_count: usize = self.texts.values().map(|text| lines_read(text)).sum();
        let stored = format!("{line_count}\n");
        self.site.wait_for("every line written is stored", || {
            self.site.clickhouse(
                "SELECT uniqExact(LogAttributes['scry.file'], LogAttributes['scry.offset']) \
                 FROM raw_otel_logs WHERE stream IN ('claude-code.transcript', 'codex.rollout')",
                &[],
            ) == stored
        });
    }

    /// Waits until the API gives every session its totals, and no other session any.
    fn wait_for_totals(&self, what: &str) {
        let mut wrong = BTreeMap::new();
        let is_right = poll(|| {
            let counted = self.session_totals();
            let sessions: BTreeSet<&String> = counted.keys().chain(self.totals.keys()).collect();
            wrong = sessions
                .into_iter()
                .map(|session| {
                    (
                        session.clone(),
                        (
                            counted.get(session).copied(),
                            self.totals.get(session).copied(),
                        ),
                    )
                })
                .filter(|(_, (counted, expected))| counted != expected)
                .collect();
            wrong.is_empty() && self.site.api("/api/v0/pipeline/links")["units_queued"] == 0
        });
        assert!(
            is_right,
            "{what}, {} of {} sessions are wrong, as (counted, expected): {wrong:#?}; {}",
            wrong.len(),
            self.totals.len(),
            self.site.report()
        );
    }

    /// Each session's totals over the histories' days, as `POST /api/v0/query` answers them.
    fn session_totals(&self) -> BTreeMap<String, Totals> {
        let request = json!({
            "query": { "source": "sql", "sql": TOTALS_SQL, "parameters": [] },
            "range_start": "2026-08-01T00:00:00Z",
            "range_end": "2026-09-01T00:00:00Z",
        });
        let headers = [
            ("Authorization", self.site.authorization()),
            ("Content-Type", "application/json"),
        ];
        let body = request.to_string();
        let (status, body) =
            http(self.site.port(5), "POST", "/api/v0/query", &headers, &body).expect("an answer");
        assert_eq!(status, 200, "{body}");
        let answer: Value = serde_json::from_str(&body).expect("the API answers JSON");
        assert_eq!(
            answer["is_truncated"], false,
            "one answer holds every session"
        );
        let rows = answer["rows"].as_array().expect("rows");
        rows.iter()
            .map(|row| {
                let count = |column: usize| match &row[column] {
                    // Codex names no write that lasts an hour.
                    Value::Null => 0,
                    Value::String(count) => count.parse().expect("a count"),
                    count => count.as_u64().expect("a count"),
                };
                let totals = Totals {
                    calls: count(1),
                    tokens: Tokens {
                        input_uncached: count(2),
                        cache_read: count(3),
                        cache_write_5m: count(4),
                        cache_write_1h: count(5),
                        output: count(6),
                    },
                    reasoning: 0,
                    cost_nano_usd: count(7),
                };
                (row[0].as_str().expect("a session").to_owned(), totals)
            })
            .collect()
    }

    /// The stored call lines to compare with the independent reader.
    fn stored_calls(&self, harness: Harness) -> Vec<StoredCall> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let variable = |name: &str| std::env::var(name).expect("set by `just test-e2e`");
        let secrets = self.site.dir.path().join("clickhouse.env");
        let password = variable("SCRY_CLICKHOUSE_PASSWORD");
        fs::write(&secrets, format!("SCRY_CLICKHOUSE_PASSWORD={password}\n")).expect("writes");
        let url = format!("http://127.0.0.1:{}/", variable("SCRY_CLICKHOUSE_PORT"));
        let slug = self.site.slug.parse().expect("a valid slug");
        let query = Command::new(root.join("crates/known-totals/examples/scry-calls.sh"))
            .env("DATA_HEALTH_SECRETS", secrets)
            .env("DATA_HEALTH_CLICKHOUSE_URL", url)
            .env(
                "DATA_HEALTH_DATABASE",
                DatabaseName::for_target(&Target::Worktree(slug)).as_str(),
            )
            .output()
            .expect("runs scry-calls.sh");
        assert!(query.status.success(), "{}", text(&query));
        String::from_utf8(query.stdout)
            .expect("text")
            .lines()
            .filter_map(|row| row.strip_prefix(harness.as_str())?.strip_prefix('\t'))
            .map(|row| row.parse().expect("a row of scry-calls.sql"))
            .collect()
    }
}

/// The id scry gives the session `harness` names `session`, as the API writes it.
fn stored_id(harness: Harness, session: &str) -> String {
    let kind: HarnessKind = harness.as_str().parse().expect("a harness kind");
    let native: NativeId = session.parse().expect("a native id");
    SessionId::derive(Owner::Harness(&kind), &[&native]).to_string()
}

/// A history for each of `seeds` and each harness.
fn mixed_histories(seeds: std::ops::Range<u64>) -> Vec<(Harness, History)> {
    seeds
        .flat_map(|seed| Harness::ALL.map(|harness| (harness, History::mixed(harness, seed))))
        .collect()
}

/// How many lines a tailer reads in `text`: each one that ends, and a last one without its newline
/// once it is a whole JSON object.
fn lines_read(text: &[u8]) -> usize {
    let mut lines: Vec<&[u8]> = text.split(|byte| *byte == b'\n').collect();
    let last = lines.pop().expect("a split gives a part");
    lines.len() + usize::from(serde_json::from_slice::<serde::de::IgnoredAny>(last).is_ok())
}

#[test]
#[ignore = "needs the services"]
fn each_session_keeps_its_calls_tokens_and_cost_however_its_files_arrive() {
    let mut written = Written {
        site: Site::new("histories"),
        texts: BTreeMap::new(),
        totals: BTreeMap::new(),
    };

    // A history for each trouble scry counts right, and some that hold several, are there before
    // scry starts.
    let alone = Harness::ALL.into_iter().flat_map(|harness| {
        let troubles = Trouble::of(harness).iter().zip(1_000..);
        troubles
            .filter(move |(trouble, _)| !is_miscounted(harness, &[**trouble]))
            .map(move |(trouble, seed)| (harness, History::invent(harness, &[*trouble], seed)))
    });
    let imported: Vec<_> = alone.chain(mixed_histories(0..6)).collect();
    for (harness, history) in &imported {
        for HistoryFile { path, bytes } in &history.files {
            written.append(*harness, path, bytes, bytes);
        }
        written.expect(*harness, history);
    }
    written.site.start();

    // Others arrive a file at a time, each before the one it copies, and then a second time.
    let reversed = mixed_histories(6..10);
    let mut unwritten: Vec<_> = reversed
        .iter()
        .map(|(harness, history)| (*harness, history.files.iter().rev()))
        .collect();
    while !unwritten.is_empty() {
        unwritten.retain_mut(|(harness, files)| {
            let Some(HistoryFile { path, bytes }) = files.next() else {
                return false;
            };
            written.append(*harness, path, bytes, bytes);
            true
        });
        written.wait_until_read();
    }
    for (harness, history) in &reversed {
        for HistoryFile { path, bytes } in &history.files {
            let copy = PathBuf::from(path.to_string_lossy().replace("-work-demo", "-work-copy"));
            match harness {
                Harness::ClaudeCode => written.append(*harness, &copy, bytes, bytes),
                Harness::Codex => {
                    let copy = path.with_added_extension("zst");
                    let compressed = zstd::encode_all(&**bytes, 0).expect("compresses");
                    written.append(*harness, &copy, &compressed, bytes);
                }
            }
        }
        written.expect(*harness, history);
    }

    // The last ones grow in pieces cut at any byte, the rest of each while scry is down.
    let pieces = mixed_histories(10..14);
    let mut random = Random::new(1);
    let mut unwritten: Vec<(Harness, &Path, &[u8])> = pieces
        .iter()
        .flat_map(|(harness, history)| {
            let files = history.files.iter();
            files.map(|file| (*harness, &*file.path, &*file.bytes))
        })
        .collect();
    for _ in 0..3 {
        for (harness, path, bytes) in &mut unwritten {
            let (piece, rest) = bytes.split_at(random.index(bytes.len()));
            written.append(*harness, path, piece, piece);
            *bytes = rest;
        }
        written.wait_until_read();
    }
    written.site.kill();
    for (harness, path, rest) in unwritten {
        written.append(harness, path, rest, rest);
    }
    for (harness, history) in &pieces {
        written.expect(*harness, history);
    }
    written.site.start();
    written.wait_until_read();
    written.wait_for_totals("after the import");

    written.site.replay();
    written.wait_for_totals("after a replay");

    // A compaction adds a call to its session that no file holds.
    let (_, history) = &imported[0];
    let compacted = history.calls.first().expect("the main session's calls");
    written.compact(&compacted.session, compacted.at_ms);
    written.wait_for_totals("after a compaction");

    // Check the stored lines separately from the dashboard count.
    for harness in Harness::ALL {
        let histories = [&imported, &reversed, &pieces].into_iter().flatten();
        let files = histories
            .filter(|(of, _)| *of == harness)
            .flat_map(|(_, history)| history.files.clone());
        let comparison = Comparison::new(
            &CountedFiles::of(harness, files),
            &written.stored_calls(harness),
            DateTime::<Utc>::MAX_UTC,
        );
        assert!(comparison.partings.is_empty(), "{:?}", comparison.partings);
        assert_eq!(comparison.fileless_sessions, 0);
        assert!(comparison.files.calls > 0, "{harness:?}");
    }
    assert!(written.site.stop().success());
}

const MONTH: &str = "from=2026-08-01T00:00:00Z&to=2026-09-01T00:00:00Z";

fn check_total(site: &Site, expected: Totals) -> u64 {
    let path = format!("/api/v0/usage/total?{MONTH}");
    let mut answer = Value::Null;
    let ready = poll(|| {
        let (status, body) = http(
            site.port(5),
            "GET",
            &path,
            &[("Authorization", site.authorization())],
            "",
        )
        .expect("the API answers");
        answer = serde_json::from_str(&body).expect("JSON");
        status == 200
            && answer["total"]["calls"] == expected.calls
            && answer["unread"]["raw_records"] == 0
            && answer["unread"]["pending"] == false
    });
    assert!(ready, "expected {expected:?}, got {answer}");
    let total = &answer["total"];
    let tokens = expected.tokens;
    assert_eq!(total["input_uncached"], tokens.input_uncached);
    assert_eq!(total["cache_read"], tokens.cache_read);
    assert_eq!(total["cache_write_5m"], tokens.cache_write_5m);
    assert_eq!(total["cache_write_1h"], tokens.cache_write_1h);
    assert_eq!(total["cache_write_unspecified"], 0);
    assert_eq!(total["output"], tokens.output);
    assert_eq!(total["output_reasoning"], expected.reasoning);
    assert_eq!(total["unpriced_line_count"], 0);
    let nanos = expected.cost_nano_usd;
    assert_eq!(
        total["cost_usd"],
        format!(
            "{}.{:09}000000",
            nanos / 1_000_000_000,
            nanos % 1_000_000_000
        )
    );
    answer["table"]
        .as_str()
        .expect("decimal")
        .parse()
        .expect("number")
}

fn check_metrics(written: &Written, expected: Totals, table: u64) {
    let metric = |id: &str, group: &str| {
        let answer = written.site.api(&format!(
            "/api/v0/metrics/{id}?{MONTH}&group_by={group}&table={table}"
        ));
        assert_eq!(answer["table"], table.to_string());
        answer["series"]
            .as_array()
            .expect("series")
            .iter()
            .map(|series| {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "the invented metrics are exact integers below 2^53"
                )]
                let value = series["points"][0]["values"][0].as_f64().expect("a number") as u64;
                value
            })
            .sum::<u64>()
    };
    assert_eq!(metric("usage.calls", ""), expected.calls);
    assert_eq!(metric("usage.coverage", "status"), expected.calls);
    assert_eq!(metric("usage.unpriced_tokens", ""), 0);
    assert_eq!(
        metric("usage.sessions", ""),
        u64::try_from(written.totals.len()).expect("session count")
    );
    assert_eq!(
        metric("scry.tokens", "kind"),
        expected.tokens.prompt() + expected.tokens.output
    );
    assert_eq!(
        metric(
            "usage.session_cost_estimated",
            "session_id&group_by=billing_kind"
        ),
        expected.cost_nano_usd
    );
    assert_eq!(
        metric("scry.tokens", ""),
        expected.tokens.prompt() + expected.tokens.output
    );
    assert_eq!(
        metric("usage.cost_estimated", "billing_kind"),
        expected.cost_nano_usd
    );
}

#[test]
#[ignore = "needs the services"]
fn the_total_agrees_with_the_histories_even_when_only_a_fork_survives() {
    let mut written = Written {
        site: Site::new("usage-total"),
        texts: BTreeMap::new(),
        totals: BTreeMap::new(),
    };
    let mut expected = Totals::default();
    let mut number = 0;
    for (troubles, seed) in [(&[][..], 1), (&[Trouble::Fork][..], 2)] {
        for harness in Harness::ALL {
            let history = History::invent(harness, troubles, seed);
            for file in &history.files {
                written.append(harness, &file.path, &file.bytes, &file.bytes);
            }
            written.expect(harness, &history);
            for totals in history.totals().into_values() {
                expected += totals;
            }
        }
        written.site.start();
        written.wait_until_read();
        written.wait_for_totals("ordinary sessions and forks with their originals");
        let next = check_total(&written.site, expected);
        check_metrics(&written, expected, next);
        assert!(next > number);
        number = next;
        written.site.kill();
    }
    // The line view drops marked copies. Without the original those calls survive only in
    // the fork's list, which also names the session that first made each request.
    let harness = Harness::ClaudeCode;
    let mut history = History::invent(harness, &[Trouble::Fork], 3);
    let [_, fork] = history.files.as_slice() else {
        panic!("original and fork")
    };
    written.append(harness, &fork.path, &fork.bytes, &fork.bytes);
    for totals in history.totals().into_values() {
        expected += totals;
    }
    history.calls.retain(|call| call.file == 1);
    written.expect(harness, &history);
    let mut line_totals = Totals::default();
    for &totals in written.totals.values() {
        line_totals += totals;
    }
    written.site.start();
    written.wait_until_read();
    written.wait_for_totals("the line view has only the fork's own replies");
    assert_eq!(line_totals.calls + 3, expected.calls);
    let next = check_total(&written.site, expected);
    assert!(next > number);
    check_metrics(&written, expected, next);
    // A running total rises across midnight by 1,005 tokens that no reply lists.
    let model = "claude-haiku-5-5";
    let total = |input: u32| {
        json!({"type": "cost-state", "sessionId": "rise", "startTime": 1_787_227_200_000_u64,
            "modelUsage": {(model): {"inputTokens": input, "outputTokens": 100}}})
    };
    let lines = [
        json!({"type": "assistant", "sessionId": "rise", "timestamp": "2026-08-20T12:00:00Z",
            "uuid": "one", "requestId": "one", "message": {"id": "one", "model": model,
            "stop_reason": "end_turn", "content": [],
            "usage": {"input_tokens": 1000, "output_tokens": 100}}}),
        total(1000),
        json!({"type": "system", "sessionId": "rise", "timestamp": "2026-08-21T12:00:00Z"}),
        total(2005),
    ]
    .map(|line| line.to_string());
    let lines = lines.join("\n") + "\n";
    let path = Path::new("projects/-work-demo/rise.jsonl");
    written.append(harness, path, lines.as_bytes(), lines.as_bytes());
    expected += Totals {
        calls: 1,
        tokens: Tokens {
            input_uncached: 2005,
            output: 100,
            ..Tokens::default()
        },
        reasoning: 0,
        cost_nano_usd: 2005 * 100 + 100 * 500,
    };
    written.wait_until_read();
    assert!(check_total(&written.site, expected) > next);
    check_report(&written.site, expected, 1005);
    // The command leaves out what an agent wrote in the last ten minutes.
    for path in written.texts.keys() {
        let file = OpenOptions::new()
            .append(true)
            .open(path)
            .expect("a session file");
        let written_at = file.metadata().and_then(|found| found.modified());
        file.set_modified(written_at.expect("a time") - Duration::from_hours(1))
            .expect("sets the time");
    }
    check_verify(&written.site, expected, 1005);
    assert!(written.site.stop().success());
}

/// `scry verify` finds the server's total in the files, with `unlisted` tokens in no call.
fn check_verify(site: &Site, expected: Totals, unlisted: u64) {
    let signed_out = http(site.port(7), "GET", "/api/v0/admin/verify", &[], "");
    assert_eq!(signed_out.expect("the admin listener answers").0, 401);
    let output = site
        .scry(&["verify", "--json"])
        .output()
        .expect("runs verification");
    assert!(output.status.success(), "{}", text(&output));
    let comparison: Value = serde_json::from_slice(&output.stdout).expect("verification JSON");
    assert_eq!(comparison["source"], "scry server");
    assert_eq!(comparison["scry"]["calls"], expected.calls);
    assert_eq!(
        comparison["scry"]["tokens"],
        expected.tokens.prompt() + expected.tokens.output
    );
    assert_eq!(comparison["scry"]["unlisted"], unlisted);
    assert_eq!(comparison["scry"], comparison["separate"]);
}

/// `scry report` reads the same files to the same total and days as the server, and both leave
/// `undated` tokens out of every day.
fn check_report(site: &Site, expected: Totals, undated: u64) {
    let output = site
        .scry(&["report", "--all", "--json", "--time-zone", "UTC"])
        .output()
        .expect("runs the report");
    assert!(output.status.success(), "{}", text(&output));
    let report: Value = serde_json::from_slice(&output.stdout).expect("report JSON");
    let tokens = expected.tokens.prompt() + expected.tokens.output;
    assert_eq!(report["total"]["calls"], expected.calls);
    assert_eq!(report["total"]["tokens"], tokens);
    assert_eq!(report["undated"]["calls"], 0);
    assert_eq!(report["undated"]["tokens"], undated);
    let server = site.api(&format!(
        "/api/v0/usage/total?{MONTH}&bucket=1d&time_zone=UTC"
    ));
    assert_eq!(report["total"]["cost_usd"], server["total"]["cost_usd"]);
    let days: BTreeMap<_, u64> = server["days"]
        .as_array()
        .expect("days")
        .iter()
        .map(|day| {
            let count = |name: &str| day["total"][name].as_u64().expect("a count");
            let sum = count("input_uncached")
                + count("cache_read")
                + count("cache_write_5m")
                + count("cache_write_1h")
                + count("output");
            (day["day"].as_str().expect("a day").to_owned(), sum)
        })
        .collect();
    assert_eq!(days.values().sum::<u64>() + undated, tokens);
    let rows: BTreeMap<_, u64> = report["rows"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| {
            let day = row["name"].as_str().expect("a day").to_owned();
            (day, row["usage"]["tokens"].as_u64().expect("a count"))
        })
        .collect();
    assert_eq!(rows, days);
}
