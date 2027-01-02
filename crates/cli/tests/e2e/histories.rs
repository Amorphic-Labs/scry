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

    /// The rows `just verify-totals` compares `harness`'s files with.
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

    // `just verify-totals` finds nothing to tell either.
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

fn check_metrics(site: &Site, expected: Totals) {
    let metric = |id: &str, group: &str| {
        let answer = site.api(&format!("/api/v0/metrics/{id}?{MONTH}&group_by={group}"));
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
        check_metrics(&written.site, expected);
        let next = check_total(&written.site, expected);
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
    check_metrics(&written.site, line_totals);
    assert!(check_total(&written.site, expected) > number);
    assert!(written.site.stop().success());
}

/// How a session file comes to hold other content.
#[derive(Clone, Copy, Debug)]
enum Rewrite {
    /// Its second half is cut off.
    Shorten,
    /// Other content is written into it.
    InPlace,
    /// Another file takes its name.
    Rename,
}

/// A session file that gets other content.
struct Rewritten {
    harness: Harness,
    how: Rewrite,
    path: PathBuf,
    session: String,
    old: Vec<u8>,
    new: Vec<u8>,
    /// How many records scry must hold of it that no longer count.
    replaced: usize,
}

impl Rewritten {
    /// The only file of a history of `harness` with a last line of a kind scry doesn't know, and for
    /// [`Rewrite::Shorten`] its first half, else another history's only file under the same session
    /// id.
    fn invent(harness: Harness, how: Rewrite, seed: u64) -> Self {
        let [history, other] = [seed, seed + 500].map(|seed| History::invent(harness, &[], seed));
        let [file] = &*history.files else {
            panic!("a history without troubles is one file");
        };
        let session = &history.calls[0].session;
        let new = match how {
            Rewrite::Shorten => {
                let half = file.bytes.len() / 2;
                let line_end = file.bytes[half..].iter().position(|byte| *byte == b'\n');
                file.bytes[..=half + line_end.expect("a line ends")].to_vec()
            }
            Rewrite::InPlace | Rewrite::Rename => str::from_utf8(&other.files[0].bytes)
                .expect("JSON")
                .replace(&other.calls[0].session, session)
                .into_bytes(),
        };
        let unknown = json!({
            "type": "unknown", "sessionId": session, "timestamp": "2026-08-15T00:00:00Z",
        });
        Self {
            harness,
            how,
            path: file.path.clone(),
            session: session.clone(),
            old: [&*file.bytes, format!("{unknown}\n").as_bytes()].concat(),
            new,
            replaced: 0,
        }
    }

    /// Gives the file its new content.
    fn write(&mut self, written: &mut Written) {
        let path = written
            .site
            .dir
            .path()
            .join(self.harness.as_str())
            .join(&self.path);
        match self.how {
            Rewrite::Shorten => OpenOptions::new()
                .write(true)
                .open(&path)
                .and_then(|file| file.set_len(self.new.len() as u64))
                .expect("shortens the session file"),
            Rewrite::InPlace => fs::write(&path, &self.new).expect("rewrites the session file"),
            Rewrite::Rename => {
                let other = path.with_extension("tmp");
                fs::write(&other, &self.new).expect("writes the other file");
                fs::rename(&other, &path).expect("replaces the session file");
            }
        }
        written.texts.insert(path, self.new.clone());
        self.replaced = lines_read(&self.old);
    }
}

impl Written {
    /// Waits until scry counts what `files` hold now, each one's session says how many of its records
    /// no longer count, and the unknown line is listed as uncounted only while its file holds it.
    fn wait_for_new_content(&self, what: &str, files: &[Rewritten]) {
        let mut wrong = Vec::new();
        let is_right = poll(|| {
            wrong.clear();
            for harness in Harness::ALL {
                let root = self.site.dir.path().join(harness.as_str());
                let held = self.texts.iter().filter_map(|(path, bytes)| {
                    Some(HistoryFile {
                        path: path.strip_prefix(&root).ok()?.to_owned(),
                        bytes: bytes.clone(),
                    })
                });
                let stored = self.stored_calls(harness);
                let files = CountedFiles::of(harness, held);
                let comparison = Comparison::new(&files, &stored, DateTime::<Utc>::MAX_UTC);
                wrong.extend(
                    comparison
                        .partings
                        .iter()
                        .map(|parting| format!("{parting:?}")),
                );
            }
            for file in files {
                let Rewritten {
                    harness,
                    how,
                    session,
                    replaced,
                    ..
                } = file;
                let id = stored_id(*harness, session);
                // Its page may come after its calls.
                let (_, detail) = http(
                    self.site.port(5),
                    "GET",
                    &format!("/api/v0/sessions/{id}"),
                    &[("Authorization", self.site.authorization())],
                    "",
                )
                .expect("the API answers");
                let detail: Value = serde_json::from_str(&detail).expect("JSON");
                let uncounted = format!("/api/v0/uncounted?{MONTH}&session_id={id}");
                let uncounted = &self.site.api(&uncounted)["record_count"];
                let count = &detail["replaced_record_count"];
                if count != replaced || *uncounted != u64::from(*replaced == 0) {
                    wrong.push(format!(
                        "{harness:?} {how:?}: {count} replaced, not {replaced}; {uncounted} uncounted"
                    ));
                }
            }
            let queued = &self.site.api("/api/v0/pipeline/links")["units_queued"];
            if *queued != 0 {
                wrong.push(format!("{queued} units queued"));
            }
            wrong.is_empty()
        });
        assert!(is_right, "{what}: {wrong:#?}");
    }
}

#[test]
#[ignore = "needs the services"]
fn a_rewritten_files_old_content_no_longer_counts() {
    let mut written = Written {
        site: Site::new("rewrites"),
        texts: BTreeMap::new(),
        totals: BTreeMap::new(),
    };
    let ways = [Rewrite::Shorten, Rewrite::InPlace, Rewrite::Rename];
    let mut files: Vec<Rewritten> = (2_000..2_012)
        .zip(Harness::ALL.into_iter().cycle())
        .zip(ways.into_iter().flat_map(|how| [how; 2]).cycle())
        .map(|((seed, harness), how)| Rewritten::invent(harness, how, seed))
        .collect();
    for file in &files {
        written.append(file.harness, &file.path, &file.old, &file.old);
    }
    written.site.start();
    written.wait_until_read();
    written.wait_for_new_content("before any rewrite", &files);

    // Half of them are rewritten while scry runs, the rest while it is down.
    for file in &mut files[..6] {
        file.write(&mut written);
    }
    written.wait_for_new_content("after the rewrites while scry ran", &files);
    written.site.kill();
    for file in &mut files[6..] {
        file.write(&mut written);
    }
    written.site.start();
    written.wait_for_new_content("after the rewrites while scry was down", &files);

    written.site.replay();
    written.wait_for_new_content("after a replay", &files);
    assert!(written.site.stop().success());
}
