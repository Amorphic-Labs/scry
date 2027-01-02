//! Checks for the harness crates' tests (`test-util` feature).
//!
//! They tell how the normalize loop routes and counts a record across a harness's normalizers,
//! and whether each stream's inventory names exactly the normalizers that read the stream. The
//! harnesses' manual real-data checks find their files with [`recent_files`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use scry_schema::{
    CoreRow, CoreTable, DataClass, EventId, HarnessKind, NativeId, NormalizerId, Owner, RawTable,
    RecordKind, SessionId, TenantId,
};
use serde::Deserialize;
use serde_json::Value;

use scry_sanitizer::{Placeholder, Policy, TaggedField, TaggedText, decoded_json_text};

use crate::fixture::{
    CountedCall, Replacements, SessionFile, TOKEN_NAMES, counted_calls, files_of,
    unknown_usage_fields,
};
use crate::{
    Counted, FieldFate, Harness, KindDeclaration, MapOutcome, MappedRows, Normalized, Normalizer,
    RawRecord, RawSignal, RecordOutcome, RowContext, StreamInventory, SurfaceSpec, WriterOutcome,
    fields,
};

/// The file's state immediately after a write at the Unix epoch.
pub fn state_after_write(file: &crate::TurnFold) -> scry_schema::SessionState {
    let now = chrono::DateTime::UNIX_EPOCH;
    crate::session_state(
        &crate::StateFacts {
            file: Some(file),
            file_modified: Some(now),
            hooks: &crate::HookFold::default(),
            live: crate::Liveness::Unseen,
            looked_at: None,
        },
        now,
    )
}

/// Checks that a subagent's permission hook shares its stored id and its call's digest.
pub fn check_live_hooks(harness: &dyn Harness) {
    use crate::{HookFact, HookFold, Liveness, StateFacts, session_state};
    use chrono::{DateTime, TimeDelta};
    use scry_schema::SessionState;
    let at = DateTime::UNIX_EPOCH;
    let event = |name: &str, call: Option<&str>| {
        let payload = serde_json::json!({"hook_event_name":name,"session_id":"parent","agent_id":"child","tool_use_id":call,"tool_name":"Bash","tool_input":{"command":"ls"}});
        let (session, fact) = harness
            .hook_fact(
                &serde_json::to_vec(&payload).expect("a JSON hook"),
                &"hook".parse().expect("a hook id"),
                at,
            )
            .expect("a hook for the child");
        assert_eq!(session.as_str(), "child");
        fact
    };
    let ask = event("PermissionRequest", None);
    let id = EventId::derive_in(
        CoreTable::Wait,
        Owner::Harness(&harness.def().kind),
        &[&"hook".parse().expect("a native id")],
    );
    assert!(
        matches!(&ask,HookFact::Ask(wait,_,None,Some(_),Some(tool)) if *wait==id && tool.as_ref()=="Bash")
    );
    let mut hooks = HookFold::default();
    hooks.join(ask);
    let state = |hooks: &HookFold| {
        session_state(
            &StateFacts {
                file: None,
                file_modified: Some(at),
                hooks,
                live: Liveness::Unseen,
                looked_at: None,
            },
            at + TimeDelta::seconds(1),
        )
    };
    assert!(matches!(state(&hooks), SessionState::NeedsApproval { .. }));
    hooks.join(event("PostToolUse", Some("call")));
    hooks.join(event("PreToolUse", Some("call")));
    assert_eq!(state(&hooks), SessionState::Unknown);
}

/// How the normalize loop counts `record` across `normalizers`: the count of the one normalizer
/// that counts it, with the record's kind and the setup flag it shows.
///
/// # Panics
///
/// When no normalizer, or more than one, counts the record.
pub fn counted(normalizers: &[Box<dyn Normalizer>], record: &RawRecord) -> Counted {
    let counts: Vec<Counted> = normalizers
        .iter()
        .filter_map(|normalizer| Normalized::new(normalizer.as_ref(), record).counted)
        .collect();
    match <[Counted; 1]>::try_from(counts) {
        Ok([counted]) => counted,
        Err(counts) => panic!("counted {} times: {counts:?}", counts.len()),
    }
}

/// What became of `record` across `normalizers`: the outcome [`counted`] returns.
///
/// # Panics
///
/// When no normalizer, or more than one, counts the record.
pub fn outcome(normalizers: &[Box<dyn Normalizer>], record: &RawRecord) -> RecordOutcome {
    counted(normalizers, record).outcome
}

/// The rows `normalizers` map `record` to, routed as the normalize loop routes it, in the order
/// of `normalizers`.
pub fn rows(normalizers: &[Box<dyn Normalizer>], record: &RawRecord) -> Vec<CoreRow> {
    normalizers
        .iter()
        .filter_map(|normalizer| Normalized::new(normalizer.as_ref(), record).rows)
        .flat_map(|rows| rows.into_rows().into_vec())
        .collect()
}

/// The inventory of `record`'s stream, which every one of `normalizers` that reads it holds.
///
/// # Panics
///
/// When none of `normalizers` reads the record's stream.
pub fn inventory_of(
    normalizers: &[Box<dyn Normalizer>],
    record: &RawRecord,
) -> Arc<StreamInventory> {
    normalizers
        .iter()
        .flat_map(|normalizer| normalizer.inputs())
        .map(|input| &input.inventory)
        .find(|inventory| {
            inventory.table() == record.signal.table() && *inventory.stream() == record.stream
        })
        .map(Arc::clone)
        .expect("a normalizer reads the record's stream")
}

/// Checks that every stream `normalizers` read has one inventory, shared by all its readers,
/// whose kinds name exactly those readers and whose owner is one of them.
///
/// # Panics
///
/// When two readers of a stream hold different inventories, or a stream's inventory names a
/// normalizer that doesn't read the stream or misses one that does.
pub fn check_inventories(normalizers: &[Box<dyn Normalizer>]) {
    let inputs: Vec<(&NormalizerId, &Arc<StreamInventory>)> = normalizers
        .iter()
        .flat_map(|normalizer| {
            let id = normalizer.id();
            normalizer
                .inputs()
                .iter()
                .map(move |input| (id, &input.inventory))
        })
        .collect();
    for (_, inventory) in &inputs {
        let mut readers = BTreeSet::new();
        for (reader, other) in &inputs {
            if other.table() != inventory.table() || other.stream() != inventory.stream() {
                continue;
            }
            assert!(
                Arc::ptr_eq(inventory, other),
                "{reader} holds its own inventory of {}",
                inventory.stream()
            );
            readers.insert(*reader);
        }
        // The owner reads its stream to count it, even when no kind's records reach its `map`.
        let named: BTreeSet<&NormalizerId> = std::iter::once(inventory.owner())
            .chain(inventory.kinds().flat_map(|(_, declaration)| {
                match declaration {
                    KindDeclaration::Read {
                        accounted_by,
                        also_read_by,
                        ..
                    } => std::iter::once(accounted_by)
                        .chain(also_read_by.iter())
                        .collect(),
                    KindDeclaration::Skip(_) | KindDeclaration::Unmapped { .. } => Vec::new(),
                }
            }))
            .collect();
        assert_eq!(named, readers, "the readers of {}", inventory.stream());
    }
}

/// Checks that each of `normalizers` maps only the kinds its inventories route to it.
///
/// Across `records`, it writes rows only for records of kinds it is declared to read, and maps
/// or skips some record of each such kind `records` holds, so it has a case for each.
///
/// # Panics
///
/// When a normalizer writes rows for a record of a kind its inventory doesn't route to it, or
/// leaves every record in `records` of a kind it is declared to read unmapped or malformed.
pub fn check_read_kinds(normalizers: &[Box<dyn Normalizer>], records: &[RawRecord]) {
    for normalizer in normalizers {
        let id = normalizer.id();
        // Each read kind `records` holds, and whether a record of it reached a case.
        let mut read: BTreeMap<RecordKind, bool> = BTreeMap::new();
        for record in records {
            let Some(inventory) = normalizer
                .inputs()
                .iter()
                .map(|input| &input.inventory)
                .find(|inventory| {
                    inventory.table() == record.signal.table()
                        && *inventory.stream() == record.stream
                })
            else {
                continue;
            };
            let Some(kind) = inventory.kind_of(record) else {
                continue;
            };
            let is_read = inventory
                .declaration(&kind)
                .is_some_and(|declaration| declaration.is_read_by(id));
            let is_handled = match normalizer.map(RowContext::new(record, normalizer.version())) {
                MapOutcome::Mapped(_) => {
                    assert!(
                        is_read,
                        "{id} maps {kind}, which its inventory doesn't route to it"
                    );
                    true
                }
                MapOutcome::Skipped(_) => true,
                MapOutcome::Unmapped | MapOutcome::Malformed => false,
            };
            if is_read {
                *read.entry(kind).or_default() |= is_handled;
            }
        }
        for (kind, is_handled) in read {
            assert!(
                is_handled,
                "{id} reads {kind}, but maps or skips no record of it"
            );
        }
    }
}

/// Checks that `records`, which hold no re-sent record, count no duplicates, and returns how the
/// pass counts each record.
///
/// A record no normalizer counts is `None`, and a record that wrote rows counts as its
/// [`WriterOutcome`]: a known copy ([`RecordOutcome::KnownCopy`]) is `Mapped` when it first
/// writes one of its rows and `Skipped` under its rule otherwise. Each
/// record a normalizer counts as mapped must first write one of its rows, by (table,
/// tenant, `event_id`), in a pass of that normalizer over `records` in order with nothing stored
/// before, as the normalize loop finds a range's first writers.
///
/// # Panics
///
/// When a mapped record writes only rows an earlier record wrote, so the loop would count it as
/// a duplicate.
pub fn check_no_duplicates(
    normalizers: &[Box<dyn Normalizer>],
    records: &[RawRecord],
) -> Vec<Option<RecordOutcome>> {
    let mut outcomes = vec![None; records.len()];
    for normalizer in normalizers {
        let mut written = BTreeSet::new();
        for (record, counted_as) in records.iter().zip(&mut outcomes) {
            let Normalized { rows, counted, .. } = Normalized::new(normalizer.as_ref(), record);
            let mut is_first_writer = false;
            for row in rows.iter().flat_map(MappedRows::as_slice) {
                let header = row.header();
                is_first_writer |= written.insert((row.table(), header.tenant_id, header.event_id));
            }
            let Some(Counted { kind, outcome, .. }) = counted else {
                continue;
            };
            let copy_rule = match outcome {
                RecordOutcome::Mapped => None,
                RecordOutcome::KnownCopy(rule) => Some(rule),
                RecordOutcome::Skipped(_)
                | RecordOutcome::Unmapped
                | RecordOutcome::Malformed
                | RecordOutcome::Oversized => {
                    *counted_as = Some(outcome);
                    continue;
                }
            };
            *counted_as = Some(match WriterOutcome::new(copy_rule, is_first_writer) {
                WriterOutcome::Mapped => RecordOutcome::Mapped,
                WriterOutcome::Skipped(rule) => RecordOutcome::Skipped(rule),
                WriterOutcome::Duplicate => panic!(
                    "{} counts a {} record of {kind:?} as a duplicate: its rows are an earlier \
                     record's",
                    normalizer.id(),
                    record.stream
                ),
            });
        }
    }
    outcomes
}

/// Checks the fingerprint of each failure row `normalizers` map `records` to.
///
/// Each carries the fingerprint its own columns give in `harness`, with the template of the
/// `core_content_errors` row under its `event_id`, and `records` hold a failure. A step end,
/// Codex tool call item or hook run has one only when its status is `error`; a `core_error` row
/// without one is a try, which has none.
///
/// # Panics
///
/// On the first row whose fingerprint isn't the one its columns give, and when no row has one.
pub fn check_fingerprints(
    normalizers: &[Box<dyn Normalizer>],
    records: &[RawRecord],
    harness: &HarnessKind,
) {
    let mut fingerprinted_count = 0_usize;
    for record in records {
        let rows = rows(normalizers, record);
        let template = |event_id: EventId| {
            rows.iter().find_map(|row| match row {
                CoreRow::ContentErrors(content) if content.header.event_id == event_id => {
                    Some(&*content.message_template)
                }
                _ => None,
            })
        };
        for row in &rows {
            let event_id = row.header().event_id;
            let (stored, expected) = match row {
                CoreRow::Error(error) => (
                    error.error_fingerprint,
                    error
                        .error_fingerprint
                        .map(|_| error.fingerprint(harness, template(event_id))),
                ),
                CoreRow::ToolCallEnd(end) => (
                    end.error_fingerprint,
                    end.fingerprint(harness, template(event_id)),
                ),
                CoreRow::CodexToolCallItem(item) => (
                    item.error_fingerprint,
                    item.fingerprint(harness, template(event_id)),
                ),
                CoreRow::HookRun(run) => (
                    run.error_fingerprint,
                    run.fingerprint(harness, template(event_id)),
                ),
                _ => continue,
            };
            assert_eq!(
                stored,
                expected,
                "the {} row of a {} record",
                row.table(),
                record.stream
            );
            fingerprinted_count += usize::from(stored.is_some());
        }
    }
    assert!(fingerprinted_count > 0, "no record writes a failure");
}

/// Maps each of `records` with `harness`'s normalizers, routed as the normalize loop routes it,
/// and returns how many rows that made.
///
/// # Panics
///
/// On a row whose session isn't the one `harness`'s ids place its record in, derived as a
/// session's replay derives it. A row names no session only when its record names none. A
/// session's replay writes only its own session's rows, so a row that named another session, or
/// none, would be lost.
pub fn assert_rows_name_their_records_session(
    harness: &dyn Harness,
    records: impl IntoIterator<Item = RawRecord>,
) -> usize {
    let owner = Owner::Harness(&harness.def().kind);
    let normalizers = harness.normalizers();
    let mut checked = 0;
    for record in records {
        let named = harness
            .ids(&record)
            .session
            .map(|native| SessionId::derive(owner, &[&native]));
        for row in rows(&normalizers, &record) {
            assert_eq!(
                row.session_id(),
                named,
                "a {} row names a session other than its record's",
                row.table()
            );
            checked += 1;
        }
    }
    checked
}

/// Maps each of `records` with every one of `harness`'s normalizers, and holds per (core table,
/// tenant, `event_id`) key what the existence check needs.
///
/// In a table sorted by session that check looks for a stored row only among the rows of the new
/// row's session, and it keeps the stored one.
///
/// Every row of the key names one session, and two (normalizer, raw table) pairs that write it
/// write equal rows.
///
/// # Panics
///
/// On the first key whose rows name two sessions, or that two pairs write with different rows.
pub fn assert_one_session_and_row_per_key(harness: &dyn Harness, records: &[RawRecord]) {
    type Writer<'n> = (&'n NormalizerId, RawTable);
    let normalizers = harness.normalizers();
    let mut first: BTreeMap<(CoreTable, TenantId, EventId), (Writer<'_>, CoreRow)> =
        BTreeMap::new();
    for normalizer in &normalizers {
        for record in records {
            let writer = (normalizer.id(), record.signal.table());
            let Normalized { rows, .. } = Normalized::new(normalizer.as_ref(), record);
            for row in rows.iter().flat_map(MappedRows::as_slice) {
                let header = row.header();
                let key = (row.table(), header.tenant_id, header.event_id);
                let (first_writer, first_row) =
                    first.entry(key).or_insert_with(|| (writer, row.clone()));
                assert_eq!(
                    row.session_id(),
                    first_row.session_id(),
                    "{key:?} names two sessions"
                );
                assert!(
                    *first_writer == writer || first_row == row,
                    "{key:?} is written by {first_writer:?} and by {writer:?} with different rows"
                );
            }
        }
    }
}

/// The paths of `record`'s fields that its kind doesn't declare, in path order; empty when its
/// kind isn't read, so declares no fields.
pub fn undeclared_fields(inventory: &StreamInventory, record: &RawRecord) -> Vec<String> {
    let declaration = inventory
        .kind_of(record)
        .and_then(|kind| inventory.declaration(&kind));
    let Some(KindDeclaration::Read { fields, .. }) = declaration else {
        return Vec::new();
    };
    fields::record_fields(record, fields, fields::Walk::Declaration)
        .into_keys()
        .filter(|path| fields::declaration(fields, path).is_none())
        .collect()
}

/// Checks every read kind's fields against `records`.
///
/// Each of `records` carries only fields its kind declares, `records` hold a record of every kind
/// the inventories `normalizers` read declare read, and every column a field of those
/// inventories names is a real core column.
///
/// # Panics
///
/// On the first record field its kind doesn't declare, on a record of a stream none of
/// `normalizers` reads, on a read kind no record is of, and on a `Column` target that names no
/// column.
pub fn check_fields(normalizers: &[Box<dyn Normalizer>], records: &[RawRecord]) {
    let columns: BTreeSet<String> = scry_schema::test_util::tables()
        .flat_map(|(table, columns)| {
            columns
                .into_iter()
                .map(move |column| format!("{table}.{}", column.name))
        })
        .collect();
    // Readers of one stream share its inventory, so a shared one is checked once per reader.
    let inventories: Vec<&Arc<StreamInventory>> = normalizers
        .iter()
        .flat_map(|normalizer| normalizer.inputs())
        .map(|input| &input.inventory)
        .collect();
    for inventory in &inventories {
        for (kind, declaration) in inventory.kinds() {
            let KindDeclaration::Read { fields, .. } = declaration else {
                continue;
            };
            for field in fields {
                if let FieldFate::Column(target) = field.fate {
                    assert!(
                        columns.contains(target),
                        "{kind} {}: {target} is no column",
                        field.path
                    );
                }
            }
        }
    }
    let mut checked = BTreeSet::new();
    for record in records {
        let inventory = inventory_of(normalizers, record);
        let kind = inventory.kind_of(record);
        if let Some(path) = undeclared_fields(&inventory, record).first() {
            panic!("{} {kind:?}: {path} is undeclared", record.stream);
        }
        checked.insert((inventory.table(), record.stream.clone(), kind));
    }
    for inventory in inventories {
        for (kind, declaration) in inventory.kinds() {
            let key = (
                inventory.table(),
                inventory.stream().clone(),
                Some(kind.clone()),
            );
            assert!(
                !matches!(declaration, KindDeclaration::Read { .. }) || checked.contains(&key),
                "{} {kind}: no record checks its fields",
                inventory.stream()
            );
        }
    }
}

/// The files under `root`, at any depth, that `is_wanted` accepts and that were written in the
/// last `days` days, in path order.
///
/// A folder that can't be read is passed over. For a harness's manual real-data check, which
/// picks recent files by the clock.
pub fn recent_files(root: &Path, days: u64, is_wanted: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    #[expect(
        clippy::disallowed_methods,
        reason = "a manual check picks recent files by the clock"
    )]
    let since = SystemTime::now() - Duration::from_secs(days * 86_400);
    let mut files = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_recent = || {
                entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .is_ok_and(|at| at >= since)
            };
            if path.is_dir() {
                folders.push(path);
            } else if is_wanted(&path) && is_recent() {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// One reply a recording's stand-in sent, a line of `replies.jsonl`.
#[derive(Deserialize)]
struct Reply {
    /// Whether the harness writes the reply to its session files.
    is_recorded: bool,
    request_id: NativeId,
    /// Each count under its name in [`TOKEN_NAMES`]; null when the API has no such count or the
    /// reply ended before naming it.
    tokens: BTreeMap<String, Option<u64>>,
    /// What the reply said, and the tools it called.
    text: Option<String>,
    tools: Vec<String>,
}

/// The session files of the recorded `scenario`, a folder laid out as `harness`'s own.
///
/// # Panics
///
/// When a folder can't be listed or a file can't be read.
pub fn recorded_files<'a>(harness: &'a dyn Harness, scenario: &Path) -> Vec<SessionFile<'a>> {
    let surfaces = harness
        .def()
        .surfaces
        .iter()
        .filter_map(|surface| match surface {
            SurfaceSpec::JsonlTail(surface) => Some(surface),
            SurfaceSpec::Otlp(_) | SurfaceSpec::Hook(_) => None,
        });
    surfaces
        .flat_map(|surface| {
            let paths = files_of(surface, scenario, |folder, error| {
                panic!("{}: {error}", folder.display())
            });
            paths.into_iter().map(move |path| SessionFile {
                surface,
                text: read(&scenario.join(&path)),
                path,
            })
        })
        .collect()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The folders in `folder`, in name order; none when it isn't there.
fn folders_in(folder: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| path.is_dir())
        .collect();
    folders.sort();
    folders
}

/// The recorded scenarios under `recordings`, `<version>/<scenario>/`, in name order.
///
/// # Panics
///
/// When there is none.
pub fn recorded_scenarios(recordings: &Path) -> Vec<PathBuf> {
    let scenarios: Vec<PathBuf> = folders_in(recordings)
        .iter()
        .flat_map(|version| folders_in(version))
        .collect();
    assert!(
        !scenarios.is_empty(),
        "{} holds no recording",
        recordings.display()
    );
    scenarios
}

/// What keeps scry from reading the recordings under `recordings` ([`recorded_scenarios`]) in
/// full, each problem naming the harness, the version and the record.
///
/// A record no rule covers, an unknown field in a record that holds a call's tokens, a reply in
/// the session files that scry doesn't count once with the tokens the stand-in sent, and one
/// whose text or tool calls scry doesn't read.
///
/// # Panics
///
/// When there is no recording, or one can't be read.
pub fn recording_problems(harness: &dyn Harness, recordings: &Path) -> Vec<String> {
    let normalizers = harness.normalizers();
    let mut problems = Vec::new();
    for scenario in &recorded_scenarios(recordings) {
        let name = scenario
            .strip_prefix(recordings)
            .expect("a folder of the recordings");
        let found = scenario_problems(harness, &normalizers, scenario).into_iter();
        problems.extend(
            found.map(|problem| format!("{} {}: {problem}", harness.def().kind, name.display())),
        );
    }
    problems
}

/// The problems of one scenario.
fn scenario_problems(
    harness: &dyn Harness,
    normalizers: &[Box<dyn Normalizer>],
    scenario: &Path,
) -> Vec<String> {
    let mut problems = Vec::new();
    let mut records = Vec::new();
    for file in recorded_files(harness, scenario) {
        for (record, line) in file.records(harness).into_iter().zip(1..) {
            let inventory = inventory_of(normalizers, &record);
            let kind = inventory
                .kind_of(&record)
                .map_or_else(|| "no kind".to_owned(), |kind| kind.to_string());
            let place = format!("{} record {line} ({kind})", file.path.display());
            let outcome = outcome(normalizers, &record);
            if matches!(
                outcome,
                RecordOutcome::Unmapped | RecordOutcome::Malformed | RecordOutcome::Oversized
            ) {
                problems.push(format!("{place} is {outcome:?}"));
            }
            let unknown = unknown_usage_fields(&inventory, &record).into_iter();
            problems.extend(unknown.map(|path| format!("{place} has the unknown field {path}")));
            records.push(record);
        }
    }

    let replies: Vec<Reply> = read(&scenario.join(REPLIES))
        .lines()
        .map(|line| serde_json::from_str(line).expect("a reply"))
        .filter(|reply: &Reply| reply.is_recorded)
        .collect();
    let sent: Vec<CountedCall> = replies
        .iter()
        .map(|reply| CountedCall {
            request_id: reply.request_id.clone(),
            tokens: TOKEN_NAMES.map(|name| reply.tokens[name]),
        })
        .collect();
    let counted = counted_calls(normalizers, &records);
    let missing = surplus(&sent, &counted).into_iter();
    problems.extend(missing.map(|call| format!("sent and not counted: {call:?}")));
    let extra = surplus(&counted, &sent).into_iter();
    problems.extend(extra.map(|call| format!("counted and not sent: {call:?}")));

    let replies_read = ReadReplies::new(normalizers, &records);
    let said: Vec<String> = replies.iter().filter_map(|r| r.text.clone()).collect();
    let unread = surplus(&said, &replies_read.texts).into_iter();
    problems.extend(unread.map(|text| format!("sent and not read as a message: {text:?}")));
    let called: Vec<String> = replies.into_iter().flat_map(|reply| reply.tools).collect();
    let unread = surplus(&called, &replies_read.ended_tools).into_iter();
    problems.extend(unread.map(|tool| format!("called and not read with its result: {tool}")));
    problems
}

/// The values of `left` that `right` doesn't hold, or holds fewer times.
fn surplus<'a, T: PartialEq>(left: &'a [T], right: &[T]) -> Vec<&'a T> {
    let mut right: Vec<&T> = right.iter().collect();
    left.iter()
        .filter(|value| {
            let found = right.iter().position(|other| other == value);
            found.map(|at| right.swap_remove(at)).is_none()
        })
        .collect()
}

/// What scry reads of a session's replies beside their tokens.
struct ReadReplies {
    /// The text of each message.
    texts: Vec<String>,
    /// The name of each tool call that has its result.
    ended_tools: Vec<String>,
}

impl ReadReplies {
    /// A row that two records write under one key is read once, as in the store.
    fn new(normalizers: &[Box<dyn Normalizer>], records: &[RawRecord]) -> Self {
        let mut texts = BTreeMap::new();
        let mut tools = BTreeMap::new();
        let mut ended = BTreeSet::new();
        for row in records.iter().flat_map(|record| rows(normalizers, record)) {
            match row {
                CoreRow::ContentMessages(content) => {
                    texts.insert(content.header.event_id, content.text.into_string());
                }
                CoreRow::ToolCall(call) => {
                    tools.insert(call.header.event_id, call.name.to_string());
                }
                CoreRow::ToolCallEnd(end) => {
                    ended.insert(end.header.event_id);
                }
                _ => {}
            }
        }
        tools.retain(|id, _| ended.contains(id));
        Self {
            texts: texts.into_values().collect(),
            ended_tools: tools.into_values().collect(),
        }
    }
}

/// The file that names a recording's harness, version and date.
const ABOUT: &str = "recording.json";
/// The file of a scenario that lists the replies the stand-in sent.
const REPLIES: &str = "replies.jsonl";

/// Copies the recordings of one version in `from` to `to`, with every text, path and name in the
/// session files replaced ([`Replacements`]), so that only invented text is committed. What `to`
/// held is removed.
///
/// # Panics
///
/// When a file can't be read or written.
pub fn write_recording(harness: &dyn Harness, from: &Path, to: &Path) {
    if to.exists() {
        std::fs::remove_dir_all(to).expect("the old recording goes");
    }
    write(&to.join(ABOUT), &read(&from.join(ABOUT)));
    for scenario in folders_in(from) {
        let to = to.join(scenario.file_name().expect("a scenario's name"));
        let files = recorded_files(harness, &scenario);
        let mut replies: Vec<Value> = read(&scenario.join(REPLIES))
            .lines()
            .map(|line| serde_json::from_str(line).expect("a reply"))
            .collect();
        // The scripted runs ask only for public models.
        let models = replies
            .iter()
            .filter_map(|reply| Some(reply["model"].as_str()?.to_owned()));
        let mut replacements = Replacements::new(harness, &files, models);
        for file in &files {
            let file = replacements.file(file);
            write(&to.join(&file.path), &file.text);
        }
        for reply in &mut replies {
            for key in ["request_id", "text", "tools"] {
                let values = match &mut reply[key] {
                    Value::Array(values) => values.as_mut_slice(),
                    value => std::slice::from_mut(value),
                };
                for value in values {
                    if let Value::String(text) = value {
                        *text = replacements.text(key, std::mem::take(text));
                    }
                }
            }
        }
        let lines: Vec<String> = replies.iter().map(Value::to_string).collect();
        write(&to.join(REPLIES), &(lines.join("\n") + "\n"));
    }
}

/// Copies the recorded `scenario` to `to`, with `old` replaced by `new` in its session files, for
/// a test of what [`recording_problems`] finds.
///
/// # Panics
///
/// When a file can't be read or written, or none holds `old`.
pub fn write_changed(harness: &dyn Harness, scenario: &Path, to: &Path, old: &str, new: &str) {
    let files = recorded_files(harness, scenario);
    assert!(
        files.iter().any(|file| file.text.contains(old)),
        "no file holds {old}"
    );
    for file in files {
        write(&to.join(&file.path), &file.text.replace(old, new));
    }
    write(&to.join(REPLIES), &read(&scenario.join(REPLIES)));
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().expect("a file's folder")).expect("a folder is made");
    std::fs::write(path, text).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
}

/// What masking leaves in the content rows of real records, for a harness's manual real-data
/// check: counts and rule names only, never a value.
#[derive(Debug, Default)]
pub struct SecretCheck {
    /// The records the scan tags.
    tagged_records: u64,
    /// The content rows the normalizers make from them.
    content_rows: u64,
    /// Those that mask a secret.
    masked_rows: u64,
    /// Copies of a tagged value, as tagged or decoded once or twice as JSON string text, that a
    /// content row still holds, by rule: masking's misses, 0 when it works.
    tagged_left: BTreeMap<String, u64>,
    /// Matches a scan of the masked content finds outside its placeholders, by rule: secrets the
    /// record's own tags didn't name, such as a value tagged only where a keyword sat beside it.
    scanned_left: BTreeMap<String, u64>,
    /// Rows holding a tagged value in a column outside the `content` class, which masking leaves
    /// as it is, by table and column.
    outside_content: BTreeMap<(CoreTable, &'static str), u64>,
    /// Masked runs that hold no whole copy of a tagged value, only pieces of one: a cut or
    /// templated copy, or text masked that wasn't one.
    partial_runs: u64,
    /// Content texts that read as JSON before masking and not after: 0 when masking works.
    json_broken: u64,
}

impl SecretCheck {
    /// Tags `record`'s body and attributes as the agent's sanitizer does with `policy`, maps it
    /// with each of `normalizers`, masks the rows and counts what masking left. Only a log record
    /// is tagged, as a harness's transcript or rollout line is.
    pub fn add(
        &mut self,
        policy: &Policy,
        normalizers: &[Box<dyn Normalizer>],
        mut record: RawRecord,
    ) {
        let RawSignal::Log(log) = &mut record.signal else {
            return;
        };
        let fields = std::iter::once((TaggedField::Body, log.body.as_str())).chain(
            log.attributes
                .iter()
                .map(|(key, text)| (TaggedField::Attribute(key), text.as_str())),
        );
        let tags: Vec<(String, String)> = fields
            .flat_map(|(field, text)| {
                policy
                    .scan(text.as_bytes())
                    .into_iter()
                    .map(move |hit| (field, hit))
            })
            .enumerate()
            .map(|(index, (field, hit))| hit.to_attribute(field, index))
            .collect();
        if tags.is_empty() {
            return;
        }
        log.attributes.extend(tags);
        self.tagged_records += 1;
        let tagged: Vec<(String, Vec<String>)> = TaggedText::in_log(&log.attributes, &log.body)
            .map(|TaggedText { rule, text }| {
                let once = decoded_json_text(text);
                let twice = once.as_deref().and_then(decoded_json_text);
                let spellings = [Some(text.to_owned()), once, twice]
                    .into_iter()
                    .flatten()
                    .collect();
                (rule.into(), spellings)
            })
            .collect();

        for normalizer in normalizers {
            // The rows the normalize loop writes: the mapped ones, then the counted extra fields.
            let Normalized { rows, counted } = Normalized::new(normalizer.as_ref(), &record);
            let mut rows = rows.map_or_else(Vec::new, |rows| rows.into_rows().into_vec());
            if let Some(Counted {
                kind: Some(kind),
                extra_fields,
                ..
            }) = counted
            {
                let context = RowContext::new(&record, normalizer.version());
                rows.extend(crate::ExtraField::rows(extra_fields, context, &kind, None));
            }
            // The rows before masking, to tell which texts read as JSON then.
            let mut unmasked = rows.clone();
            record.mask_secrets_in(&mut rows);
            for row in &rows {
                self.count_outside_content(&tagged, row);
            }
            let contents = rows.iter_mut().filter_map(CoreRow::content_mut);
            let unmasked_contents = unmasked.iter_mut().filter_map(CoreRow::content_mut);
            for (content, before) in contents.zip(unmasked_contents) {
                self.content_rows += 1;
                if !content.secrets.is_empty() {
                    self.masked_rows += 1;
                }
                self.partial_runs += content
                    .secrets
                    .iter()
                    .filter(|secret| {
                        !tagged
                            .iter()
                            .flat_map(|(_, spellings)| spellings)
                            .any(|spelling| secret.contains(spelling.as_str()))
                    })
                    .count() as u64;
                for (text, before) in content.texts.iter().zip(&before.texts) {
                    let is_json =
                        |text: &str| serde_json::from_str::<serde_json::Value>(text).is_ok();
                    if is_json(before) && !is_json(text) {
                        self.json_broken += 1;
                    }
                    self.count_left(policy, &tagged, text);
                }
            }
        }
    }

    fn count_outside_content(&mut self, tagged: &[(String, Vec<String>)], row: &CoreRow) {
        let json = scry_schema::test_util::row_json(row);
        let table = row.table();
        for column in table.columns() {
            if matches!(column.class, DataClass::Content | DataClass::Secret) {
                continue;
            }
            let text = match &json[column.name] {
                serde_json::Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let holds = tagged
                .iter()
                .flat_map(|(_, spellings)| spellings)
                .any(|spelling| text.contains(spelling.as_str()));
            if holds {
                *self
                    .outside_content
                    .entry((table, column.name))
                    .or_default() += 1;
            }
        }
    }

    fn count_left(&mut self, policy: &Policy, tagged: &[(String, Vec<String>)], text: &str) {
        for (rule, spellings) in tagged {
            if spellings
                .iter()
                .any(|spelling| text.contains(spelling.as_str()))
            {
                *self.tagged_left.entry(rule.clone()).or_default() += 1;
            }
        }
        let placeholders: Vec<std::ops::Range<usize>> = Placeholder::find_all(text)
            .map(|(range, _)| range)
            .collect();
        for hit in policy.scan(text.as_bytes()) {
            let in_placeholder = placeholders.iter().any(|placeholder| {
                hit.span.start < placeholder.end && placeholder.start < hit.span.end
            });
            if !in_placeholder {
                *self.scanned_left.entry(hit.rule.into()).or_default() += 1;
            }
        }
    }
}

/// The report a real-data check prints: the totals on one line, then a line per rule, table and
/// column.
impl std::fmt::Display for SecretCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            tagged_records,
            content_rows,
            masked_rows,
            tagged_left,
            scanned_left,
            outside_content,
            partial_runs,
            json_broken,
        } = self;
        writeln!(
            f,
            "secrets: {tagged_records} tagged records, {content_rows} content rows, {masked_rows} masked, \
             {partial_runs} runs of pieces only, {json_broken} JSON texts broken"
        )?;
        for (rule, count) in tagged_left {
            writeln!(f, "secrets left tagged {rule}: {count}")?;
        }
        for (rule, count) in scanned_left {
            writeln!(f, "secrets left untagged {rule}: {count}")?;
        }
        for ((table, column), count) in outside_content {
            writeln!(f, "secrets outside content {table}.{column}: {count}")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use scry_schema::RawTable;

    use super::*;
    use crate::fields::tests::{record, span, span_event};
    use crate::{Field, RawInput, envelope};

    /// The stream's inventory: every record is of kind `line`, which `test.lines` reads with
    /// `fields`.
    fn inventory(fields: &[Field]) -> StreamInventory {
        let id: NormalizerId = "test.lines".parse().expect("a valid id");
        StreamInventory::new(
            RawTable::Logs,
            "test.lines".parse().expect("a valid stream"),
            |_| "line".parse().ok(),
            id.clone(),
            [(
                "line".parse().expect("a valid kind"),
                KindDeclaration::read(id, [], fields.into()),
            )],
        )
    }

    /// The stream's one reader, `test.lines`, whose kind `line` carries `fields`; it maps nothing.
    struct Lines([RawInput; 1]);

    impl Normalizer for Lines {
        fn id(&self) -> &NormalizerId {
            self.0[0].inventory.owner()
        }

        fn version(&self) -> u32 {
            1
        }

        fn inputs(&self) -> &[RawInput] {
            &self.0
        }

        fn map(&self, _: RowContext<'_>) -> MapOutcome {
            MapOutcome::Unmapped
        }
    }

    fn reader(fields: &[Field]) -> [Box<dyn Normalizer>; 1] {
        [Box::new(Lines([RawInput {
            inventory: Arc::new(inventory(fields)),
        }]))]
    }

    #[test]
    #[should_panic(expected = "counted 2 times")]
    fn a_record_two_normalizers_count_fails_the_count() {
        let [lines] = reader(&[]);
        let [again] = reader(&[]);
        counted(&[lines, again], &record("", &[], &[]));
    }

    #[test]
    #[should_panic(expected = "resource.scry.person is undeclared")]
    fn a_person_its_sender_named_is_a_field_its_kind_declares() {
        let event = record(
            "claude_code.api_request",
            &[],
            &[(envelope::PERSON, "person-1"), (envelope::TENANT_ID, "t")],
        );
        check_fields(&reader(&[]), &[event]);
    }

    #[test]
    fn a_json_bodys_attributes_and_resource_are_fields_beside_its_leaves() {
        let inventory = inventory(&[Field::dropped("a", "test")]);
        let line = record(
            r#"{"a":1}"#,
            &[("codex.account_id", "account-1"), (envelope::OFFSET, "0")],
            &[("brand.new", "1"), (envelope::STREAM, "test.lines")],
        );
        assert_eq!(
            undeclared_fields(&inventory, &line),
            ["codex.account_id", "resource.brand.new"]
        );
    }

    /// An inventory of spans whose one kind declares `fields`.
    fn span_inventory(fields: Box<[Field]>) -> StreamInventory {
        StreamInventory::new(
            RawTable::Traces,
            "test.lines".parse().expect("a valid stream"),
            |_| "line".parse().ok(),
            "test.lines".parse().expect("a valid id"),
            [(
                "line".parse().expect("a valid kind"),
                KindDeclaration::read("test.lines".parse().expect("a valid id"), [], fields),
            )],
        )
    }

    #[test]
    fn a_spans_events_are_fields_under_their_names() {
        let span = span(Box::new([
            span_event("test.dispatched", &["cell.id", "brand_new"]),
            span_event("test.bare", &[]),
        ]));
        let inventory = span_inventory(Box::new([
            Field::dropped("own", "test"),
            Field::dropped("events[test.dispatched].cell.id", "test"),
        ]));
        assert_eq!(
            undeclared_fields(&inventory, &span),
            ["events[test.bare]", "events[test.dispatched].brand_new"]
        );
    }

    #[test]
    fn every_span_event_tracing_named_by_its_line_is_one_event() {
        let span = span(Box::new([
            span_event("event core/src/a.rs:12", &["event.name"]),
            span_event("event core/src/b.rs:345", &["event.name", "brand_new"]),
            // A name with no line number of digits is its own.
            span_event("event b.rs:5x", &["event.name"]),
        ]));
        let inventory = span_inventory(Box::new([Field::dropped("own", "test")]));
        assert_eq!(
            undeclared_fields(&inventory, &span),
            [
                "events[event <file>:<line>].brand_new",
                "events[event <file>:<line>].event.name",
                "events[event b.rs:5x].event.name",
            ]
        );
    }

    #[test]
    fn a_field_covers_the_fields_under_it_only() {
        let inventory = inventory(&[Field::dropped("a.c", "test")]);
        let body = r#"{"a":{"c":[{"d":1}],"cd":2,"b":3}}"#;
        assert_eq!(
            undeclared_fields(&inventory, &record(body, &[], &[])),
            ["a.b", "a.cd"]
        );
    }

    #[test]
    fn an_array_whose_elements_are_declared_covers_only_itself() {
        let inventory = inventory(&[
            Field::dropped("a.b", "test"),
            Field::dropped("a.b[].c", "test"),
            Field::dropped("a.e", "test"),
        ]);
        let body = r#"{"a":{"b":[{"c":1,"d":2}],"e":[{"f":3}]}}"#;
        assert_eq!(
            undeclared_fields(&inventory, &record(body, &[], &[])),
            ["a.b[].d"]
        );
        let empty = r#"{"a":{"b":[]}}"#;
        assert_eq!(
            undeclared_fields(&inventory, &record(empty, &[], &[])),
            Vec::<String>::new()
        );
    }

    #[test]
    #[should_panic(expected = "a.b is undeclared")]
    fn a_field_its_kind_doesnt_declare_fails_the_check() {
        check_fields(
            &reader(&[Field::dropped("a.c", "test")]),
            &[record(r#"{"a":{"b":1}}"#, &[], &[])],
        );
    }

    #[test]
    #[should_panic(expected = "test.lines line: no record checks its fields")]
    fn a_read_kind_without_a_record_fails_the_check() {
        check_fields(&reader(&[Field::dropped("a", "test")]), &[]);
    }

    #[test]
    fn a_value_held_more_often_is_a_surplus() {
        assert_eq!(surplus(&["a", "b", "b"], &["b", "a"]), [&"b"]);
        assert_eq!(surplus(&["b", "a"], &["a", "b", "b"]), [&""; 0]);
    }

    #[test]
    #[should_panic(expected = "core_session.nothing is no column")]
    fn a_column_that_doesnt_exist_fails_the_check() {
        check_fields(&reader(&[Field::column("a", "core_session.nothing")]), &[]);
    }
}
