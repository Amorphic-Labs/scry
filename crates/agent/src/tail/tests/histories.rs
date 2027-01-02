//! Invented histories, read by the tailers and mapped by the harnesses' normalizers: whatever order
//! and pieces their files come in and whatever damage they take, each session keeps its calls and
//! tokens, and each call its model and day, which its cost shows. `crates/cli/tests/e2e/histories.rs`
//! reads them into the stores, where scry's own prices apply.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasher as _, Hasher as _, RandomState};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::DateTime;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{KeyValue, any_value};
use scry_harness_claude_code::ClaudeCode;
use scry_harness_codex::Codex;
use scry_known_totals::{
    CountedFiles, Harness as HarnessName, History, HistoryFile, MISCOUNTED, Model, Random, Tokens,
    Totals, Trouble, is_miscounted,
};
use scry_pipeline::{Normalizer, RawLog, RawRecord, RawSignal, envelope, test_util};
use scry_schema::{
    CoreRow, EventId, HarnessKind, HostId, ModelId, NativeId, Owner, SessionId,
    USAGE_SOURCE_ATTRIBUTE, UsageSource,
};

use super::*;
use crate::envelope::{AgentAttributes, Envelope};

mod counters;
mod damage;
mod lists;
mod odd_files;
mod orders;

fn harnesses() -> Vec<Arc<dyn Harness>> {
    vec![Arc::new(ClaudeCode::default()), Arc::new(Codex::default())]
}

/// The normalizers that write calls: each harness's conversation readers. Its tools' readers parse
/// every line again and write none.
fn normalizers() -> Vec<Box<dyn Normalizer>> {
    harnesses()
        .iter()
        .flat_map(|harness| harness.normalizers())
        .filter(|normalizer| normalizer.id().as_str().contains(".conversation."))
        .collect()
}

/// Where each harness's folder is under a home.
const fn folder(harness: HarnessName) -> &'static str {
    match harness {
        HarnessName::ClaudeCode => ".claude",
        HarnessName::Codex => ".codex",
    }
}

/// One scry reading one home: its tailers, and the records it has read so far.
struct Import {
    home: tempfile::TempDir,
    tailers: Vec<Tailer>,
    lines: mpsc::Receiver<Line>,
    envelope: Envelope,
    records: Vec<RawRecord>,
}

impl Import {
    fn new() -> Self {
        let home = tempfile::tempdir().expect("tempdir");
        let (tailers, lines) = tailers(home.path());
        let tenant = crate::tests::TENANT.parse().expect("a valid tenant");
        let host = HostId::from_uuid(uuid::Uuid::nil());
        Self {
            envelope: Envelope::new(tenant, host, &harnesses(), AgentAttributes::default()),
            home,
            tailers,
            lines,
            records: Vec::new(),
        }
    }

    /// Adds `bytes` to the end of the file at `path` under `harness`'s folder.
    fn write(&self, harness: HarnessName, path: &Path, bytes: &[u8]) {
        let path = self.home.path().join(folder(harness)).join(path);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("creates");
        let mut file = std::fs::File::options()
            .create(true)
            .append(true)
            .open(path)
            .expect("opens");
        std::io::Write::write_all(&mut file, bytes).expect("writes");
    }

    fn write_history(&self, harness: HarnessName, history: &History) {
        for file in &history.files {
            self.write(harness, &file.path, &file.bytes);
        }
    }

    /// Reads what the files hold beyond what was read.
    async fn read(&mut self) {
        for tailer in &mut self.tailers {
            for line in poll_lines(tailer, &mut self.lines, |_| {}).await {
                self.records.extend(records(&self.envelope.wrap(&[line])));
            }
        }
    }

    /// Starts over with no cursor, as after the cursor file was lost.
    fn forget_cursors(&mut self) {
        (self.tailers, self.lines) = tailers(self.home.path());
    }

    /// The counted calls, by the rule `scry_query::call_lines_insert_sql` applies in the stores:
    /// the first row stored under an id stays, a call with iterations counts as them, and a call's
    /// output is its row's, else its end's.
    fn calls(&self) -> Vec<CountedCall> {
        let normalizers = normalizers();
        let mut stored = HashSet::new();
        let (mut calls, mut ends) = (Vec::new(), HashMap::new());
        let mut iterations: HashMap<EventId, Vec<_>> = HashMap::new();
        for record in &self.records {
            for row in test_util::rows(&normalizers, &record.readable()) {
                if !stored.insert((row.table(), row.header().event_id)) {
                    continue;
                }
                match row {
                    CoreRow::LlmCall(call) => calls.push(call),
                    CoreRow::ClaudeCodeLlmCallEnd(end) => {
                        ends.insert(end.header.event_id, (end.output, end.output_reasoning));
                    }
                    CoreRow::ClaudeCodeLlmCallIteration(line) => iterations
                        .entry(line.parent_event_id.into())
                        .or_default()
                        .push((line.model, line.tokens)),
                    _ => {}
                }
            }
        }
        calls
            .into_iter()
            .map(|call| {
                let id = call.header.event_id;
                let (output, reasoning) = ends.get(&id).copied().unwrap_or_default();
                let mut own = call.tokens;
                own.output = own.output.or(output);
                let model = call.served_model.or(call.requested_model);
                let lines = iterations.remove(&id);
                let (mut tokens, mut cost_nano_usd) = (Tokens::default(), 0);
                for (model, line) in lines.unwrap_or_else(|| vec![(model, own)]) {
                    let line = Tokens {
                        input_uncached: line.input_uncached.unwrap_or(0),
                        cache_read: line.cache_read.unwrap_or(0),
                        cache_write_5m: line.cache_write_5m.unwrap_or(0),
                        cache_write_1h: line.cache_write_1h.unwrap_or(0),
                        output: line.output.unwrap_or(0),
                    };
                    tokens += line;
                    cost_nano_usd += model.and_then(|model| asked(&model)).map_or(0, |model| {
                        model.cost_nano_usd(&line, call.header.ts.timestamp_millis())
                    });
                }
                let source = call.header.attributes.get(USAGE_SOURCE_ATTRIBUTE);
                let source: Option<UsageSource> =
                    source.map(|source| source.parse().expect("a source"));
                CountedCall {
                    is_call: source.is_none_or(UsageSource::is_call),
                    id: call.request_id,
                    session: call.step.session_id,
                    tokens,
                    reasoning: call.output_reasoning.or(reasoning).unwrap_or(0),
                    cost_nano_usd,
                }
            })
            .collect()
    }

    fn totals(&self) -> BTreeMap<SessionId, Totals> {
        let mut totals: BTreeMap<SessionId, Totals> = BTreeMap::new();
        for call in self.calls() {
            *totals.entry(call.session).or_default() += Totals {
                calls: u64::from(call.is_call),
                tokens: call.tokens,
                reasoning: call.reasoning,
                cost_nano_usd: call.cost_nano_usd,
            };
        }
        totals
    }
}

#[derive(Debug, PartialEq, Eq)]
struct CountedCall {
    /// Whether it is one call, rather than what a running total holds that no reading places.
    is_call: bool,
    /// What the store keeps as its request's id.
    id: NativeId,
    session: SessionId,
    tokens: Tokens,
    reasoning: u64,
    /// What its requests cost at the histories' prices, by the models and the time scry gives them.
    cost_nano_usd: u64,
}

/// The histories' model that scry names `id`; damage can leave any name.
fn asked(id: &ModelId) -> Option<Model> {
    Model::ALL
        .into_iter()
        .find(|model| model.as_str() == id.as_str())
}

fn tailers(home: &Path) -> (Vec<Tailer>, mpsc::Receiver<Line>) {
    let (_held_sender, held) = watch::channel(Held::default());
    let (_cursor_sender, cursors) = watch::channel(SavedCursors::default());
    let (sink, lines) = mpsc::channel(1024);
    let tailers = Tailer::for_harnesses(
        &harnesses(),
        &roots(home),
        &cursors,
        &sink,
        &held,
        &Options {
            open_files: 64,
            expiry: None,
            states: Arc::default(),
        },
    );
    (tailers, lines)
}

/// The records of `request` as a normalizer reads them back from the stores.
fn records(request: &ExportLogsServiceRequest) -> Vec<RawRecord> {
    let texts = |attributes: &[KeyValue]| -> BTreeMap<String, String> {
        attributes
            .iter()
            .filter_map(|attribute| {
                let text = match attribute.value.as_ref()?.value.as_ref()? {
                    any_value::Value::StringValue(text) => text.clone(),
                    any_value::Value::IntValue(number) => number.to_string(),
                    other => panic!("an attribute the agent doesn't write: {other:?}"),
                };
                Some((attribute.key.clone(), text))
            })
            .collect()
    };
    let mut records = Vec::new();
    for logs in &request.resource_logs {
        let resource = texts(&logs.resource.as_ref().expect("a resource").attributes);
        for log in logs.scope_logs.iter().flat_map(|scope| &scope.log_records) {
            let body = match log.body.as_ref().and_then(|body| body.value.as_ref()) {
                Some(any_value::Value::StringValue(text)) => text.clone(),
                // The collector stores bytes that are no UTF-8 as base64.
                Some(any_value::Value::BytesValue(bytes)) => STANDARD.encode(bytes),
                None if log
                    .attributes
                    .iter()
                    .any(|attr| attr.key == envelope::OVERSIZED) =>
                {
                    String::new()
                }
                other => panic!("a body the agent doesn't write: {other:?}"),
            };
            let attributes = texts(&log.attributes);
            records.push(RawRecord {
                block: 1,
                offset: 0,
                tenant_id: resource[envelope::TENANT_ID].parse().expect("a tenant"),
                stream: resource[envelope::STREAM].parse().expect("a stream"),
                host: resource[envelope::HOST].parse().ok(),
                harness_version: resource
                    .get(envelope::HARNESS_VERSION)
                    .and_then(|version| version.parse().ok()),
                resource: resource.clone(),
                signal: RawSignal::Log(RawLog {
                    // Hooks are timed by the receiver. File lines carry their own timestamps.
                    timestamp: if attributes.contains_key(envelope::HOOK_ID) {
                        DateTime::from_timestamp_nanos(
                            log.observed_time_unix_nano.try_into().expect("hook time"),
                        )
                    } else {
                        DateTime::UNIX_EPOCH
                    },
                    event_name: String::new(),
                    body,
                    attributes,
                    trace_id: None,
                    span_id: None,
                }),
            });
        }
    }
    records
}

/// scry's id of the session `harness` names `session`.
fn session_id(harness: HarnessName, session: &str) -> SessionId {
    let kind: HarnessKind = harness.as_str().parse().expect("a harness kind");
    let native: NativeId = session.parse().expect("a native id");
    SessionId::derive(Owner::Harness(&kind), &[&native])
}

/// Check every writer of a request, before deduplication could hide a second session claiming it.
#[test]
fn recorded_calls_belong_to_the_sessions_the_counter_found() {
    for (name, harness) in HarnessName::ALL.into_iter().zip(harnesses()) {
        assert_eq!(name.as_str(), harness.def().kind.as_str());
        let normalizers = harness.normalizers();
        let recordings = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../harnesses")
            .join(name.as_str())
            .join("tests/recordings");
        for scenario in test_util::recorded_scenarios(&recordings) {
            let files = test_util::recorded_files(&*harness, &scenario);
            let records: Vec<_> = files
                .iter()
                .flat_map(|file| file.records(&*harness))
                .collect();
            let mut writers = HashSet::new();
            for record in &records {
                for row in test_util::rows(&normalizers, record) {
                    if let CoreRow::LlmCall(call) = row {
                        writers.insert((call.request_id.to_string(), call.step.session_id));
                    }
                }
            }
            let files = files.into_iter().map(|file| HistoryFile {
                path: file.path,
                bytes: file.text.into_bytes(),
            });
            let counted = CountedFiles::of(name, files);
            lists::check_recording(name, &scenario, &records, &counted);
            for call in counted.calls {
                assert!(
                    writers.remove(&(call.id, session_id(name, &call.session))),
                    "{}",
                    scenario.display()
                );
            }
            let unmarked = ["2.1.302", "2.1.310", "2.1.316", "2.1.319", "2.1.325"]
                .iter()
                .any(|version| scenario.ends_with(Path::new(version).join("fork")));
            assert_eq!(
                writers.len(),
                usize::from(unmarked),
                "{}: {writers:?}",
                scenario.display()
            );
        }
    }
}

/// What `history`'s sessions add up to.
fn expected(harness: HarnessName, history: &History) -> BTreeMap<SessionId, Totals> {
    let totals = history.totals().into_iter();
    totals
        .map(|(session, totals)| (session_id(harness, session), totals))
        .collect()
}

/// What scry counts of `history` when that is wrong, its files read at once or each before the ones
/// it copies; `None` when both come out right.
async fn miscount(harness: HarnessName, history: &History) -> Option<String> {
    let mut whole = Import::new();
    whole.write_history(harness, history);
    whole.read().await;
    let mut reversed = Import::new();
    for file in history.files.iter().rev() {
        reversed.write(harness, &file.path, &file.bytes);
        reversed.read().await;
    }
    let expected = expected(harness, history);
    [whole.totals(), reversed.totals()]
        .into_iter()
        .find(|totals| *totals != expected)
        .map(|totals| format!("{totals:?} instead of {expected:?}"))
}

#[tokio::test]
async fn every_trouble_is_counted_right_or_listed_as_miscounted() {
    let alone = HarnessName::ALL.into_iter().flat_map(|harness| {
        let troubles = Trouble::of(harness).iter().map(std::slice::from_ref);
        troubles.map(move |trouble| (harness, trouble))
    });
    let together = MISCOUNTED
        .iter()
        .filter(|known| known.troubles.len() > 1)
        .map(|known| (known.harness, known.troubles));
    let plain = HarnessName::ALL.map(|harness| (harness, [].as_slice()));

    let mut wrong = Vec::new();
    for (harness, troubles) in alone.chain(together).chain(plain) {
        // Three seeds, so a trouble that only some numbers show isn't missed.
        let mut miscounted = None;
        for seed in 0..3 {
            let history = History::invent(harness, troubles, seed);
            miscounted = miscounted.or(miscount(harness, &history).await);
        }
        match (miscounted, is_miscounted(harness, troubles)) {
            (Some(totals), false) => wrong.push(format!("{harness:?} {troubles:?}: {totals}")),
            (None, true) => wrong.push(format!(
                "{harness:?} {troubles:?} is counted right now: take it off MISCOUNTED"
            )),
            (None, false) | (Some(_), true) => {}
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// One history of [`mixed_histories`].
struct Mixed {
    harness: HarnessName,
    seed: u64,
    history: History,
}

/// A history of `harness` for each of `seeds`, which one import can read side by side.
fn mixed_histories(harness: HarnessName, seeds: impl Iterator<Item = u64>) -> Vec<Mixed> {
    seeds
        .map(|seed| Mixed {
            harness,
            seed,
            history: History::mixed(harness, seed),
        })
        .collect()
}

#[tokio::test]
async fn totals_hold_however_the_files_arrive() {
    let histories: Vec<Mixed> = HarnessName::ALL
        .into_iter()
        .flat_map(|harness| mixed_histories(harness, 0..30))
        .collect();
    let assert_same = |import: &Import, how: &str, compared: fn(Totals) -> Totals| {
        let totals = import.totals();
        let counted = lists::from_records(import);
        for Mixed {
            harness,
            seed,
            history,
        } in &histories
        {
            for (session, expected) in expected(*harness, history) {
                let troubles = &history.troubles;
                assert_eq!(
                    counted.get(&session),
                    Some(&expected),
                    "call lists, {harness:?}, seed {seed}, {troubles:?}: {how}"
                );
                assert_eq!(
                    totals.get(&session).copied().map(compared),
                    Some(compared(expected)),
                    "{harness:?}, seed {seed}, {troubles:?}: {how}"
                );
            }
        }
        assert_eq!(counted.len(), totals.len(), "sessions, {how}");
        let sessions = histories.iter().map(|mixed| mixed.history.totals().len());
        assert_eq!(totals.len(), sessions.sum::<usize>(), "sessions, {how}");
    };
    let assert_totals = |import: &Import, how: &str| assert_same(import, how, |totals| totals);
    let mut random = Random::new(1);

    assert_totals(
        &in_another_order(&histories, &mut random).await,
        "in another order",
    );
    assert_totals(&in_pieces(&histories, &mut random).await, "in pieces");
    let mut twice = twice(&histories).await;
    assert_totals(&twice, "twice");

    // A replay maps the stored records again, here in an order of its own. It leaves out the cost,
    // since a line that repeats a running total counts as the call's own when it comes first, and a
    // later turn's can name another model. The call list knows the file offsets, so it can
    // check the costs too.
    let mut stored = std::mem::take(&mut twice.records);
    while !stored.is_empty() {
        let record = stored.swap_remove(random.index(stored.len()));
        twice.records.push(record);
    }
    assert_same(&twice, "after a replay", |totals| Totals {
        cost_nano_usd: 0,
        ..totals
    });
}

/// Reads each history's files one after the other, in an order of its own.
async fn in_another_order(histories: &[Mixed], random: &mut Random) -> Import {
    let mut import = Import::new();
    let mut unwritten: Vec<_> = histories
        .iter()
        .map(|mixed| {
            (
                mixed.harness,
                mixed.history.files.iter().collect::<Vec<_>>(),
            )
        })
        .collect();
    while !unwritten.is_empty() {
        for (harness, files) in &mut unwritten {
            let file = files.swap_remove(random.index(files.len()));
            import.write(*harness, &file.path, &file.bytes);
        }
        import.read().await;
        unwritten.retain(|(_, files)| !files.is_empty());
    }
    import
}

/// Reads every file as it grows, in pieces cut at any byte.
async fn in_pieces(histories: &[Mixed], random: &mut Random) -> Import {
    let mut import = Import::new();
    let mut unwritten: Vec<(HarnessName, &Path, &[u8])> = histories
        .iter()
        .flat_map(|mixed| {
            let files = mixed.history.files.iter();
            files.map(|file| (mixed.harness, &*file.path, &*file.bytes))
        })
        .collect();
    while !unwritten.is_empty() {
        for (harness, path, bytes) in &mut unwritten {
            let (piece, rest) = bytes.split_at(random.index(bytes.len()) + 1);
            import.write(*harness, path, piece);
            *bytes = rest;
        }
        import.read().await;
        unwritten.retain(|(_, _, bytes)| !bytes.is_empty());
    }
    import
}

/// Reads every file and a copy of it, in another project or compressed as Codex does, then all of
/// them again from their first line.
async fn twice(histories: &[Mixed]) -> Import {
    let mut import = Import::new();
    for mixed in histories {
        import.write_history(mixed.harness, &mixed.history);
    }
    import.read().await;
    for Mixed {
        harness, history, ..
    } in histories
    {
        for file in &history.files {
            match harness {
                HarnessName::ClaudeCode => {
                    let path = file.path.to_string_lossy();
                    let copy = path.replace("-work-demo", "-work-copy");
                    import.write(*harness, Path::new(&copy), &file.bytes);
                }
                HarnessName::Codex => {
                    let copy = file.path.with_added_extension("zst");
                    let compressed = zstd::encode_all(&*file.bytes, 0).expect("compresses");
                    import.write(*harness, &copy, &compressed);
                }
            }
        }
    }
    import.read().await;
    import.forget_cursors();
    import.read().await;
    import
}

/// The minimum number of changed files that must reach each reader.
const DAMAGED_FILES: usize = 5_000;

/// How many histories are damaged and read at once.
const BATCH: u64 = 25;

/// The variable that names the seed to start from, to see one failure again.
const DAMAGE_SEED: &str = "SCRY_DAMAGE_SEED";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_damaged_transcript_loses_only_the_replies_it_damages() {
    read_damaged(HarnessName::ClaudeCode).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_damaged_rollout_loses_only_the_replies_it_damages() {
    read_damaged(HarnessName::Codex).await;
}

fn first_seed(variable: &str) -> u64 {
    // Leave room for the rest of the run's seeds.
    std::env::var(variable).map_or_else(
        |_| RandomState::new().build_hasher().finish() >> 1,
        |seed| seed.parse().expect("a seed"),
    )
}

/// Reads damaged files of `harness`, other ones on each run: a failure names the seed that makes
/// its files again.
#[expect(
    clippy::print_stdout,
    reason = "the seed a failed run is repeated from"
)]
async fn read_damaged(harness: HarnessName) {
    let first_seed = first_seed(DAMAGE_SEED);
    println!("damaged files from {DAMAGE_SEED}={first_seed}");
    let mut read_files = 0;
    let mut seed = first_seed;
    while read_files < DAMAGED_FILES {
        // Four separate homes keep the same 100 histories in flight without sharing cursors.
        let mut batches = tokio::task::JoinSet::new();
        for _ in 0..4 {
            batches.spawn(damaged_batch(harness, seed));
            seed = seed.wrapping_add(BATCH);
        }
        let before = read_files;
        while let Some(batch) = batches.join_next().await {
            read_files += batch.expect("damage batch");
        }
        assert!(
            read_files > before,
            "no damaged files reached the reader, {DAMAGE_SEED}={first_seed}"
        );
    }
    assert!(
        read_files >= 5_000,
        "{harness:?}, {DAMAGE_SEED}={first_seed}"
    );
    println!("read {read_files} damaged files of {harness:?}");
}

async fn damaged_batch(harness: HarnessName, seed: u64) -> usize {
    let normalizers = normalizers();
    let mut import = Import::new();
    let mut histories =
        mixed_histories(harness, (0..BATCH).map(|offset| seed.wrapping_add(offset)));
    let mut originals = Vec::new();
    for Mixed {
        harness,
        seed,
        history,
    } in &mut histories
    {
        originals.push(history.files.clone());
        let mut random = Random::new(*seed);
        for file in &mut history.files {
            damage(&mut file.bytes, &mut random);
        }
        import.write_history(*harness, history);
    }
    import.read().await;
    let mut read_files = 0;
    let root = import.home.path().join(folder(harness));
    let mut by_file = HashMap::<_, Vec<_>>::new();
    for record in &import.records {
        let RawSignal::Log(log) = &record.signal else {
            panic!("a tailed line is a log record")
        };
        let path = Path::new(&log.attributes[envelope::FILE]);
        by_file.entry(path).or_default().push(record);
    }
    let listed = lists::damaged(&import);
    let counted = import.calls();
    for (damaged, originals) in histories.iter().zip(&originals) {
        damage::check(
            damaged.harness,
            damaged.seed,
            &damaged.history.files,
            || {
                for (file, original) in damaged.history.files.iter().zip(originals) {
                    if let Some(records) = by_file.remove(root.join(&file.path).as_path()) {
                        read_files += usize::from(file != original);
                        for record in records {
                            assert_no_row_from_half_a_line(&normalizers, record, damaged.seed);
                        }
                    }
                }
                assert_intact_calls_count_once(damaged, originals, [&listed, &counted]);
            },
        );
    }
    assert!(by_file.is_empty(), "records outside the invented histories");
    read_files
}

/// Damages `bytes` in one to three places.
fn damage(bytes: &mut Vec<u8>, random: &mut Random) {
    for _ in 0..=random.below(3) {
        let len = bytes.len();
        if len < 2 {
            return;
        }
        let at = random.index(len);
        let end = (at + 1 + random.index(2_000)).min(len);
        match random.below(7) {
            // The rest was never written.
            0 => bytes.truncate(at),
            // A piece is missing, or reads as zeros, as after a power cut.
            1 => drop(bytes.drain(at..end)),
            2 => bytes[at..end].fill(0),
            3 => {
                for _ in 0..=random.below(8) {
                    let at = random.index(len);
                    bytes[at] = random.next().to_le_bytes()[0];
                }
            }
            // Bytes that are no UTF-8, inside a line.
            4 => bytes.splice(at..at, [0xf0, 0x9f, 0xff]).for_each(drop),
            // A line of nothing but open brackets, as deep as a parser's stack.
            5 => {
                let start = line_start(bytes, at);
                let nested = [vec![b'['; 100_000], vec![b'\n']].concat();
                bytes.splice(start..start, nested).for_each(drop);
            }
            // Whole lines are written again, or moved, to somewhere else.
            _ => {
                let lines = line_start(bytes, at)..line_start(bytes, end);
                let moved = if random.below(2) == 0 {
                    bytes[lines].to_vec()
                } else {
                    bytes.drain(lines).collect()
                };
                let to = line_start(bytes, random.index(len));
                bytes.splice(to..to, moved).for_each(drop);
            }
        }
    }
}

/// The start of the line `at` is in, or of the last one when it is past the end.
fn line_start(bytes: &[u8], at: usize) -> usize {
    bytes[..at.min(bytes.len())]
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |newline| newline + 1)
}

/// A line that isn't JSON counts as malformed or under its kind's rule, never as what its first half
/// says.
fn assert_no_row_from_half_a_line(
    normalizers: &[Box<dyn Normalizer>],
    record: &RawRecord,
    seed: u64,
) {
    let record = record.readable();
    let RawSignal::Log(log) = &record.signal else {
        panic!("a tailed line is a log record")
    };
    if serde_json::from_str::<serde::de::IgnoredAny>(&log.body).is_err() {
        assert!(
            lists::read(&record).is_empty(),
            "{DAMAGE_SEED}={seed}: call list from half a line"
        );
        damage::check_malformed(normalizers, &record, seed);
        let rows = test_util::rows(normalizers, &record);
        assert!(
            rows.is_empty(),
            "{DAMAGE_SEED}={seed}: {rows:?} from {log:?}"
        );
    }
}

/// Asserts that `counted` holds each call whose lines the files of `damaged` still hold as
/// `originals` do, once, and in its own session.
fn assert_intact_calls_count_once(
    damaged: &Mixed,
    originals: &[HistoryFile],
    readers: [&[CountedCall]; 2],
) {
    let Mixed {
        harness,
        seed,
        history,
    } = damaged;
    let has = |trouble| history.troubles.contains(&trouble);
    let files = || history.files.iter().zip(originals).enumerate();
    // A Codex fork or forked subagent is known by lines before its own calls. While nothing else
    // tells, damage to those hides its calls and makes copied running totals count again, as does a
    // copied line written once more after them.
    let is_fork = |index: usize| {
        let first_line = originals[index].bytes.split(|byte| *byte == b'\n').next();
        first_line.is_some_and(|line| String::from_utf8_lossy(line).contains("forked_from_id"))
    };
    let can_hide = is_miscounted(*harness, &[Trouble::UnmarkedFork]);
    // A clock set back before the fork makes the copied turns look like its own. Their usage records
    // still name their thread, but a total that stands ahead of its record, in the fork or in its
    // original, counts apart from the other file's.
    let is_counted_from_totals = has(Trouble::OlderRelease) || has(Trouble::MissingUsageRecords);
    let can_repeat = is_miscounted(*harness, &[Trouble::ForkWithoutFirstLine])
        && files().any(|(index, (file, original))| {
            is_fork(index)
                && (has(Trouble::ClockStep) || is_counted_from_totals && file != original)
        });
    let changed: Vec<_> = files()
        .flat_map(|(_, (file, original))| &all_lines(file) - &all_lines(original))
        .map(String::from_utf8_lossy)
        .collect();
    for (index, (file, original)) in files() {
        let held = whole_lines(&file.bytes);
        for call in history.calls.iter().filter(|call| call.file == index) {
            let up_to_it = up_to_line(original, call.line);
            // A running total says what the lines before it make of it, a line of a run whose clock
            // stepped back is its own once an answer says so, and any other line says it itself.
            let needs_what_precedes = is_counted_from_totals
                || can_hide && is_fork(index)
                || has(Trouble::ClockStepInHeadlessRun) && index == 0;
            let is_held = if needs_what_precedes {
                file.bytes.starts_with(up_to_it)
            } else {
                held.contains(
                    &up_to_it[line_start(up_to_it, up_to_it.len() - 1)..up_to_it.len() - 1],
                )
            };
            if !is_held {
                continue;
            }
            // A changed line that still names the reply, by its call's id or by its message's, may
            // say something else of it, or leave it the other id. The reply's own line still counts.
            let message = message_id(up_to_it);
            let names = [Some(call.id.as_str()), message.as_deref()];
            let names_it = |text: &str| names.iter().flatten().any(|name| text.contains(name));
            let ambiguous = changed.iter().any(|line| names_it(line));
            let total = format!("/{}", call.id);
            let own = session_id(*harness, &call.session);
            let tokens = call.tokens();
            for counted in readers {
                if ambiguous {
                    let is_counted = counted
                        .iter()
                        .any(|counted| counted.is_call && names_it(counted.id.as_str()));
                    assert!(
                        is_counted,
                        "{harness:?}, {DAMAGE_SEED}={seed}: {call:?} isn't counted"
                    );
                    continue;
                }
                // A reply without an id of its own goes by all its running totals, the last of which is
                // the call's id here.
                let sessions: Vec<SessionId> = counted
                    .iter()
                    .filter(|counted| {
                        counted.is_call
                            && (counted.id.as_str() == call.id
                                || counted.id.as_str().ends_with(&total))
                            && (counted.tokens, counted.reasoning) == (tokens, call.reasoning)
                    })
                    .map(|counted| counted.session)
                    .collect();
                let is_right = match sessions.as_slice() {
                    [session] => *session == own,
                    sessions => {
                        let in_own = sessions.iter().filter(|session| **session == own).count();
                        can_repeat && in_own == 1
                    }
                };
                assert!(
                    is_right,
                    "{harness:?}, {DAMAGE_SEED}={seed}, {:?}: {call:?} counts in {sessions:?}",
                    history.troubles
                );
            }
        }
    }
}

/// The id of the message the last line of `bytes` holds, if it is one of Claude Code's.
fn message_id(bytes: &[u8]) -> Option<String> {
    let line = bytes.strip_suffix(b"\n")?;
    let line = &line[line_start(line, line.len())..];
    let line: serde_json::Value = serde_json::from_slice(line).ok()?;
    Some(line.pointer("/message/id")?.as_str()?.to_owned())
}

/// The bytes of `file` up to the end of its line `number`, counted from 1.
fn up_to_line(file: &HistoryFile, number: usize) -> &[u8] {
    let lines = file.bytes.split_inclusive(|byte| *byte == b'\n');
    &file.bytes[..lines.take(number).map(<[u8]>::len).sum()]
}

/// The lines of `file`, its last one too when that has no newline.
fn all_lines(file: &HistoryFile) -> HashSet<&[u8]> {
    file.bytes.split(|byte| *byte == b'\n').collect()
}

/// The lines of `bytes` that end with a newline, without it.
fn whole_lines(bytes: &[u8]) -> HashSet<&[u8]> {
    bytes
        .split_inclusive(|byte| *byte == b'\n')
        .filter_map(|line| line.strip_suffix(b"\n"))
        .collect()
}
