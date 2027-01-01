//! Invented histories, read by the tailers and mapped by the harnesses' normalizers: whatever order
//! and pieces their files come in, each session keeps its calls and tokens, and each call its model
//! and day, which its cost shows.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::DateTime;
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use opentelemetry_proto::tonic::common::v1::{KeyValue, any_value};
use scry_harness_claude_code::ClaudeCode;
use scry_harness_codex::Codex;
use scry_known_totals::{
    Harness as HarnessName, History, MISCOUNTED, Model, Random, Tokens, Totals, Trouble,
    is_miscounted,
};
use scry_pipeline::{Normalizer, RawLog, RawRecord, RawSignal, envelope, test_util};
use scry_schema::{CoreRow, EventId, HarnessKind, HostId, ModelId, NativeId, Owner, SessionId};

use super::*;
use crate::envelope::{AgentAttributes, Envelope};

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
            for row in test_util::rows(&normalizers, record) {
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
                CountedCall {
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
                calls: 1,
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
    let tailers =
        Tailer::for_harnesses(&harnesses(), &roots(home), &cursors, &sink, &held, 64, None);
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
                // The collector stores other bytes as text that is no JSON.
                other => format!("{other:?}"),
            };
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
                    timestamp: DateTime::UNIX_EPOCH,
                    event_name: String::new(),
                    body,
                    attributes: texts(&log.attributes),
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
fn mixed_histories(harness: HarnessName, seeds: std::ops::Range<u64>) -> Vec<Mixed> {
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
        for Mixed {
            harness,
            seed,
            history,
        } in &histories
        {
            for (session, expected) in expected(*harness, history) {
                let troubles = &history.troubles;
                assert_eq!(
                    totals.get(&session).copied().map(compared),
                    Some(compared(expected)),
                    "{harness:?}, seed {seed}, {troubles:?}: {how}"
                );
            }
        }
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
    // later turn's can name another model.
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
