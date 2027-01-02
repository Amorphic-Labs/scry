//! Random histories of session files that grow, shrink, are rewritten, replaced, moved, compressed
//! and deleted, under an agent that restarts, dies and loses what it knew. Each line holds one
//! counted id, so what scry counts of what the agent sent ([`Replacement`]) can be told from what
//! the files hold: never less, and no more where nothing was in doubt.

use std::collections::{BTreeMap, BTreeSet};

use chrono::DateTime;
use scry_known_totals::Random;
use scry_pipeline::{ClosedReading, HostReading, RawLog, RawSignal, Replacement};

use super::readings::Machine;
use super::*;
use crate::tail::unix_nanos_now;

/// The variable that names the seed to start from, to see one failure again.
const SEED: &str = "SCRY_REWRITE_SEED";

/// The variable that says how many histories to play.
const HISTORIES: &str = "SCRY_REWRITE_HISTORIES";

/// How many agents run at once: each holds a few sockets and files.
const AT_ONCE: usize = 24;

/// What can happen next, the likelier ones more than once. One that can't be done now waits until the
/// agent read everything, or starts an agent where none runs.
const ACTIONS: [&str; 18] = [
    "append",
    "append",
    "append",
    "shorten",
    "rewrite",
    "replace",
    "move",
    "delete",
    "compress",
    "create",
    "stop",
    "kill",
    "lose state",
    "put back",
    "put back",
    "wait",
    "wait",
    "wait",
];

/// The ids lines hold, each with its session.
type Ids = BTreeMap<u64, char>;

/// What is known of a file on the disk.
#[derive(Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each can hold with each other"
)]
struct File {
    /// What its earlier contents held that may still count.
    stale: Ids,
    /// The sessions its content had once it was written anew and held a whole line, which may name
    /// none. One that came later may have come after the reading was closed.
    sessions: Option<BTreeSet<char>>,
    /// What it held when the agent last read all of it.
    known: Ids,
    /// Its whole lines when the agent last read it with an unfinished one after them. Cut back to
    /// them it gives no new line, and only one closes a reading.
    cut: Vec<u8>,
    /// Whether the agent may have sent lines of it that it no longer knows of.
    is_doubted: bool,
    /// Whether the agent lost its cursor since it last read it. The lines it sends next can have the
    /// name of ones it sent before, so no one can tell which of them are the old ones.
    is_forgotten: bool,
    /// Whether the agent read all of it since it last changed.
    is_read: bool,
    /// Whether it was moved, which a saved cursor may not know.
    is_moved: bool,
    /// Whether it came back and the agent didn't read it since.
    is_back: bool,
}

struct World {
    machine: Machine,
    random: Random,
    files: BTreeMap<PathBuf, File>,
    /// The names of the replaced files that can come back: each has a second name that no harness
    /// reads.
    replaced: BTreeSet<PathBuf>,
    /// What was ever replaced.
    gone: Ids,
    /// What deleted files held, which keeps counting.
    kept: Ids,
    /// What files held that were deleted while no agent ran, which keeps counting unless another
    /// file takes the name before one runs.
    unseen: BTreeMap<PathBuf, Ids>,
    /// What may count or not.
    doubted: Ids,
    /// Whether an agent started without the cursors of the one before it.
    has_lost_cursors: bool,
    /// Where every line so far ended. A file with a line's end just where an agent stopped looks as
    /// if it had only grown, and one that ends there as if nothing had changed.
    ends: BTreeSet<usize>,
    next_id: u64,
    /// When each agent started, and how far its clock stood from the true time.
    clocks: Vec<(u64, i64)>,
    /// The cursors an agent left when it stopped.
    saved: Option<Vec<u8>>,
    log: Vec<String>,
}

fn held(path: &Path) -> Ids {
    let bytes = std::fs::read(path).expect("reads");
    let bytes = if is_zst(path) {
        zstd::decode_all(&*bytes).expect("decompresses")
    } else {
        bytes
    };
    bytes
        .split(|&byte| byte == b'\n')
        .filter_map(id_of)
        .collect()
}

fn id_of(line: &[u8]) -> Option<(u64, char)> {
    let line: serde_json::Value = serde_json::from_slice(line).ok()?;
    Some((
        line["id"].as_u64()?,
        line["session"].as_str()?.chars().next()?,
    ))
}

fn is_zst(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "zst")
}

impl World {
    async fn new(seed: u64) -> Self {
        let mut world = Self {
            machine: Machine::empty().await,
            random: Random::new(seed),
            files: BTreeMap::new(),
            replaced: BTreeSet::new(),
            gone: Ids::new(),
            kept: Ids::new(),
            unseen: BTreeMap::new(),
            doubted: Ids::new(),
            has_lost_cursors: false,
            ends: BTreeSet::new(),
            next_id: 0,
            clocks: Vec::new(),
            saved: None,
            log: Vec::new(),
        };
        for folder in ["transcripts", "archive"] {
            std::fs::create_dir(world.machine.home.path().join(folder)).expect("creates");
        }
        world.start(0).await;
        world
    }

    fn is_running(&self) -> bool {
        self.machine.agent.is_some()
    }

    async fn start(&mut self, clock: i64) {
        self.log
            .push(format!("start {}", clock / 3_600_000_000_000));
        self.clocks.push((unix_nanos_now(), clock));
        self.machine.start_agent().await;
    }

    /// `path` as the log names it.
    fn name(&self, path: &Path) -> String {
        let name = path.strip_prefix(self.machine.home.path());
        name.expect("in it").display().to_string()
    }

    /// Every name a file that isn't compressed can have.
    fn names(&self) -> Vec<PathBuf> {
        let home = self.machine.home.path();
        ["transcripts", "archive"]
            .iter()
            .flat_map(|folder| ["a.jsonl", "b.jsonl"].map(|name| home.join(folder).join(name)))
            .collect()
    }

    /// One of the files that exist, a compressed one only if `any`.
    fn pick(&mut self, any: bool) -> Option<PathBuf> {
        let files: Vec<PathBuf> = (self.files.keys())
            .filter(|path| any || !is_zst(path))
            .cloned()
            .collect();
        (!files.is_empty()).then(|| files[self.random.index(files.len())].clone())
    }

    /// `first` lines made now, then `rest`, from byte `from` of a file. No line of them ends where
    /// another ever did, with or without its newline.
    fn lines(&mut self, from: usize, first: u64, rest: &str) -> String {
        let new: Vec<String> = (0..first)
            .map(|_| {
                self.next_id += 1;
                let session = if self.random.below(5) == 0 { 'b' } else { 'a' };
                let id = self.next_id;
                format!("{{\"pad\":\"\",\"session\":\"{session}\",\"id\":{id}}}\n")
            })
            .collect();
        let text = new.concat() + rest;
        // The first line is padded until each ends somewhere new.
        let mut ends: Vec<usize> = (text.match_indices('\n'))
            .map(|(at, _)| from + at + 1)
            .collect();
        let mut pad = String::from("\"pad\":\"");
        while (ends.iter()).any(|end| self.ends.contains(end) || self.ends.contains(&(end - 1))) {
            pad.push('-');
            for end in &mut ends {
                *end += 1;
            }
        }
        self.ends.extend(ends);
        text.replacen("\"pad\":\"", &pad, 1)
    }

    /// Whether an agent may have read a file up to byte `at`: a line's end, or its newline.
    fn is_end(&self, at: usize) -> bool {
        self.ends.contains(&at) || self.ends.contains(&(at + 1))
    }

    /// What `path` may hold next: some of its first lines, some new ones and some of its last.
    fn rewritten(&mut self, path: &Path) -> String {
        let old = std::fs::read_to_string(path).expect("reads");
        let lines: Vec<&str> = (old.split_inclusive('\n'))
            .filter(|line| line.ends_with('\n'))
            .collect();
        let (kept, rest) = match self.random.below(3) {
            0 => (self.random.index(lines.len() + 1), lines.len()),
            1 => (0, self.random.index(lines.len() + 1)),
            _ => (0, lines.len()),
        };
        let kept: String = lines[..kept].concat();
        let rest: String = lines[rest..].concat();
        let first = self.random.below(4) + u64::from(!rest.is_empty());
        let new = self.lines(kept.len(), first, &rest);
        if first == 0 { kept } else { kept + &new }
    }

    /// Notes that the content of the file at `path` is about to go.
    fn replace(&mut self, path: &Path) {
        let old = held(path);
        let file = self.files.entry(path.to_owned()).or_default();
        self.gone.extend(&old);
        file.stale.extend(old);
        file.sessions = None;
        let is_known = std::mem::take(&mut file.is_read) || !file.is_moved;
        file.is_moved = false;
        if file.is_doubted || !is_known {
            self.doubted.append(&mut file.stale);
        }
        file.is_doubted = file.is_forgotten;
    }

    /// Notes that the file at `path` was written.
    fn wrote(&mut self, path: &Path) {
        let text = std::fs::read(path).expect("reads");
        let file = self.files.entry(path.to_owned()).or_default();
        if file.sessions.is_none() && matches!(text.last(), Some(b'\n' | b'}')) {
            file.sessions = Some(held(path).into_values().collect());
        }
    }

    /// Notes that no agent can tell what was sent of the files as they are.
    fn doubt(&mut self) {
        for file in self.files.values_mut() {
            file.is_doubted = true;
            self.doubted.append(&mut file.stale);
        }
    }

    /// Ends the agent, if one runs.
    async fn stop(&mut self, kills: bool) {
        if !self.is_running() {
            return;
        }
        if kills {
            self.machine.kill_agent().await;
        } else {
            self.machine.stop_agent().await;
        }
        for file in self.files.values_mut() {
            file.is_doubted |= file.is_moved;
            // A killed one saved no cursor for the lines it sent last.
            file.is_forgotten |= kills && !file.is_read;
            // The next agent reads a file again whose reading it finds open.
            file.cut.clear();
        }
        // Lines it sent and didn't save a cursor for.
        if !self.files.values().all(|file| file.is_read) {
            self.doubt();
        }
    }

    fn cursor_file(&self) -> PathBuf {
        self.machine.state.path().join(CURSOR_FILE)
    }

    /// Changes one thing.
    async fn step(&mut self) {
        // In place only where no read is under way: one that holds both contents is today's limit.
        let can_write = |file: &File, world: &Self| file.is_read || !world.is_running();
        let action = ACTIONS[self.random.index(ACTIONS.len())];
        let Some(path) = self.pick(action == "delete") else {
            return self.create();
        };
        self.log.push(format!("{action} {}", self.name(&path)));
        match action {
            "append" => {
                let old = std::fs::read(&path).expect("reads");
                let is_ended = old.last().is_none_or(|&byte| byte == b'\n');
                let from = old.len() + usize::from(!is_ended);
                let count = 1 + self.random.below(3);
                let mut new = self.lines(from, count, "");
                let len = new.len() - 4;
                if self.random.below(6) == 0 && !self.is_end(from + len) {
                    new.truncate(len);
                }
                append(&path, &format!("{}{new}", if is_ended { "" } else { "\n" }));
                self.files.entry(path.clone()).or_default().is_read = false;
                self.wrote(&path);
            }
            "shorten" if can_write(&self.files[&path], self) => {
                let old = std::fs::read(&path).expect("reads");
                let len = self.random.index(old.len() + 1);
                let is_in_line = |at: usize| old.get(at).is_some_and(|&byte| byte != b'\n');
                if len > 0 && is_in_line(len - 1) && is_in_line(len) && self.is_end(len) {
                    return;
                }
                self.replace(&path);
                let file = std::fs::OpenOptions::new().write(true).open(&path);
                file.expect("opens").set_len(len as u64).expect("shortens");
                self.wrote(&path);
            }
            "rewrite" if can_write(&self.files[&path], self) => {
                let new = self.rewritten(&path);
                self.replace(&path);
                std::fs::write(&path, new).expect("rewrites");
                self.wrote(&path);
            }
            "replace" => {
                let new = self.rewritten(&path);
                self.replace(&path);
                let copy = path.with_extension("tmp");
                std::fs::write(&copy, new).expect("writes");
                let old = path.with_extension("old");
                if self.random.below(2) == 0 && !old.exists() {
                    std::fs::hard_link(&path, old).expect("links");
                    self.replaced.insert(path.clone());
                }
                std::fs::rename(copy, &path).expect("replaces");
                self.wrote(&path);
            }
            "move" => self.rename(&path),
            "delete" => self.delete(&path).await,
            "compress" => {
                let compressed = path.with_extension("jsonl.zst");
                if !compressed.exists() {
                    let text = std::fs::read_to_string(&path).expect("reads");
                    let copy = path.with_extension("tmp");
                    std::fs::write(&copy, compress(&text)).expect("writes");
                    std::fs::rename(copy, &compressed).expect("compresses");
                    std::fs::remove_file(&path).expect("removes");
                    self.doubted
                        .extend(self.files.remove(&path).expect("known").stale);
                    self.files.insert(compressed, File::default());
                }
            }
            "create" => self.create(),
            "stop" | "kill" if self.is_running() => self.stop(action == "kill").await,
            "lose state" if !self.is_running() && self.forget_replaced() => self.lose_state(),
            "put back" if !self.replaced.is_empty() => self.put_back(),
            _ if self.is_running() => {
                self.settle().await;
                self.log.push("settled".into());
            }
            _ => {
                // An hour ahead, or behind, of the agent before it.
                let clock = self.clocks.last().expect("one ran").1;
                let mut change = [0, 0, 0, 0, 1, -1][self.random.index(6)];
                if change < 0 && !self.forget_replaced() {
                    change = 0;
                }
                if change < 0 {
                    self.doubt();
                }
                self.start(clock + change * 3_600_000_000_000).await;
            }
        }
    }

    /// Begins a session in a file of a name that has none.
    fn create(&mut self) {
        let free: Vec<PathBuf> = (self.names().into_iter())
            .filter(|name| !self.files.contains_key(name))
            .collect();
        if free.is_empty() {
            return;
        }
        let path = free[self.random.index(free.len())].clone();
        self.log.push(format!("create {}", self.name(&path)));
        let count = 1 + self.random.below(4);
        let text = self.lines(0, count, "");
        self.free(&path);
        append(&path, &text);
        self.files.insert(path, File::default());
    }

    /// Notes that a file takes the name `path`, perhaps before an agent saw it without one.
    fn free(&mut self, path: &Path) {
        self.doubted
            .extend(self.unseen.remove(path).unwrap_or_default());
    }

    /// Moves the file at `path` to another name, over the file that has it.
    fn rename(&mut self, path: &Path) {
        let names = self.names();
        let to = names[self.random.index(names.len())].clone();
        if to == path {
            return;
        }
        self.log.push(format!("to {}", self.name(&to)));
        if self.files.contains_key(&to) {
            self.replace(&to);
        }
        self.free(&to);
        let is_empty = held(path).is_empty();
        std::fs::rename(path, &to).expect("moves");
        let mut file = self.files.remove(path).expect("known");
        let was_waiting = !std::mem::take(&mut file.is_read) || is_empty;
        file.is_moved = true;
        // Whoever looks for what it replaced, or how it ends, finds no file under its old name.
        self.doubted.append(&mut file.stale);
        if let Some(replaced) = self.files.remove(&to) {
            file.stale = replaced.stale;
            file.sessions = (!is_empty).then(|| held(&to).into_values().collect());
            if was_waiting && self.is_running() && path.parent() != to.parent() {
                // The tailer of its old folder may still send the first line of a reading it began,
                // which closes only at the file's next line or the next start.
                self.doubted.append(&mut file.stale);
            }
        }
        self.files.insert(to.clone(), file);
        self.wrote(&to);
    }

    /// Puts a replaced file back over the one that has its name.
    fn put_back(&mut self) {
        let path = self.replaced.pop_first().expect("one was replaced");
        self.log.push(format!("back {}", self.name(&path)));
        if self.files.contains_key(&path) {
            self.replace(&path);
        }
        self.free(&path);
        std::fs::rename(path.with_extension("old"), &path).expect("moves");
        let file = self.files.entry(path.clone()).or_default();
        file.is_back = true;
        file.is_doubted = true;
        self.wrote(&path);
    }

    /// Lets no replaced file come back: an agent that lost its cursors or whose clock went back
    /// can't tell that what it read of one may be marked. Returns whether none is back and unread.
    fn forget_replaced(&mut self) -> bool {
        if self.files.values().any(|file| file.is_back) {
            return false;
        }
        for path in std::mem::take(&mut self.replaced) {
            std::fs::remove_file(path.with_extension("old")).expect("removes");
        }
        true
    }

    async fn delete(&mut self, path: &Path) {
        let ids = held(path);
        std::fs::remove_file(path).expect("deletes");
        let file = self.files.remove(path).expect("known");
        self.doubted.extend(file.stale);
        if !file.is_read {
            self.doubted.extend(ids);
        } else if self.is_running() {
            self.machine.next_listing().await;
            self.kept.extend(ids);
        } else {
            self.unseen.insert(path.to_owned(), ids);
        }
    }

    /// Takes from the stopped agent what it knew, or puts back what one knew before.
    fn lose_state(&mut self) {
        let cursors = self.cursor_file();
        let now = std::fs::read(&cursors).ok();
        match (self.random.below(4), self.saved.take()) {
            (0, _) => {
                self.log.push("host lost".into());
                for entry in std::fs::read_dir(self.machine.state.path()).expect("reads") {
                    let path = entry.expect("reads").path();
                    if path.is_file() {
                        std::fs::remove_file(path).expect("removes");
                    }
                }
            }
            (1, _) | (_, None) => {
                self.log.push("cursors lost".into());
                let _ = std::fs::remove_file(cursors);
            }
            (_, Some(saved)) => {
                self.log.push("cursors put back".into());
                std::fs::write(cursors, saved).expect("writes");
                // It knows deleted files as if they were there.
                self.doubted.append(&mut self.kept);
            }
        }
        self.has_lost_cursors = true;
        self.saved = now;
        self.doubt();
        for file in self.files.values_mut() {
            file.is_forgotten = true;
        }
        // Lines under the name of replaced ones show that the name stood for two contents.
        self.doubted.extend(&self.gone);
    }

    /// Waits until scry counts what the files hold.
    async fn settle(&mut self) {
        self.machine.next_listing().await;
        let (mut must, mut may) = (self.kept.clone(), self.doubted.clone());
        for (path, file) in &mut self.files {
            let now = held(path);
            let bytes = std::fs::read(path).expect("reads");
            let lines = bytes.iter().rposition(|&byte| byte == b'\n');
            let lines = &bytes[..lines.map_or(0, |last| last + 1)];
            let is_whole = is_zst(path) || (lines == bytes && bytes != file.cut);
            if is_whole && !now.is_empty() {
                // The sessions it no longer holds a line of keep what they had.
                let sessions = file.sessions.as_ref();
                file.stale
                    .retain(|_, session| !sessions.is_some_and(|held| held.contains(session)));
                self.doubted.append(&mut file.stale);
                may.extend(&self.doubted);
            }
            may.extend(&file.stale);
            if file.is_moved && !file.is_read {
                // The tailers of both folders may have read what is new, each as its own reading.
                let new = now.iter().filter(|(id, _)| !file.known.contains_key(id));
                self.doubted.extend(new);
            }
            if lines != bytes {
                file.cut = lines.to_vec();
            } else if is_whole {
                file.cut.clear();
            }
            file.known.clone_from(&now);
            must.extend(now);
            file.is_forgotten = false;
            file.is_read = true;
            file.is_back = false;
        }
        for (_, ids) in std::mem::take(&mut self.unseen) {
            self.kept.extend(&ids);
            must.extend(ids);
        }
        may.extend(&must);
        let mut difference = (Vec::new(), Vec::new());
        for _ in 0..400 {
            let mut records = self.records();
            mark(&mut records);
            let counts = counted(&records);
            difference = (
                must.keys()
                    .filter(|id| !counts.contains(id))
                    .copied()
                    .collect(),
                counts
                    .into_iter()
                    .filter(|id| !may.contains_key(id))
                    .collect(),
            );
            if difference == (Vec::new(), Vec::new()) {
                return;
            }
            // test-wait: poll until the agent sent and closed what it read, within a bound.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let (missing, more) = difference;
        panic!(
            "not counted: {missing:?}, counted: {more:?}, after {:#?}",
            self.log
        );
    }

    /// What the collector took, as the stores hold it, at the time the agent's clock said.
    fn records(&self) -> Vec<RawRecord> {
        let clock = |at: u64| {
            let agent = self.clocks.iter().rev().find(|(started, _)| *started <= at);
            i64::try_from(at).expect("a time")
                + agent
                    .unwrap_or_else(|| panic!("no agent at {at}: {:?}", self.clocks))
                    .1
        };
        let records = self.machine.collector.records();
        (0..)
            .zip(
                (records.into_iter())
                    .filter_map(|(resource, record)| Some((body(&record)?, resource, record))),
            )
            .map(|(block, (mut body, resource, record))| {
                if record.event_name == envelope::READING_CLOSED {
                    let mut closed: ClosedReading = serde_json::from_str(&body).expect("parses");
                    closed.began_unix_nanos =
                        u64::try_from(clock(closed.began_unix_nanos)).expect("a time");
                    body = serde_json::to_string(&closed).expect("serializes");
                }
                let of = |key| text(&resource.attributes, key).expect("an attribute");
                RawRecord {
                    block,
                    offset: 0,
                    tenant_id: of(envelope::TENANT_ID).parse().expect("a tenant"),
                    stream: of(envelope::STREAM).parse().expect("a stream"),
                    resource: BTreeMap::new(),
                    host: of(envelope::HOST).parse().ok(),
                    harness_version: None,
                    signal: RawSignal::Log(RawLog {
                        timestamp: DateTime::from_timestamp_nanos(clock(
                            record.time_unix_nano.max(record.observed_time_unix_nano),
                        )),
                        event_name: record.event_name,
                        body,
                        attributes: (record.attributes.iter())
                            .filter_map(|at| {
                                let value =
                                    text(&record.attributes, &at.key).or_else(|| {
                                        match at.value.as_ref()?.value.as_ref()? {
                                            any_value::Value::IntValue(number) => {
                                                Some(number.to_string())
                                            }
                                            _ => None,
                                        }
                                    })?;
                                Some((at.key.clone(), value))
                            })
                            .collect(),
                        trace_id: None,
                        span_id: None,
                    }),
                }
            })
            .collect()
    }
}

fn attributes(record: &mut RawRecord) -> &mut BTreeMap<String, String> {
    match &mut record.signal {
        RawSignal::Log(log) => &mut log.attributes,
        RawSignal::Span(_) | RawSignal::Metric(_) => panic!("a log"),
    }
}

fn log(record: &RawRecord) -> &RawLog {
    match &record.signal {
        RawSignal::Log(log) => log,
        RawSignal::Span(_) | RawSignal::Metric(_) => panic!("a log"),
    }
}

/// Marks those of `records`, each at the place its block says, that the closing records among them
/// prove replaced, as the server does.
fn mark(records: &mut [RawRecord]) {
    let harness = TestHarness::new();
    for at in 0..records.len() {
        if log(&records[at]).event_name != envelope::READING_CLOSED {
            continue;
        }
        let reading = HostReading {
            tenant_id: records[at].tenant_id,
            host: records[at].host.expect("a host"),
            closed: serde_json::from_str(&log(&records[at]).body).expect("parses"),
        };
        let mut proof = Replacement::new(&reading, &harness);
        for record in &*records {
            proof.add(record);
        }
        let marks = proof.finish().unwrap_or_default();
        for added in marks.added {
            let id = reading.closed.reading.to_string();
            attributes(&mut records[index(added.block)]).insert(envelope::REPLACED.into(), id);
        }
        for removed in marks.removed {
            attributes(&mut records[index(removed.block)]).remove(envelope::REPLACED);
        }
    }
}

fn index(block: u64) -> usize {
    usize::try_from(block).expect("an index")
}

/// The ids that count.
fn counted(records: &[RawRecord]) -> BTreeSet<u64> {
    (records.iter())
        .filter(|record| !record.is_replaced())
        .filter_map(|record| Some(id_of(log(record).body.as_bytes())?.0))
        .collect()
}

/// Whether `records` hold the line of `replaced` as the content that replaced it has it.
fn hold_again(records: &[RawRecord], replaced: &RawRecord) -> bool {
    let line = log(replaced);
    let id = id_of(line.body.as_bytes());
    records.iter().map(log).any(|other| {
        other.attributes.get(envelope::READING) == line.attributes.get(envelope::REPLACED)
            && id_of(other.body.as_bytes()) == id
    })
}

/// Delivers what the agent sent once more, in any order and partly twice: in the end the same
/// records count, and none of them ever stopped counting, unless the agent lost its cursors, so it
/// gave two contents one name. A line that the new content holds too stops counting in the old one
/// only once it arrived again.
fn deliver_again(world: &mut World) {
    let mut sent = world.records();
    let mut waiting = sent.clone();
    mark(&mut sent);
    for _ in 0..sent.len() / 4 {
        waiting.push(waiting[world.random.index(sent.len())].clone());
    }
    let mut stored: Vec<RawRecord> = Vec::new();
    // Where each stored record stands in `sent`.
    let mut places = Vec::new();
    while !waiting.is_empty() {
        for _ in 0..=world.random.index(waiting.len()) {
            let mut record = waiting.swap_remove(world.random.index(waiting.len()));
            places.push(index(record.block));
            record.block = stored.len() as u64;
            stored.push(record);
        }
        mark(&mut stored);
        for (record, &place) in stored.iter().zip(&places) {
            let (is_replaced, will_be) = (record.is_replaced(), sent[place].is_replaced());
            let is_over = waiting.is_empty() || !world.has_lost_cursors;
            assert!(
                !is_over || !is_replaced || will_be,
                "wrongly replaced: {record:#?} after {:#?}",
                world.log
            );
            assert!(
                !waiting.is_empty() || is_replaced || !will_be,
                "not replaced: {record:#?} after {:#?}",
                world.log
            );
            assert!(
                !is_replaced || hold_again(&stored, record) || !hold_again(&sent, record),
                "replaced too early: {record:#?} after {:#?}",
                world.log
            );
        }
    }
}

async fn play(seed: u64) {
    let mut world = World::new(seed).await;
    for _ in 0..30 {
        world.step().await;
        let hold: Vec<String> = (world.files.keys())
            .map(|path| format!("{} {:?}", world.name(path), held(path)))
            .collect();
        world.log.push(format!("    {hold:?}"));
    }
    if !world.is_running() {
        let clock = world.clocks.last().expect("one ran").1;
        world.start(clock).await;
    }
    world.settle().await;
    world.log.push("end".into());
    world.machine.stop_agent().await;
    deliver_again(&mut world);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[expect(
    clippy::print_stdout,
    reason = "the seed a failed run is repeated from"
)]
async fn what_counts_is_what_the_files_hold_however_they_were_written_anew() {
    let number = |name: &str| std::env::var(name).ok()?.parse::<u64>().ok();
    let first = number(SEED).unwrap_or_else(unix_nanos_now);
    let count = number(HISTORIES).unwrap_or(48);
    println!("{count} histories from {SEED}={first}");
    let mut seeds = (0..count).map(|index| first.wrapping_add(index));
    let mut playing = JoinSet::new();
    let mut failed = Vec::new();
    loop {
        while playing.len() < AT_ONCE
            && let Some(seed) = seeds.next()
        {
            playing.spawn(async move { (seed, tokio::spawn(play(seed)).await) });
        }
        let Some(played) = playing.join_next().await else {
            break;
        };
        let (seed, played) = played.expect("joins");
        if played.is_err() {
            failed.push(seed);
        }
    }
    assert!(failed.is_empty(), "{SEED} of each that failed: {failed:?}");
}
