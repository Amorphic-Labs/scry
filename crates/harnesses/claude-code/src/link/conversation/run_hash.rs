//! Each transcript `user` and `assistant` line's run hash: the hash Claude Code's request replay
//! records name the run of lines up to and with it by (`request_hash`), stored on the line's
//! message so the request reader resolves a later request's tail hash to it. Only the hashes are
//! stored, never the text they cover.

use std::collections::BTreeMap;

use scry_pipeline::{LinkInput, Linker, RawLines, RawSignal, Related};
use scry_schema::{
    CLAUDE_CODE_ATTACHMENT_TYPE, CLAUDE_CODE_RUN_HASH_LINKER, CoreRow, CoreTable, EdgeKind,
    EventId, HashKind, Link, LinkerId, MarkKind, MessageRole, SessionId, StreamName, UnitKind,
};

use crate::TRANSCRIPT;
use crate::request_hash::{IndexedLine, RunIndex};

/// Each transcript `user` and `assistant` line of a settled turn gets its run hash and a
/// `run_start` edge to its run's first line, in every session whose lines name the turn. The lines
/// of the user run still open at the turn's start reach it as context and get none of their own;
/// neither does a line of another type, a line in a run with an unreadable line, a line of a run
/// from its first line with no message on, nor a line Claude Code skips after a compaction.
pub(crate) struct RunHash {
    id: LinkerId,
    /// The one stream whose raw lines it reads.
    transcript: StreamName,
}

impl RunHash {
    pub(crate) fn new() -> Self {
        Self {
            id: CLAUDE_CODE_RUN_HASH_LINKER
                .parse()
                .expect("a valid linker id"),
            transcript: TRANSCRIPT.parse().expect("a valid stream name"),
        }
    }
}

impl Linker for RunHash {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Turn
    }

    fn reads(&self) -> &[CoreTable] {
        &[CoreTable::Message]
    }

    fn related(&self) -> Related {
        Related::MessagesSinceLastAssistant
    }

    fn raw_line_streams(&self) -> &[StreamName] {
        std::slice::from_ref(&self.transcript)
    }

    // A Claude Code subagent's lines carry its parent's prompt, so its turn's.
    fn links_turn_in_every_session(&self) -> bool {
        true
    }

    fn link(&self, input: &LinkInput<'_>) -> Vec<Link> {
        let files = match input.raw {
            RawLines::Read(files) => files,
            // A partial read would decide hashes Claude Code never wrote, so the unit's lines stay
            // unlinked and say why.
            RawLines::OverBound => return over_bound_marks(input.rows),
        };
        // Each transcript message by its session and its line's offset in the session's file: the
        // unit's own, which get hashes, over the context's, which only start runs.
        let context = input
            .related
            .iter()
            .filter_map(|row| keyed_line(row, MessageLine::Context));
        let own = input
            .rows
            .iter()
            .filter_map(|row| keyed_line(row, MessageLine::Own));
        let messages: BTreeMap<(SessionId, u64), MessageLine> = context.chain(own).collect();

        // Every line of each file's range, in file order, as Claude Code 2.1.325 hashes them for
        // its request replay records: a line of another type leaves a run open, a line of another
        // role ends it, a compaction or a line it can't read skips the run after it, and lines with
        // no message row count too.
        let mut links = Vec::new();
        for file in files {
            let mut index = RunIndex::default();
            let mut run_start = None;
            for file_line in file.lines() {
                let line = if let RawSignal::Log(log) = &file_line.record().signal {
                    IndexedLine::parse(&log.body)
                } else {
                    None
                };
                let Some(line) = line else {
                    index.note_unreadable();
                    continue;
                };
                let Some(hash) = index.note(&line) else {
                    continue;
                };
                let message = messages.get(&(file.session, file_line.file_offset()));
                // A run can be shown whole only through lines that each have a message, so from
                // its first line with none, its lines get none.
                run_start = match message {
                    Some(line) if index.is_run_start() => Some(line.id()),
                    Some(_) => run_start,
                    None => None,
                };
                if let (Some(&MessageLine::Own(child)), Some(start)) = (message, run_start) {
                    links.push(Link::Hash {
                        kind: HashKind::RunHash,
                        child,
                        hash,
                    });
                    links.push(Link::Edge {
                        kind: EdgeKind::RunStart,
                        child,
                        parent: start,
                    });
                }
            }
        }
        links
    }
}

/// The map entry of `row`, when it is a transcript message: its session and its line's offset in
/// the session's file, and its line, built by `line` from its id.
fn keyed_line(
    row: &CoreRow,
    line: fn(EventId) -> MessageLine,
) -> Option<((SessionId, u64), MessageLine)> {
    match row {
        CoreRow::Message(message) if message.header.stream.as_str() == TRANSCRIPT => Some((
            (message.session_id, message.source_offset?),
            line(message.header.event_id),
        )),
        _ => None,
    }
}

/// A transcript message's line, by whose row it is.
#[derive(Clone, Copy)]
enum MessageLine {
    /// A line of the unit, which gets a hash.
    Own(EventId),
    /// A line of the unit's context, which only starts runs.
    Context(EventId),
}

impl MessageLine {
    /// Its message's id.
    const fn id(self) -> EventId {
        match self {
            Self::Own(id) | Self::Context(id) => id,
        }
    }
}

/// A `run_hash_bound` mark on each of `rows`' transcript `user` and `assistant` messages but an
/// attachment's, the lines that would have had a run hash.
fn over_bound_marks(rows: &[CoreRow]) -> Vec<Link> {
    rows.iter()
        .filter_map(|row| match row {
            CoreRow::Message(message)
                if message.header.stream.as_str() == TRANSCRIPT
                    && matches!(message.role, MessageRole::User | MessageRole::Assistant)
                    && !message
                        .header
                        .attributes
                        .contains_key(CLAUDE_CODE_ATTACHMENT_TYPE) =>
            {
                Some(Link::Mark {
                    kind: MarkKind::RunHashBound,
                    child: message.header.event_id,
                })
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use scry_pipeline::{RawRecord, SessionLines};
    use scry_schema::NativeId;
    use scry_schema::{RawRef, Sha256Hash, TurnId, Unit};
    use serde_json::json;

    use super::*;
    use crate::normalize::conversation::owner;
    use crate::normalize::conversation::records::{rows, transcript};

    /// Transcript line `uuid` of `kind` in session `s-1`, at `second`, with `fields`.
    fn line(kind: &str, uuid: &str, second: u32, fields: &serde_json::Value) -> String {
        let mut line = json!({
            "type": kind, "uuid": uuid, "sessionId": "s-1",
            "timestamp": format!("2026-11-20T09:00:{second:02}.000Z"),
        });
        crate::fixture::merge(&mut line, fields.clone());
        line.to_string()
    }

    /// The prompt `uuid` of turn `prompt`.
    fn prompt(uuid: &str, prompt: &str, second: u32, text: &str) -> String {
        line(
            "user",
            uuid,
            second,
            &json!({ "promptId": prompt, "message": { "role": "user", "content": text } }),
        )
    }

    /// The tool result `uuid` of call `call` in turn `prompt`, with `fields` beside its message.
    fn tool_result_with(
        uuid: &str,
        prompt: &str,
        second: u32,
        call: &str,
        fields: &serde_json::Value,
    ) -> String {
        let content = json!([{ "type": "tool_result", "tool_use_id": call, "content": "ok" }]);
        let mut line =
            json!({ "promptId": prompt, "message": { "role": "user", "content": content } });
        crate::fixture::merge(&mut line, fields.clone());
        self::line("user", uuid, second, &line)
    }

    /// The tool result `uuid` of call `call` in turn `prompt`.
    fn tool_result(uuid: &str, prompt: &str, second: u32, call: &str) -> String {
        tool_result_with(uuid, prompt, second, call, &json!({}))
    }

    /// The assistant line `uuid` of response `message_id`, with `block`.
    fn answer(uuid: &str, message_id: &str, second: u32, block: &serde_json::Value) -> String {
        line(
            "assistant",
            uuid,
            second,
            &json!({
                "requestId": format!("req_{message_id}"),
                "message": {
                    "id": message_id, "model": "claude-haiku-5-5", "role": "assistant",
                    "content": [block], "stop_reason": null,
                    "usage": { "input_tokens": 9, "output_tokens": 3 },
                },
            }),
        )
    }

    /// A notice Claude Code writes between lines, which no message run counts.
    fn notice(uuid: &str, second: u32) -> String {
        line(
            "system",
            uuid,
            second,
            &json!({ "subtype": "informational", "content": "Git Bash wasn't found." }),
        )
    }

    /// An attachment line in the user role whose `attachment` holds `content`, which no message
    /// run counts either.
    fn attachment_holding(uuid: &str, second: u32, content: &str) -> String {
        line(
            "attachment",
            uuid,
            second,
            &json!({
                "attachment": { "type": "date", "content": content },
                "rendered": [{ "content": "Today is 2026-11-20." }], "renderedRole": "user",
            }),
        )
    }

    /// Two turns of one file: `p-1` ends on a tool result, then a notice, so `p-2`'s prompt
    /// continues that user run; `p-2` holds an attachment and two streamed lines of one response.
    fn session_lines() -> Vec<String> {
        session_lines_with(&attachment_holding("t-1", 6, "2026-11-20"))
    }

    /// [`session_lines`] with `attachment` as `p-2`'s attachment line.
    fn session_lines_with(attachment: &str) -> Vec<String> {
        let tool_use = json!({ "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "ls" } });
        vec![
            prompt("u-1", "p-1", 1, "List the files."),
            answer("a-1", "msg_1", 2, &tool_use),
            tool_result("u-2", "p-1", 3, "toolu_1"),
            notice("n-1", 4),
            prompt("u-3", "p-2", 5, "Now count them."),
            attachment.to_owned(),
            answer(
                "a-2",
                "msg_2",
                7,
                &json!({ "type": "thinking", "thinking": "Count.", "signature": "c2ln" }),
            ),
            answer(
                "a-3",
                "msg_2",
                8,
                &json!({ "type": "text", "text": "Two." }),
            ),
        ]
    }

    /// The file's records, each at a position of its own, as the raw table holds them.
    fn records(lines: &[String]) -> Vec<RawRecord> {
        let mut records = transcript(lines);
        for (offset, record) in (0..).zip(&mut records) {
            record.offset = offset;
        }
        let positions: BTreeSet<RawRef> = records.iter().map(RawRecord::raw_ref).collect();
        assert_eq!(positions.len(), records.len(), "each record has a position");
        records
    }

    fn native(text: &str) -> NativeId {
        text.parse().expect("a valid native id")
    }

    fn turn(prompt: &str) -> TurnId {
        TurnId::derive(owner(), &[&native(prompt)])
    }

    fn session() -> SessionId {
        SessionId::derive(owner(), &[&native("s-1")])
    }

    /// The `event_id` of line `uuid`'s message.
    fn id(uuid: &str) -> EventId {
        EventId::derive_in(CoreTable::Message, owner(), &[&native(uuid)])
    }

    fn offset(row: &CoreRow) -> u64 {
        match row {
            CoreRow::Message(message) => message.source_offset.expect("a transcript offset"),
            _ => unreachable!("only messages"),
        }
    }

    /// A unit's message rows, as the loop reads the unit and its related rows.
    struct UnitInput {
        /// Its rows in the turn.
        own: Vec<CoreRow>,
        /// The rows before them from the latest assistant message on.
        context: Vec<CoreRow>,
    }

    /// The message rows of `records` in turn `prompt`, and those before it from the latest
    /// assistant message on, as the loop reads the unit and its related rows.
    fn unit_input(records: &[RawRecord], prompt: &str) -> UnitInput {
        let (own, others): (Vec<CoreRow>, Vec<CoreRow>) = rows(records)
            .into_iter()
            .filter(|row| matches!(row, CoreRow::Message(_)))
            .partition(|row| row.turn_id() == Some(turn(prompt)));
        let first = own.iter().map(offset).min().expect("the turn has messages");
        let from = others
            .iter()
            .filter(|row| matches!(row, CoreRow::Message(message) if message.role == MessageRole::Assistant))
            .map(offset)
            .filter(|at| *at < first)
            .max()
            .unwrap_or(0);
        let context = others
            .into_iter()
            .filter(|row| (from..first).contains(&offset(row)))
            .collect();
        UnitInput { own, context }
    }

    /// The file's lines the loop reads for `own` and `context`: from the context's assistant
    /// message, or the file's start, through the last of `own`.
    fn file(records: &[RawRecord], own: &[CoreRow], context: &[CoreRow]) -> SessionLines {
        let first = context
            .iter()
            .filter(|row| matches!(row, CoreRow::Message(message) if message.role == MessageRole::Assistant))
            .map(offset)
            .max()
            .unwrap_or(0);
        let last = own.iter().map(offset).max().expect("the turn has messages");
        SessionLines::new(
            session(),
            records
                .iter()
                .filter(|record| {
                    record
                        .file_offset()
                        .is_some_and(|at| (first..=last).contains(&at))
                })
                .cloned()
                .collect(),
        )
    }

    fn link_files(
        prompt: &str,
        own: &[CoreRow],
        context: &[CoreRow],
        files: &[SessionLines],
    ) -> Vec<Link> {
        RunHash::new().link(&LinkInput {
            unit: Unit::Turn {
                session: session(),
                turn: turn(prompt),
            },
            rows: own,
            related: context,
            raw: RawLines::Read(files),
        })
    }

    /// The links of turn `prompt` of `records`, read as the loop reads them.
    fn link(prompt: &str, records: &[RawRecord]) -> Vec<Link> {
        let UnitInput { own, context } = unit_input(records, prompt);
        let file = file(records, &own, &context);
        link_files(prompt, &own, &context, &[file])
    }

    /// What `RunIndex` gives each line of the whole file, by its message's `event_id`.
    fn whole_file_hashes(lines: &[String]) -> BTreeMap<EventId, Sha256Hash> {
        let mut index = RunIndex::default();
        let mut hashes = BTreeMap::new();
        for text in lines {
            let Some(line) = IndexedLine::parse(text) else {
                index.note_unreadable();
                continue;
            };
            let uuid: serde_json::Value = serde_json::from_str(text).unwrap_or_default();
            if let (Some(hash), Some(uuid)) = (index.note(&line), uuid["uuid"].as_str()) {
                hashes.insert(id(uuid), hash);
            }
        }
        hashes
    }

    fn hashed(links: &[Link]) -> BTreeMap<EventId, Sha256Hash> {
        links
            .iter()
            .filter_map(|link| match *link {
                Link::Hash {
                    kind: HashKind::RunHash,
                    child,
                    hash,
                } => Some((child, hash)),
                Link::Edge {
                    kind: EdgeKind::RunStart,
                    ..
                } => None,
                other => panic!("only run hashes and run starts: {other:?}"),
            })
            .collect()
    }

    /// Each linked line's run start.
    fn run_starts(links: &[Link]) -> BTreeMap<EventId, EventId> {
        links
            .iter()
            .filter_map(|link| match *link {
                Link::Edge {
                    kind: EdgeKind::RunStart,
                    child,
                    parent,
                } => Some((child, parent)),
                _ => None,
            })
            .collect()
    }

    /// `whole`'s hashes of `uuids`.
    fn of(whole: &BTreeMap<EventId, Sha256Hash>, uuids: &[&str]) -> BTreeMap<EventId, Sha256Hash> {
        uuids
            .iter()
            .map(|uuid| (id(uuid), whole[&id(uuid)]))
            .collect()
    }

    #[test]
    fn a_message_from_another_stream_at_the_same_offset_gets_no_run_hash() {
        let records = records(&[prompt("u-1", "p-1", 1, "Hello.")]);
        let UnitInput { mut own, context } = unit_input(&records, "p-1");
        let file = file(&records, &own, &context);
        let links = link_files("p-1", &own, &context, std::slice::from_ref(&file));
        assert!(hashed(&links).contains_key(&id("u-1")));

        let [CoreRow::Message(message)] = own.as_mut_slice() else {
            panic!("one prompt");
        };
        message.header.stream = crate::OTEL.parse().expect("a valid stream");
        assert_eq!(link_files("p-1", &own, &context, &[file]), []);
    }

    #[test]
    fn a_turns_lines_get_the_hashes_of_the_whole_file() {
        let lines = session_lines();
        let records = records(&lines);
        let whole = whole_file_hashes(&lines);

        let UnitInput { context, .. } = unit_input(&records, "p-1");
        assert!(context.is_empty(), "nothing precedes the first turn");
        let links = link("p-1", &records);
        assert_eq!(hashed(&links), of(&whole, &["u-1", "a-1", "u-2"]));
        // Each line starts its own run: the role changes at every line.
        assert_eq!(
            run_starts(&links),
            BTreeMap::from([
                (id("u-1"), id("u-1")),
                (id("a-1"), id("a-1")),
                (id("u-2"), id("u-2")),
            ])
        );
    }

    #[test]
    fn a_prompt_continuing_the_previous_turns_user_run_gets_the_continued_hash() {
        let lines = session_lines();
        let records = records(&lines);
        let whole = whole_file_hashes(&lines);

        let UnitInput { context, .. } = unit_input(&records, "p-2");
        let context_ids: BTreeSet<EventId> =
            context.iter().map(|row| row.header().event_id).collect();
        assert_eq!(
            context_ids,
            BTreeSet::from([id("a-1"), id("u-2"), id("n-1")])
        );
        let linked = link("p-2", &records);
        // The prompt continues the run the previous turn's tool result started, past a notice;
        // the response's two streamed lines are one run.
        assert_eq!(
            run_starts(&linked),
            BTreeMap::from([
                (id("u-3"), id("u-2")),
                (id("a-2"), id("a-2")),
                (id("a-3"), id("a-2")),
            ])
        );
        // The attachment's message is the turn's, but its line is no user line.
        assert_eq!(hashed(&linked), of(&whole, &["u-3", "a-2", "a-3"]));
    }

    #[test]
    fn a_turn_in_two_sessions_links_each_sessions_lines() {
        let linker = RunHash::new();
        assert!(linker.links_turn_in_every_session());
        assert_eq!(linker.reads(), &[CoreTable::Message]);
        assert_eq!(
            linker.raw_line_streams(),
            &[TRANSCRIPT.parse::<StreamName>().expect("a valid stream")]
        );

        // A subagent's file: its lines carry the parent's prompt, so the parent's turn.
        let subagent = |uuid: &str, second, text: &str| {
            let mut line: serde_json::Value =
                serde_json::from_str(&prompt(uuid, "p-1", second, text)).expect("a JSON line");
            line["agentId"] = "agent-1".into();
            line["isSidechain"] = true.into();
            line.to_string()
        };
        let parent_lines = session_lines();
        let subagent_lines = vec![subagent("s-u-1", 3, "Count the files.")];
        let parent = records(&parent_lines);
        let mut child = records(&subagent_lines);
        for record in &mut child {
            record.block = 1;
        }

        let UnitInput { mut own, context } = unit_input(&parent, "p-1");
        let child_rows: Vec<CoreRow> = rows(&child)
            .into_iter()
            .filter(|row| matches!(row, CoreRow::Message(_)))
            .collect();
        let child_session = child_rows[0].session_id().expect("a session");
        assert_ne!(
            child_session,
            session(),
            "the subagent's file is its own session"
        );
        assert_eq!(child_rows[0].turn_id(), Some(turn("p-1")));
        let files = [
            file(&parent, &own, &context),
            SessionLines::new(child_session, child.clone()),
        ];
        own.extend(child_rows);
        let links = hashed(&link_files("p-1", &own, &context, &files));
        let whole = whole_file_hashes(&parent_lines);
        let child_whole = whole_file_hashes(&subagent_lines);
        assert_eq!(links[&id("u-1")], whole[&id("u-1")]);
        assert_eq!(links[&id("s-u-1")], child_whole[&id("s-u-1")]);
    }

    #[test]
    fn a_lone_surrogate_in_a_field_claude_code_does_not_hash_keeps_the_runs_hashes() {
        let clean = whole_file_hashes(&session_lines());
        // The attachment's own object and a tool result's `toolUseResult`, in no run's hash.
        let in_attachment =
            session_lines_with(&attachment_holding("t-1", 6, "LONE").replace("LONE", "\\ud800"));
        let in_tool_result: Vec<String> = session_lines()
            .into_iter()
            .map(|line| {
                if line.contains("\"u-2\"") {
                    tool_result_with(
                        "u-2",
                        "p-1",
                        3,
                        "toolu_1",
                        &json!({ "toolUseResult": { "stdout": "LONE" } }),
                    )
                    .replace("LONE", "\\ud800")
                } else {
                    line
                }
            })
            .collect();
        for lines in [in_attachment, in_tool_result] {
            let records = records(&lines);
            let UnitInput { own, .. } = unit_input(&records, "p-2");
            assert!(
                own.iter().any(|row| row.header().event_id == id("u-3")),
                "the normalizer maps the turn's lines"
            );
            assert_eq!(
                hashed(&link("p-2", &records)),
                of(&clean, &["u-3", "a-2", "a-3"])
            );
        }
    }

    #[test]
    fn a_request_blob_with_a_lone_surrogate_leaves_the_run_around_it_hashed() {
        let blob = r#"{"type":"api-request-blob","hash":"h","sessionId":"s-1","message":{"role":"user","content":"\ud800"}}"#;
        let (first, joining) = (prompt("u-1", "p-1", 1, "A"), prompt("u-2", "p-1", 3, "B"));
        let without = [first.clone(), joining.clone()];
        let with = [first, blob.to_owned(), joining];
        let records = records(&with);
        assert_eq!(
            hashed(&link("p-1", &records)),
            of(&whole_file_hashes(&without), &["u-1", "u-2"])
        );
    }

    #[test]
    fn a_line_with_no_message_row_still_counts_in_its_run() {
        // A tool result holding a lone surrogate, which `serde_json` refuses, so the normalizer
        // maps no row for it and the index can't read it.
        let unreadable = r#"{"type":"user","uuid":"u-2","promptId":"p-1","sessionId":"s-1","timestamp":"2026-11-20T09:00:03.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"line1\nline2\t\u0001 \"quoted\" \\ é 日本 😀 \ud800  "}]}}"#;
        let lines: Vec<String> = session_lines()
            .into_iter()
            .map(|line| {
                if line.contains("\"u-2\"") {
                    unreadable.to_owned()
                } else {
                    line
                }
            })
            .collect();
        let records = records(&lines);
        assert!(
            !rows(&records)
                .iter()
                .any(|row| row.header().event_id == id("u-2")),
            "the normalizer maps no row for it"
        );
        // The prompt continues that line's run, which Claude Code hashes and scry can't, so it
        // goes unhashed; the response's run after it gets Claude Code's hashes.
        let whole = whole_file_hashes(&lines);
        assert!(!whole.contains_key(&id("u-3")));
        assert_eq!(hashed(&link("p-2", &records)), of(&whole, &["a-2", "a-3"]));
    }

    #[test]
    fn a_run_holding_a_line_with_no_message_row_gets_no_hash_from_that_line_on() {
        // A tool result with no `uuid`, which the run index reads and the normalizer maps no row
        // for, between the prompt and the next tool result of one user run.
        let no_row = r#"{"type":"user","promptId":"p-1","sessionId":"s-1","timestamp":"2026-11-20T09:00:02.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_0","content":"ok"}]}}"#;
        let lines = vec![
            prompt("u-1", "p-1", 1, "A"),
            no_row.to_owned(),
            tool_result("u-3", "p-1", 3, "toolu_1"),
        ];
        let records = records(&lines);
        let UnitInput { own, .. } = unit_input(&records, "p-1");
        assert_eq!(
            own.len(),
            2,
            "the normalizer maps no row for the middle line"
        );
        let links = link("p-1", &records);
        assert_eq!(hashed(&links), of(&whole_file_hashes(&lines), &["u-1"]));
        assert_eq!(run_starts(&links), BTreeMap::from([(id("u-1"), id("u-1"))]));
    }

    #[test]
    fn a_compaction_inside_a_turn_skips_the_run_after_it() {
        let lines = vec![
            prompt("u-1", "p-1", 1, "Start."),
            answer(
                "a-1",
                "msg_1",
                2,
                &json!({ "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {} }),
            ),
            tool_result("u-2", "p-1", 3, "toolu_1"),
            line(
                "system",
                "c-1",
                4,
                &json!({ "subtype": "compact_boundary", "content": "Conversation compacted",
                    "compactMetadata": { "trigger": "auto", "preTokens": 100 } }),
            ),
            line(
                "user",
                "u-3",
                5,
                &json!({ "promptId": "p-1", "isCompactSummary": true,
                    "message": { "role": "user", "content": "Summary." } }),
            ),
            tool_result("u-4", "p-1", 6, "toolu_1"),
            answer(
                "a-2",
                "msg_2",
                7,
                &json!({ "type": "text", "text": "Done." }),
            ),
        ];
        let records = records(&lines);
        let whole = whole_file_hashes(&lines);
        // Claude Code skips the summary's run, which the next line joins.
        assert!(!whole.contains_key(&id("u-3")) && !whole.contains_key(&id("u-4")));
        assert_eq!(
            hashed(&link("p-1", &records)),
            of(&whole, &["u-1", "a-1", "u-2", "a-2"])
        );
    }

    #[test]
    fn a_turn_over_the_read_bound_marks_its_lines_and_links_no_hash() {
        let lines = session_lines();
        let records = records(&lines);
        let UnitInput { own, context } = unit_input(&records, "p-2");
        let links = RunHash::new().link(&LinkInput {
            unit: Unit::Turn {
                session: session(),
                turn: turn("p-2"),
            },
            rows: &own,
            related: &context,
            raw: RawLines::OverBound,
        });
        // The prompt and the response's two lines; the attachment's message is no transcript
        // user line, so it would have no run hash and gets no mark.
        let marked: BTreeSet<EventId> = links
            .iter()
            .map(|link| match *link {
                Link::Mark {
                    kind: MarkKind::RunHashBound,
                    child,
                } => child,
                other => panic!("only bound marks: {other:?}"),
            })
            .collect();
        assert_eq!(marked, BTreeSet::from([id("u-3"), id("a-2"), id("a-3")]));
    }

    #[test]
    fn an_attachment_or_notice_line_gets_no_hash() {
        let lines = session_lines();
        let records = records(&lines);
        let UnitInput { own, .. } = unit_input(&records, "p-2");
        assert!(
            own.iter().any(|row| row.header().event_id == id("t-1")),
            "the attachment is a message of the turn"
        );
        let links = hashed(&link("p-2", &records));
        assert_eq!(links.get(&id("t-1")), None);
        assert_eq!(links.get(&id("n-1")), None);
    }
}
