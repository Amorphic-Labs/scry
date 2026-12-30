//! The hashes Claude Code's request replay records name messages by: SHA-256 of a message's
//! canonical JSON, and of each run of transcript lines it sends as one message. They match Claude
//! Code 2.1.325's own on the fixture `request_hash_fixture.jsonl`.

use std::fmt::Write as _;

use scry_schema::Sha256Hash;
use serde::Deserialize;
use serde_json::value::RawValue;
use serde_json::{Number, Value};
use sha2::{Digest, Sha256};

/// The key Claude Code leaves out of every message hash, at any depth.
const CACHE_CONTROL: &str = "cache_control";

/// The body fields Claude Code leaves out of a request's digest.
#[cfg(any(test, feature = "test-util"))]
const DIGEST_SKIPPED_FIELDS: [&str; 6] = [
    "metadata",
    "stream",
    "thread",
    "diagnostics",
    "safeguards",
    "data_flow",
];

/// Whether canonical JSON keeps `cache_control` keys: a message hash leaves them out, a request
/// digest keeps them.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CacheControl {
    Skip,
    #[cfg(any(test, feature = "test-util"))]
    Keep,
}

impl CacheControl {
    /// Whether an object's key `key` is written.
    fn writes(self, key: &str) -> bool {
        match self {
            Self::Skip => key != CACHE_CONTROL,
            #[cfg(any(test, feature = "test-util"))]
            Self::Keep => true,
        }
    }
}

/// Integers JavaScript holds exactly; a larger one is a double there.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// The hash of one API message: its canonical JSON without `cache_control`, a string `content`
/// read as one text block.
#[cfg(test)]
fn message_hash(message: &Value) -> Sha256Hash {
    let text = match message {
        Value::Object(fields) if fields.get("content").is_some_and(Value::is_string) => {
            let mut fields = fields.clone();
            let content = fields.remove("content").unwrap_or(Value::Null);
            fields.insert(
                "content".to_owned(),
                Value::Array(vec![text_block(&content)]),
            );
            canonical(&Value::Object(fields), CacheControl::Skip)
        }
        _ => canonical(message, CacheControl::Skip),
    };
    Sha256Hash::of(text.as_bytes())
}

/// Claude Code's `requestDigest` of a whole request body `body`, as lowercase hex.
///
/// It is SHA-256 of the body's canonical JSON with `cache_control` kept and the body fields
/// `metadata`, `stream`, `thread`, `diagnostics`, `safeguards` and `data_flow` left out.
#[cfg(any(test, feature = "test-util"))]
pub fn request_digest(body: &Value) -> String {
    let text = match body {
        Value::Object(fields) => {
            let mut fields = fields.clone();
            fields.retain(|key, _| !DIGEST_SKIPPED_FIELDS.contains(&key.as_str()));
            canonical(&Value::Object(fields), CacheControl::Keep)
        }
        _ => canonical(body, CacheControl::Keep),
    };
    Sha256Hash::of(text.as_bytes()).to_string()
}

/// A string `content` as the one text block Claude Code sends it as.
fn text_block(content: &Value) -> Value {
    serde_json::json!({ "type": "text", "text": content })
}

/// `value` as Claude Code's canonical JSON ([`write_canonical`]).
#[cfg(any(test, feature = "test-util"))]
fn canonical(value: &Value, cache_control: CacheControl) -> String {
    let mut out = String::new();
    write_canonical(&mut out, value, cache_control);
    out
}

/// Writes `value` as Claude Code's canonical JSON: object keys sorted by UTF-16 code units, no
/// whitespace, `cache_control` left out unless `cache_control` keeps it, strings and numbers as
/// JavaScript's `JSON.stringify` writes them.
fn write_canonical(out: &mut String, value: &Value, cache_control: CacheControl) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => write_number(out, number),
        Value::String(text) => write_string(out, text),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_canonical(out, item, cache_control);
            }
            out.push(']');
        }
        Value::Object(fields) => {
            let mut keys: Vec<&String> = fields
                .keys()
                .filter(|key| cache_control.writes(key))
                .collect();
            keys.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
            out.push('{');
            for (index, key) in keys.into_iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_string(out, key);
                out.push(':');
                write_canonical(out, &fields[key], cache_control);
            }
            out.push('}');
        }
    }
}

/// Writes `text` as `JSON.stringify` does: the five short escapes, other control characters as
/// `\u00xx`, everything else as itself.
fn write_string(out: &mut String, text: &str) {
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if u32::from(control) < 0x20 => {
                write!(out, "\\u{:04x}", u32::from(control)).expect("writes to a String");
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

/// Writes `number` as JavaScript holds and prints it: an integer it holds exactly as itself,
/// anything else as the double JavaScript parsed, by ECMAScript's Number-to-String rule.
fn write_number(out: &mut String, number: &Number) {
    if let Some(value) = number.as_u64().filter(|value| *value <= MAX_SAFE_INTEGER) {
        write!(out, "{value}").expect("writes to a String");
    } else if let Some(value) = number
        .as_i64()
        .filter(|value| value.unsigned_abs() <= MAX_SAFE_INTEGER)
    {
        write!(out, "{value}").expect("writes to a String");
    } else {
        write_ecmascript_number(out, number.as_f64().unwrap_or(0.0));
    }
}

/// Writes ECMAScript's `Number::toString` of a finite double, from Rust's shortest round-trip
/// digits.
fn write_ecmascript_number(out: &mut String, value: f64) {
    if value == 0.0 {
        out.push('0');
        return;
    }
    if value < 0.0 {
        out.push('-');
    }
    // `{:e}` writes the shortest digits that round-trip, as `d[.ddd]e<exponent>`.
    let scientific = format!("{:e}", value.abs());
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("scientific notation has an exponent");
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let exponent: i32 = exponent
        .parse()
        .expect("scientific notation's exponent is an integer");
    let k = i32::try_from(digits.len()).expect("a double has at most 17 digits");
    let n = exponent + 1;
    let written = if k <= n && n <= 21 {
        let width = usize::try_from(n - k).unwrap_or(0);
        write!(out, "{digits}{:0<width$}", "")
    } else if 0 < n && n <= 21 {
        let (whole, fraction) = digits.split_at(usize::try_from(n).unwrap_or(0));
        write!(out, "{whole}.{fraction}")
    } else if -6 < n && n <= 0 {
        let width = usize::try_from(-n).unwrap_or(0);
        write!(out, "0.{:0<width$}{digits}", "")
    } else {
        let (first, rest) = digits.split_at(1);
        let sign = if n > 0 { '+' } else { '-' };
        if rest.is_empty() {
            write!(out, "{first}e{sign}{}", (n - 1).abs())
        } else {
            write!(out, "{first}.{rest}e{sign}{}", (n - 1).abs())
        }
    };
    written.expect("writes to a String");
}

/// The transcript lines whose blocks Claude Code sends as one message: consecutive `user` lines,
/// or consecutive `assistant` lines of one `message.id`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct RunKey {
    role: String,
    message_id: Option<String>,
}

impl RunKey {
    /// Whether a line of `role` and `message_id` continues this run.
    fn is_joined_by(&self, role: &str, message_id: Option<&str>) -> bool {
        self.role == role
            && (role == "user"
                || message_id.is_some_and(|id| self.message_id.as_deref() == Some(id)))
    }
}

/// The run being hashed: its key, and the hash of `{"content":[` and its blocks so far.
#[derive(Clone)]
struct Run {
    key: RunKey,
    hasher: Sha256,
    blocks: usize,
    lines: usize,
}

/// After a compaction, Claude Code skips the run in progress: none yet, or the key of the run
/// being skipped.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Priming {
    Off,
    Started,
    Skipping(RunKey),
}

/// The fields of a transcript line Claude Code's run hashes depend on: its `type` and `subtype`,
/// and a `user` or `assistant` line's message. Every other field is skipped unparsed, so a lone
/// UTF-16 surrogate in one, which JavaScript writes and `serde_json` refuses, leaves the line
/// readable; one in these fields makes it unreadable.
pub(crate) struct IndexedLine {
    kind: Option<Value>,
    subtype: Option<Value>,
    message: Option<IndexedMessage>,
}

/// A transcript line's fields as [`IndexedLine::parse`] first reads them: the message unparsed,
/// since whether it is read depends on the line's type, which may come after it.
#[derive(Deserialize)]
struct LineFields<'a> {
    #[serde(rename = "type", default)]
    kind: Option<Value>,
    #[serde(default)]
    subtype: Option<Value>,
    #[serde(default, borrow)]
    message: Option<&'a RawValue>,
}

/// The fields of a line's `message` the run index reads; a `message` that isn't an object reads
/// as one with none, as Claude Code reads it.
#[derive(Default)]
struct IndexedMessage {
    role: Option<Value>,
    id: Option<Value>,
    content: Option<Value>,
}

impl<'de> Deserialize<'de> for IndexedMessage {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(IndexedMessageVisitor)
    }
}

/// Reads an [`IndexedMessage`] field by field, skipping the others unparsed. Hand-written, not
/// derived: a derive refuses a message that repeats `role`, `id` or `content`, where this keeps the
/// last, as JavaScript's `JSON.parse` does.
struct IndexedMessageVisitor;

impl<'de> serde::de::Visitor<'de> for IndexedMessageVisitor {
    type Value = IndexedMessage;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a transcript line's message")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut message = IndexedMessage::default();
        while let Some(key) = map.next_key::<String>()? {
            match key.as_str() {
                "role" => message.role = Some(map.next_value()?),
                "id" => message.id = Some(map.next_value()?),
                "content" => message.content = Some(map.next_value()?),
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(message)
    }

    // Any other value is a message with no fields.
    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        Ok(IndexedMessage::default())
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(IndexedMessage::default())
    }

    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(IndexedMessage::default())
    }

    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(IndexedMessage::default())
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(IndexedMessage::default())
    }

    fn visit_str<E: serde::de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(IndexedMessage::default())
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(IndexedMessage::default())
    }
}

impl IndexedLine {
    /// The line `text`, or `None` when it doesn't parse.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let LineFields {
            kind,
            subtype,
            message,
        } = serde_json::from_str(text).ok()?;
        // The index reads only a `user` or `assistant` line's message, so another line's, such as
        // a request blob's, never makes the line unreadable.
        let message = match (kind.as_ref().and_then(Value::as_str), message) {
            (Some("user" | "assistant"), Some(message)) => {
                Some(serde_json::from_str(message.get()).ok()?)
            }
            _ => None,
        };
        Some(Self {
            kind,
            subtype,
            message,
        })
    }
}

/// The run hashes of one transcript file's lines, in file order, as Claude Code computes them.
#[derive(Clone)]
pub(crate) struct RunIndex {
    run: Option<Run>,
    priming: Priming,
}

impl Default for RunIndex {
    fn default() -> Self {
        Self {
            run: None,
            priming: Priming::Off,
        }
    }
}

impl RunIndex {
    /// Notes a line it can't read, which may belong to the run in progress or start the next
    /// one: both are skipped, as after a compaction, so no hash covers a line it never read.
    pub(crate) fn note_unreadable(&mut self) {
        self.restart_primed();
    }

    /// Forgets the run in progress and skips the next one.
    fn restart_primed(&mut self) {
        self.run = None;
        self.priming = Priming::Started;
    }

    /// Notes the transcript line `line`: the hash of its run up to and with it, for a `user` or
    /// `assistant` line Claude Code indexes, else `None`.
    pub(crate) fn note(&mut self, line: &IndexedLine) -> Option<Sha256Hash> {
        fn text(value: Option<&Value>) -> Option<&str> {
            value.and_then(Value::as_str)
        }
        let kind = text(line.kind.as_ref());
        if kind == Some("system") && text(line.subtype.as_ref()) == Some("compact_boundary") {
            self.restart_primed();
            return None;
        }
        if !matches!(kind, Some("user" | "assistant")) {
            return None;
        }
        let message = line.message.as_ref();
        let role = message.and_then(|message| text(message.role.as_ref()));
        let content = message
            .and_then(|message| message.content.as_ref())
            .filter(|content| !content.is_null());
        let (Some(role), Some(content)) = (role, content) else {
            self.run = None;
            self.priming = Priming::Off;
            return None;
        };
        let message_id = message.and_then(|message| text(message.id.as_ref()));
        let key = RunKey {
            role: role.to_owned(),
            message_id: message_id.map(str::to_owned),
        };
        match std::mem::replace(&mut self.priming, Priming::Skipping(key.clone())) {
            Priming::Started => return None,
            Priming::Skipping(skipped) if skipped.is_joined_by(role, message_id) => return None,
            Priming::Off | Priming::Skipping(_) => self.priming = Priming::Off,
        }
        let run = match self.run.take() {
            Some(run) if run.key.is_joined_by(role, message_id) => run,
            _ => Run {
                key,
                hasher: Sha256::new_with_prefix(b"{\"content\":["),
                blocks: 0,
                lines: 0,
            },
        };
        // Only a string content needs a new value; the blocks are otherwise borrowed.
        let string_block;
        let blocks = match content {
            Value::String(_) => {
                string_block = text_block(content);
                std::slice::from_ref(&string_block)
            }
            Value::Array(blocks) => blocks.as_slice(),
            other => std::slice::from_ref(other),
        };
        let mut run = run;
        run.lines += 1;
        let mut canonical = String::new();
        for block in blocks {
            canonical.clear();
            if run.blocks > 0 {
                canonical.push(',');
            }
            write_canonical(&mut canonical, block, CacheControl::Skip);
            run.hasher.update(canonical.as_bytes());
            run.blocks += 1;
        }
        canonical.clear();
        canonical.push_str("],\"role\":");
        write_string(&mut canonical, role);
        canonical.push('}');
        let hash = run
            .hasher
            .clone()
            .chain_update(canonical.as_bytes())
            .finalize();
        self.run = Some(run);
        Some(Sha256Hash::from_bytes(hash.into()))
    }

    /// Whether the line [`Self::note`] last hashed starts its run.
    pub(crate) fn is_run_start(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.lines == 1)
    }
}

/// What [`check_transcript`] found in transcript files.
#[cfg(any(test, feature = "test-util"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DigestTally {
    /// The files checked.
    pub files: u64,
    /// `api-request` lines with a `requestDigest`.
    pub requests: u64,
    /// Of those, the ones whose rebuilt body hashes to their `requestDigest`.
    pub matched: u64,
    /// Of those, the ones whose messages, base or shape the file doesn't hold.
    pub unresolved: u64,
    /// Lines that aren't UTF-8.
    pub non_utf8_lines: u64,
    /// UTF-8 lines that don't parse as JSON, such as one holding a lone UTF-16 surrogate.
    pub unparsed_lines: u64,
    /// Of those, the ones that name an `api-request` line, whose request isn't counted.
    pub unparsed_requests: u64,
}

#[cfg(any(test, feature = "test-util"))]
impl DigestTally {
    /// Whether at least one file and one request were checked, and every request rebuilt to its
    /// digest.
    pub const fn is_complete(&self) -> bool {
        self.files > 0 && self.requests > 0 && self.matched == self.requests
    }
}

#[cfg(any(test, feature = "test-util"))]
impl std::ops::AddAssign for DigestTally {
    fn add_assign(&mut self, other: Self) {
        let Self {
            files,
            requests,
            matched,
            unresolved,
            non_utf8_lines,
            unparsed_lines,
            unparsed_requests,
        } = other;
        self.files += files;
        self.requests += requests;
        self.matched += matched;
        self.unresolved += unresolved;
        self.non_utf8_lines += non_utf8_lines;
        self.unparsed_lines += unparsed_lines;
        self.unparsed_requests += unparsed_requests;
    }
}

/// Rebuilds every request body one transcript file's request replay records describe, and
/// compares it with its `requestDigest`.
///
/// A body is the base's first `keep` messages then the tail, each a blob or a run of lines, the
/// shape's `system` and `tools`, the `params`, and each `cacheControl` value put back at its
/// object.
#[cfg(any(test, feature = "test-util"))]
pub fn check_transcript(file: &[u8]) -> DigestTally {
    use std::collections::{HashMap, HashSet};

    let mut tally = DigestTally {
        files: 1,
        ..DigestTally::default()
    };
    let lines = || {
        file.split(|byte| *byte == b'\n')
            .filter(|raw| !raw.is_empty())
    };

    // The hashes the file's requests name, so only those runs are kept: a run is copied whole at
    // each of its lines, and a long one would otherwise be copied once per line.
    let wanted: HashSet<String> = lines()
        .filter_map(|raw| std::str::from_utf8(raw).ok())
        .filter(|text| text.contains("\"api-request\""))
        .filter_map(|text| serde_json::from_str::<Value>(text).ok())
        .filter_map(|line| line.get("tail").and_then(Value::as_array).cloned())
        .flatten()
        .filter_map(|hash| hash.as_str().map(str::to_owned))
        .collect();
    let mut messages: HashMap<String, Value> = HashMap::new();
    let mut shapes: HashMap<String, Value> = HashMap::new();
    let mut requests: HashMap<String, Value> = HashMap::new();
    let mut index = RunIndex::default();
    let mut run: Vec<Value> = Vec::new();
    for raw in lines() {
        // A line that isn't UTF-8 or doesn't parse is counted as such, and read as Claude Code
        // can't have: no run hash covers it.
        let Ok(text) = std::str::from_utf8(raw) else {
            tally.non_utf8_lines += 1;
            index.note_unreadable();
            continue;
        };
        let Some(line) = IndexedLine::parse(text) else {
            tally.unparsed_lines += 1;
            index.note_unreadable();
            continue;
        };
        let kind = line.kind.as_ref().and_then(Value::as_str);
        if let Some(part @ ("api-request-blob" | "api-request-shape" | "api-request")) = kind {
            // A record line leaves the index as it is; one that doesn't parse whole is counted.
            let Ok(record) = serde_json::from_str::<Value>(text) else {
                tally.unparsed_lines += 1;
                if part == "api-request" {
                    tally.unparsed_requests += 1;
                }
                continue;
            };
            let text_of = |key: &str| record.get(key).and_then(Value::as_str).map(str::to_owned);
            match part {
                "api-request-blob" => {
                    if let (Some(hash), Some(message)) = (text_of("hash"), record.get("message")) {
                        messages.insert(hash, message.clone());
                    }
                }
                "api-request-shape" => {
                    if let (Some(hash), Some(shape)) = (text_of("shapeHash"), record.get("shape")) {
                        shapes.insert(hash, shape.clone());
                    }
                }
                _ => {
                    if let Some(id) = text_of("id") {
                        requests.insert(id, record);
                    }
                }
            }
            continue;
        }
        let Some(hash) = index.note(&line) else {
            continue;
        };
        if index.is_run_start() {
            run.clear();
        }
        let Some(message) = &line.message else {
            continue;
        };
        match &message.content {
            Some(Value::Array(blocks)) => run.extend(blocks.iter().cloned()),
            Some(content @ Value::String(_)) => run.push(text_block(content)),
            Some(other) => run.push(other.clone()),
            None => {}
        }
        let hash = hash.to_string();
        if wanted.contains(&hash) {
            messages.insert(
                hash,
                serde_json::json!({ "content": run.clone(), "role": message.role }),
            );
        }
    }

    for request in requests.values() {
        let Some(digest) = request.get("requestDigest").and_then(Value::as_str) else {
            continue;
        };
        tally.requests += 1;
        match rebuilt_body(request, &requests, &messages, &shapes) {
            Some(body) if request_digest(&body) == digest => tally.matched += 1,
            Some(_) => {}
            None => tally.unresolved += 1,
        }
    }
    tally
}

/// The body `request` describes, or `None` when the file lacks one of its parts.
#[cfg(any(test, feature = "test-util"))]
fn rebuilt_body(
    request: &Value,
    requests: &std::collections::HashMap<String, Value>,
    messages: &std::collections::HashMap<String, Value>,
    shapes: &std::collections::HashMap<String, Value>,
) -> Option<Value> {
    // The request's hashes: its base's first `keep`, then its tail, walking `base`.
    let mut chain = vec![request];
    while let Some(base) = chain.last()?.get("base").and_then(Value::as_str) {
        if chain.len() > requests.len() {
            return None;
        }
        chain.push(requests.get(base)?);
    }
    let mut hashes: Vec<&str> = Vec::new();
    for link in chain.iter().rev() {
        let keep = usize::try_from(link.get("keep").and_then(Value::as_u64).unwrap_or(0)).ok()?;
        if keep > hashes.len() {
            return None;
        }
        hashes.truncate(keep);
        hashes.extend(
            link.get("tail")?
                .as_array()?
                .iter()
                .filter_map(Value::as_str),
        );
    }
    let mut body = request
        .get("params")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let shape = shapes.get(request.get("shapeHash")?.as_str()?)?;
    for key in ["system", "tools"] {
        if let Some(part) = shape.get(key) {
            body.insert(key.to_owned(), part.clone());
        }
    }
    let sent: Vec<Value> = hashes
        .iter()
        .map(|hash| {
            let mut message = messages.get(*hash)?.clone();
            if message["content"].is_string() {
                message["content"] = Value::Array(vec![text_block(&message["content"])]);
            }
            Some(message)
        })
        .collect::<Option<_>>()?;
    body.insert("messages".to_owned(), Value::Array(sent));
    let mut body = Value::Object(body);
    for mark in request
        .get("cacheControl")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let mut target = &mut body;
        for step in mark.get("path")?.as_array()? {
            target = match step {
                Value::String(key) => target.get_mut(key.as_str())?,
                Value::Number(at) => target.get_mut(usize::try_from(at.as_u64()?).ok()?)?,
                _ => return None,
            };
        }
        target
            .as_object_mut()?
            .insert(CACHE_CONTROL.to_owned(), mark.get("value")?.clone());
    }
    Some(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Messages and transcript lines with the hashes Claude Code 2.1.325 gives them: a `message`'s
    /// own, and those of the runs a `line` adds when the lines are read in order. Lines 5 and 6
    /// hold no lone surrogate, which `serde_json` refuses (`run_hash`'s tests cover a line that
    /// holds one); their hashes are those Node's `JSON.stringify` gives, with Claude Code's key
    /// order and run rule.
    // Not under `tests/fixtures/`, which holds only the capture generator's output, as
    // `the_committed_fixture_files_are_the_generators` checks.
    const FIXTURE: &str = include_str!("request_hash_fixture.jsonl");

    #[test]
    fn every_fixture_hash_matches_claude_codes_own() {
        let mut index = RunIndex::default();
        let mut indexed = std::collections::HashSet::new();
        for (number, line) in FIXTURE.lines().enumerate() {
            let entry: Value = serde_json::from_str(line).expect("a JSON line");
            let expected = &entry["expected"];
            if let Some(message) = entry.get("message") {
                assert_eq!(
                    Some(message_hash(message).to_string().as_str()),
                    expected["hash"].as_str(),
                    "line {}",
                    number + 1
                );
                continue;
            }
            let transcript_line = &entry["line"];
            // The fixture names each hash once, and starts over at a compaction.
            if transcript_line["subtype"] == "compact_boundary" {
                indexed.clear();
            }
            let transcript_line =
                IndexedLine::parse(&transcript_line.to_string()).expect("a transcript line");
            let added: Vec<String> = index
                .note(&transcript_line)
                .filter(|hash| indexed.insert(*hash))
                .map(|hash| hash.to_string())
                .into_iter()
                .collect();
            let expected: Vec<&str> = expected["run_hashes_added"]
                .as_array()
                .expect("a list")
                .iter()
                .filter_map(Value::as_str)
                .collect();
            assert_eq!(added, expected, "line {}", number + 1);
        }
    }

    #[test]
    fn a_request_digest_keeps_cache_control_and_leaves_out_the_skipped_body_fields() {
        let body = serde_json::json!({
            "stream": true,
            "metadata": { "user_id": "u" },
            "model": "m",
            "messages": [{ "role": "user", "content": [
                { "type": "text", "text": "hi", "cache_control": { "type": "ephemeral" } },
            ] }],
        });
        // SHA-256 of {"messages":[{"content":[{"cache_control":{"type":"ephemeral"},"text":"hi",
        // "type":"text"}],"role":"user"}],"model":"m"}, without the line break.
        let expected = "fc2290c648cffe4a97b1d3f1ecd7fe299598bfda0a4f0e4f9cc76b51327709a0";
        assert_eq!(request_digest(&body), expected);
    }

    #[test]
    fn numbers_print_as_javascript_prints_them() {
        let cases = [
            ("0.5", "0.5"),
            ("1e-7", "1e-7"),
            ("0.000001", "0.000001"),
            ("0.000123", "0.000123"),
            ("1e21", "1e+21"),
            ("1.5e300", "1.5e+300"),
            ("123.456", "123.456"),
            ("-2.5e-9", "-2.5e-9"),
            ("1e20", "100000000000000000000"),
            ("18446744073709551615", "18446744073709552000"),
            ("-0", "0"),
            ("42", "42"),
            // Full-precision decimals, as `node` prints `JSON.stringify(JSON.parse(text))`: each
            // needs a correctly rounded parse.
            ("985.6906946328695", "985.6906946328695"),
            ("212.91890726713459", "212.91890726713459"),
            ("1.2345678901234567e-7", "1.2345678901234566e-7"),
            ("5e-324", "5e-324"),
            ("1.7976931348623157e308", "1.7976931348623157e+308"),
            ("9007199254740993", "9007199254740992"),
        ];
        for (json, javascript) in cases {
            let number = serde_json::from_str(json).expect("a number");
            assert_eq!(canonical(&number, CacheControl::Skip), javascript, "{json}");
        }
    }

    /// A transcript file of `lines`, one JSON value a line.
    fn transcript_file(lines: &[Value]) -> Vec<u8> {
        lines
            .iter()
            .flat_map(|line| format!("{line}\n").into_bytes())
            .collect()
    }

    #[test]
    fn a_request_that_rebuilds_completes_the_check() {
        let prompt = serde_json::json!({
            "type": "user", "uuid": "u-1", "message": { "role": "user", "content": "Hi." },
        });
        let run = RunIndex::default()
            .note(&IndexedLine::parse(&prompt.to_string()).expect("a transcript line"))
            .expect("a user line has a run hash");
        let shape = serde_json::json!({ "system": "Be brief.", "tools": [] });
        let body = serde_json::json!({
            "model": "m", "system": "Be brief.", "tools": [],
            "messages": [{ "role": "user", "content": [{ "type": "text", "text": "Hi." }] }],
        });
        let request = |digest: &str| {
            serde_json::json!({
                "type": "api-request", "id": "r-1", "keep": 0, "tail": [run.to_string()],
                "shapeHash": "s-1", "params": { "model": "m" }, "requestDigest": digest,
            })
        };
        let shape_line = serde_json::json!({
            "type": "api-request-shape", "shapeHash": "s-1", "shape": shape,
        });
        let tally = check_transcript(&transcript_file(&[
            prompt.clone(),
            shape_line.clone(),
            request(&request_digest(&body)),
        ]));
        assert_eq!((tally.requests, tally.matched, tally.unresolved), (1, 1, 0));
        assert!(tally.is_complete());

        // A digest the body doesn't hash to fails the check.
        let wrong = check_transcript(&transcript_file(&[prompt, shape_line, request("0")]));
        assert_eq!((wrong.requests, wrong.matched), (1, 0));
        assert!(!wrong.is_complete());
    }

    #[test]
    fn a_request_restores_cache_control_on_a_blob_kept_from_its_base() {
        let message = serde_json::json!({ "role": "user", "content": "hi" });
        let hash = message_hash(&message).to_string();
        let shape =
            serde_json::json!({ "type": "api-request-shape", "shapeHash": "s", "shape": {} });
        let blob =
            serde_json::json!({ "type": "api-request-blob", "hash": hash, "message": message });
        let base = serde_json::json!({ "type": "api-request", "id": "base", "tail": [hash] });
        let body = serde_json::json!({
            "messages": [{ "role": "user", "content": [
                { "type": "text", "text": "hi", "cache_control": { "type": "ephemeral" } },
            ] }],
        });
        let request = |keep| {
            serde_json::json!({
                "type": "api-request", "id": "next", "base": "base", "keep": keep, "tail": [],
                "shapeHash": "s", "requestDigest": request_digest(&body),
                "cacheControl": [{ "path": ["messages", 0, "content", 0], "value": { "type": "ephemeral" } }],
            })
        };
        let mut lines = [shape, blob, base, request(1)];
        assert!(check_transcript(&transcript_file(&lines)).is_complete());

        // Keeping more messages than the base holds must not silently truncate to its length.
        lines[3] = request(2);
        let tally = check_transcript(&transcript_file(&lines));
        assert_eq!((tally.matched, tally.unresolved), (0, 1));
    }

    #[test]
    fn adding_transcript_tallies_preserves_every_count() {
        let file = DigestTally {
            files: 1,
            requests: 2,
            matched: 1,
            unresolved: 1,
            non_utf8_lines: 1,
            unparsed_lines: 3,
            unparsed_requests: 1,
        };
        let mut total = DigestTally::default();
        total += file;
        assert_eq!(total, file);
        total += file;
        assert_eq!(
            total,
            DigestTally {
                files: 2,
                requests: 4,
                matched: 2,
                unresolved: 2,
                non_utf8_lines: 2,
                unparsed_lines: 6,
                unparsed_requests: 2,
            }
        );
    }

    #[test]
    fn a_request_whose_parts_the_file_lacks_or_no_file_fails_the_check() {
        // A tail hash that names no blob and no run, as a wrong run hash leaves it.
        let request = serde_json::json!({
            "type": "api-request", "id": "r-1", "keep": 0, "tail": ["ab".repeat(32)],
            "shapeHash": "s-1", "requestDigest": "cd".repeat(32),
        });
        let tally = check_transcript(&transcript_file(&[request]));
        assert_eq!(
            tally,
            DigestTally {
                files: 1,
                requests: 1,
                unresolved: 1,
                ..DigestTally::default()
            }
        );
        assert!(!tally.is_complete());
        assert!(!DigestTally::default().is_complete(), "no file checked");
        let no_file = DigestTally {
            files: 0,
            requests: 1,
            matched: 1,
            unresolved: 0,
            non_utf8_lines: 0,
            unparsed_lines: 0,
            unparsed_requests: 0,
        };
        assert!(!no_file.is_complete());
        let lines_only = transcript_file(&[serde_json::json!({ "type": "user" })]);
        assert!(
            !check_transcript(&lines_only).is_complete(),
            "no request checked"
        );
    }

    #[test]
    fn lines_that_are_not_utf8_or_json_are_counted() {
        let mut file = b"\xff\xfe\n".to_vec();
        file.extend_from_slice(br#"{"type":"user","message":{"role":"user","content":"\ud800"}}"#);
        file.push(b'\n');
        file.extend_from_slice(br#"{"type":"api-request","id":"r-1","params":{"x":"\ud800"}}"#);
        file.push(b'\n');
        let tally = check_transcript(&file);
        assert_eq!(
            tally,
            DigestTally {
                files: 1,
                non_utf8_lines: 1,
                unparsed_lines: 2,
                unparsed_requests: 1,
                ..DigestTally::default()
            }
        );
    }

    #[test]
    fn a_message_that_is_no_object_ends_the_run_as_a_line_with_no_content() {
        let line = |text: &str| IndexedLine::parse(text).expect("a readable line");
        let mut index = RunIndex::default();
        let first = index.note(&line(
            r#"{"type":"user","message":{"role":"user","content":"a"}}"#,
        ));
        assert!(first.is_some());
        for message in [r#""text""#, "[1, {}]", "7", "true"] {
            let other = line(&format!(r#"{{"type":"user","message":{message}}}"#));
            assert_eq!(index.note(&other), None, "{message}");
        }
        // The next user line starts a run of its own, as after a line with no content, unskipped.
        let next = index.note(&line(
            r#"{"type":"user","message":{"role":"user","content":"a"}}"#,
        ));
        assert_eq!(next, first);
    }

    #[test]
    fn a_lone_surrogate_in_a_field_the_index_does_not_read_leaves_the_line_readable() {
        let readable = [
            r#"{"type":"assistant","message":{"role":"assistant","id":"m","content":[],"usage":{"note":"\ud800"}}}"#,
            // A request blob's message, which no run holds.
            r#"{"type":"api-request-blob","hash":"h","message":{"role":"user","content":"\ud800"}}"#,
        ];
        for line in readable {
            assert!(IndexedLine::parse(line).is_some(), "{line}");
        }
        let unreadable = r#"{"type":"user","message":{"role":"user","content":"\ud800"}}"#;
        assert!(IndexedLine::parse(unreadable).is_none());
    }

    /// The hash of each line of `lines` the index hashes, noting a line it can't parse as
    /// unreadable, as `RunHash::link` does.
    fn noted(lines: &[&str]) -> Vec<Option<String>> {
        let mut index = RunIndex::default();
        let mut hashes = Vec::with_capacity(lines.len());
        for text in lines {
            let Some(line) = IndexedLine::parse(text) else {
                index.note_unreadable();
                hashes.push(None);
                continue;
            };
            hashes.push(index.note(&line).map(|hash| hash.to_string()));
        }
        hashes
    }

    // A request blob holding a lone surrogate between two lines leaves the run index as it is, as
    // Claude Code's run hashes pass over a line of another type: the hashes are those Node's
    // `JSON.stringify` gives the runs without the blob.
    #[test]
    fn a_request_blob_with_a_lone_surrogate_leaves_the_runs_around_it_hashed() {
        let first = r#"{"type":"user","message":{"role":"user","content":"A"}}"#;
        let blob = r#"{"type":"api-request-blob","hash":"h","message":{"role":"user","content":"\ud800"}}"#;
        let joining = r#"{"type":"user","message":{"role":"user","content":"B"}}"#;
        let answer = r#"{"type":"assistant","message":{"role":"assistant","id":"m-1","content":[{"type":"text","text":"X"}]}}"#;
        // The prompt `B` joins `A`'s run; the answer `X` starts its own.
        let joined = "a2389205e45c268b7fe3c764a30aa620a66e8c05187dac7195e47705d078435e";
        let answered = "3d7ff8dbcb48ec882cb49e114116023d33c6e9801e7e06decefa7b1ddbbf81d2";
        assert_eq!(noted(&[first, blob, joining])[2].as_deref(), Some(joined));
        assert_eq!(noted(&[first, blob, answer])[2].as_deref(), Some(answered));

        // The digest check rebuilds a request that names the joined run.
        let body = serde_json::json!({
            "model": "m", "system": "Be brief.", "tools": [],
            "messages": [{ "role": "user", "content": [
                { "type": "text", "text": "A" }, { "type": "text", "text": "B" },
            ] }],
        });
        let shape = serde_json::json!({
            "type": "api-request-shape", "shapeHash": "s-1",
            "shape": { "system": "Be brief.", "tools": [] },
        });
        let request = serde_json::json!({
            "type": "api-request", "id": "r-1", "keep": 0, "tail": [joined], "shapeHash": "s-1",
            "params": { "model": "m" }, "requestDigest": request_digest(&body),
        });
        let mut file = [first, blob, joining].join("\n").into_bytes();
        file.push(b'\n');
        file.extend(transcript_file(&[shape, request]));
        let tally = check_transcript(&file);
        assert_eq!((tally.requests, tally.matched), (1, 1), "{tally:?}");
    }

    /// Any JSON value of a few shapes.
    fn any_json() -> impl proptest::strategy::Strategy<Value = Value> {
        use proptest::prelude::*;
        prop_oneof![
            Just(Value::Null),
            any::<bool>().prop_map(Value::from),
            any::<i64>().prop_map(Value::from),
            any::<String>().prop_map(Value::from),
            Just(serde_json::json!([{ "type": "text", "text": "t" }, 7])),
            Just(serde_json::json!({ "role": 1 })),
        ]
    }

    /// A transcript line of the types the index tells apart, whose message is an object of the
    /// fields it reads or any other value.
    fn any_transcript_line() -> impl proptest::strategy::Strategy<Value = String> {
        use proptest::prelude::*;
        let kind = prop_oneof![
            Just("user"),
            Just("assistant"),
            Just("system"),
            Just("attachment")
        ];
        let subtype = prop_oneof![Just(None), Just(Some("compact_boundary"))];
        let role = prop_oneof![
            Just(Value::from("user")),
            Just(Value::from("assistant")),
            any_json()
        ];
        let id = prop_oneof![
            Just(Value::from("m-1")),
            Just(Value::from("m-2")),
            any_json()
        ];
        let content = prop_oneof![
            "[a-z]{0,3}".prop_map(Value::from),
            Just(serde_json::json!([{ "type": "text", "text": "x" }])),
            any_json()
        ];
        let message = prop_oneof![
            (role, id, content).prop_map(
                |(role, id, content)| serde_json::json!({ "role": role, "id": id, "content": content })
            ),
            any_json()
        ];
        (kind, subtype, message).prop_map(|(kind, subtype, message)| {
            serde_json::json!({ "type": kind, "subtype": subtype, "message": message }).to_string()
        })
    }

    proptest::proptest! {
        // Reading and noting any lines, as the linker does, never panics.
        #[test]
        fn noting_any_lines_never_panics(
            lines in proptest::collection::vec(proptest::prelude::any::<String>(), 0..8)
        ) {
            noted(&lines.iter().map(String::as_str).collect::<Vec<_>>());
        }

        // Nor do lines that reach each of the reader's and the index's branches.
        #[test]
        fn noting_any_transcript_lines_never_panics(
            lines in proptest::collection::vec(any_transcript_line(), 0..12)
        ) {
            noted(&lines.iter().map(String::as_str).collect::<Vec<_>>());
        }

        // A double in a transcript prints as JavaScript prints it only when it parses exactly.
        #[test]
        fn any_double_prints_as_javascript_prints_it(
            x in proptest::num::f64::NORMAL | proptest::num::f64::SUBNORMAL | proptest::num::f64::ZERO
        ) {
            let number: Value = serde_json::from_str(&format!("{x:?}")).expect("a number");
            let mut javascript = String::new();
            write_ecmascript_number(&mut javascript, x);
            proptest::prop_assert_eq!(canonical(&number, CacheControl::Skip), javascript);
        }
    }
}
