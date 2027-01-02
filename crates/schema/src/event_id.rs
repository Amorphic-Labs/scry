//! `event_id` and the link stage's unit digest.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    ClaudeCodeApiRequestRow, CoreRow, CoreTable, CountedIn, ExtId, HarnessKind, HarnessVersion,
    LlmCallRow, NativeId, RangeCountKey, RecordKind, SessionRow, SpanId, StreamName, TraceId,
    TurnRow, UncountedReason,
};

/// The separator between key parts, the ASCII unit separator, which the types of an id's key
/// parts reject (`check_key_part`).
pub(crate) const KEY_SEPARATOR: u8 = 0x1F;

/// A core row's deterministic id: the first 16 bytes of SHA-256 over its canonical key
/// string. Sent on the wire and in JSON as 32 lowercase hex characters.
///
/// `E` names the entity the id points at, so a column that always points at one entity
/// ([`SessionId`], [`TurnId`]) can't take another's id. A column that can point at several
/// kinds, such as a row's own `event_id` or a link's ends, keeps the default, [`AnyEntity`];
/// a typed id converts into it with `From`. The type never changes the bytes or the text.
pub struct EventId<E = AnyEntity>([u8; 16], PhantomData<fn() -> E>);

/// The id of a `core_session` row.
pub type SessionId = EventId<SessionRow>;

/// The id of a `core_turn` row.
pub type TurnId = EventId<TurnRow>;

/// The id of a `core_llm_call` row.
pub type LlmCallId = EventId<LlmCallRow>;

/// The id of a `core_claude_code_api_request` row.
pub type ClaudeCodeApiRequestId = EventId<ClaudeCodeApiRequestRow>;

/// The entity of an id that may point at any core row.
#[expect(
    clippy::empty_enums,
    reason = "this marker needs a distinct name and no values"
)]
#[derive(Debug)]
pub enum AnyEntity {}

/// An entity whose rows other rows point at by id. Implemented only in this crate.
pub trait Entity: sealed::Sealed {
    /// The table the entity's rows live in, which leads its `event_id` key.
    const TABLE: CoreTable;
}

mod sealed {
    pub trait Sealed {}
}

impl sealed::Sealed for SessionRow {}
impl sealed::Sealed for TurnRow {}
impl sealed::Sealed for LlmCallRow {}
impl sealed::Sealed for ClaudeCodeApiRequestRow {}

impl Entity for SessionRow {
    const TABLE: CoreTable = CoreTable::Session;
}

impl Entity for TurnRow {
    const TABLE: CoreTable = CoreTable::Turn;
}

impl Entity for LlmCallRow {
    const TABLE: CoreTable = CoreTable::LlmCall;
}

impl Entity for ClaudeCodeApiRequestRow {
    const TABLE: CoreTable = CoreTable::ClaudeCodeApiRequest;
}

/// Who names an entity's native ids: the second part of an `event_id` key.
#[derive(Clone, Copy, Debug)]
pub enum Owner<'a> {
    /// A harness keys its own entities by its kind (`claude-code`).
    Harness(&'a HarnessKind),
    /// A connector keys its entities by its id (`atuin`).
    Connector(&'a ExtId),
}

impl Owner<'_> {
    fn as_str(&self) -> &str {
        match self {
            Self::Harness(kind) => kind.as_str(),
            Self::Connector(id) => id.as_str(),
        }
    }
}

/// Hashes `<entity>␟<owner>␟<part>␟…` with SHA-256. A [`NativeId`] never holds 0x1F, so two
/// keys never alias.
fn key_hash(table: CoreTable, owner: Owner<'_>, parts: &[&NativeId]) -> [u8; 16] {
    let parts = std::iter::once(owner.as_str()).chain(parts.iter().map(|part| part.as_str()));
    first_16(&separated_digest(table.entity().as_bytes(), parts))
}

/// SHA-256 over `<prefix>␟<part>␟<part>…`, the form of every key scry hashes.
pub(crate) fn separated_digest<'a>(
    prefix: &[u8],
    parts: impl IntoIterator<Item = &'a str>,
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(prefix);
    for part in parts {
        hasher.update([KEY_SEPARATOR]);
        hasher.update(part.as_bytes());
    }
    hasher.finalize().into()
}

impl<E: Entity> EventId<E> {
    /// Derives the id of an `E` row from its owner and native id parts, keyed on
    /// `E::TABLE`. The same key in a connector's SQL, `substring(SHA256(…), 1, 16)`, gives the
    /// same id.
    ///
    /// The parts MUST be the thing's own native ids: never the stream, file, offset, arrival
    /// time or host, and never the session id when the native id is globally unique.
    pub fn derive(owner: Owner<'_>, parts: &[&NativeId]) -> Self {
        Self::from_bytes(key_hash(E::TABLE, owner, parts))
    }
}

impl EventId {
    /// Derives the id of a `table` row as [`EventId::derive`] does, for a row keyed on its
    /// own native ids that no column points at by type: a facet the record can't tie to its
    /// entity, or an end fact that doesn't name its step.
    pub fn derive_in(table: CoreTable, owner: Owner<'_>, parts: &[&NativeId]) -> Self {
        Self::from_bytes(key_hash(table, owner, parts))
    }

    /// The id of a `table` row keyed on one OTel span, as [`EventId::derive_in`] derives it from
    /// the span's trace and span ids as native ids.
    pub fn for_span(
        table: CoreTable,
        owner: Owner<'_>,
        trace_id: &TraceId,
        span_id: &SpanId,
    ) -> Self {
        // Hex never holds the separator, so both ids are key parts as they stand.
        let parts = [owner.as_str(), trace_id.as_str(), span_id.as_str()];
        Self::from_bytes(first_16(&separated_digest(
            table.entity().as_bytes(),
            parts,
        )))
    }
}

impl EventId {
    /// A `core_pipeline_range` row's id: the first 16 bytes of SHA-256 over
    /// `pipeline_range␟<counts token>␟<stream>␟<harness version>␟<kind>␟<session>␟<block>␟<hour>`,
    /// with an empty part for a harness version, kind, session or block `key` doesn't hold, and
    /// the hour in nanoseconds since the epoch. `counts_token` names the normalizer, its version,
    /// the raw table and the pass's range or the replay, so a rerun gives the same id; the tenant
    /// is the existence check's other key.
    pub fn for_range_count(counts_token: &str, key: &RangeCountKey) -> Self {
        let (session, block) = match key.counted_in {
            CountedIn::Session(session) => (session.to_string(), String::new()),
            CountedIn::Block(block) => (String::new(), block.to_string()),
        };
        let hour = key
            .hour()
            .timestamp_nanos_opt()
            .unwrap_or_default()
            .to_string();
        let parts = [
            counts_token,
            key.stream.as_str(),
            key.harness_version
                .as_ref()
                .map_or("", HarnessVersion::as_str),
            key.record_kind.as_ref().map_or("", RecordKind::as_str),
            &session,
            &block,
            &hour,
        ];
        Self::from_bytes(first_16(&separated_digest(b"pipeline_range", parts)))
    }
}

/// What one raw record holds, digested once for the ids of all its extra fields' rows
/// ([`EventId::for_extra_field`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordDigest([u8; 32]);

impl RecordDigest {
    /// SHA-256 over `content`, the parts of what the record holds: a log's body and harness
    /// attributes, a span's trace and span ids, or a metric point's name, time and attributes.
    /// A re-sent record holds the same, so it gives the same digest.
    pub fn new<'a>(content: impl IntoIterator<Item = &'a str>) -> Self {
        Self(separated_digest(b"record", content))
    }
}

impl EventId {
    /// A `core_content_extra_fields` row's id: the first 16 bytes of SHA-256 over
    /// `content_extra_fields␟<stream>␟<session>␟<path>␟<record>`, where `session` is the
    /// record's session id's bytes (empty when it names none) and `record` its content's digest,
    /// so a re-sent record gives the same id; the tenant is the existence check's other key.
    pub fn for_extra_field(
        stream: &StreamName,
        session_id: Option<SessionId>,
        path: &str,
        record: &RecordDigest,
    ) -> Self {
        let session = session_id.as_ref().map_or(&[][..], |id| &id.as_bytes()[..]);
        let mut hasher = Sha256::new();
        hasher.update(CoreTable::ContentExtraFields.entity().as_bytes());
        for part in [
            stream.as_str().as_bytes(),
            session,
            path.as_bytes(),
            &record.0,
        ] {
            hasher.update([KEY_SEPARATOR]);
            hasher.update(part);
        }
        Self::from_bytes(first_16(&hasher.finalize()))
    }
}

impl EventId {
    /// A holder's observation of a source record. A retry may have a different
    /// raw block number. Identical lines at the same offset in separate files
    /// must survive independently when only one file receives a correction.
    pub fn for_call_copy(
        stream: &StreamName,
        session: SessionId,
        file: Option<EventId>,
        offset: Option<u64>,
        record: &RecordDigest,
        slot: u64,
        part: u32,
    ) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(CoreTable::CallCopy.entity().as_bytes());
        hasher.update([KEY_SEPARATOR]);
        hasher.update(stream.as_str().as_bytes());
        hasher.update([KEY_SEPARATOR]);
        hasher.update(session.as_bytes());
        hasher.update(record.0);
        if let Some(file) = file {
            hasher.update(file.as_bytes());
        }
        if let Some(offset) = offset {
            hasher.update(offset.to_le_bytes());
        }
        hasher.update(slot.to_le_bytes());
        hasher.update(part.to_le_bytes());
        Self::from_bytes(first_16(&hasher.finalize()))
    }

    /// A `core_uncounted_record` row's id: the first 16 bytes of SHA-256 over
    /// `uncounted_record␟<stream>␟<session>␟<offset>␟<reason>␟<record>`, where `session` is as in
    /// [`Self::for_extra_field`], `offset` where the record's line starts in its file (empty for a
    /// record of no file), which tells two lines cut to the same text apart, and `record` its
    /// content's digest.
    pub fn for_uncounted_record(
        stream: &StreamName,
        session_id: Option<SessionId>,
        offset: Option<u64>,
        reason: UncountedReason,
        record: &RecordDigest,
    ) -> Self {
        let session = session_id.as_ref().map_or(&[][..], |id| &id.as_bytes()[..]);
        let offset = offset.map_or_else(String::new, |offset| offset.to_string());
        let mut hasher = Sha256::new();
        hasher.update(CoreTable::UncountedRecord.entity().as_bytes());
        for part in [
            stream.as_str().as_bytes(),
            session,
            offset.as_bytes(),
            reason.as_str().as_bytes(),
            &record.0,
        ] {
            hasher.update([KEY_SEPARATOR]);
            hasher.update(part);
        }
        Self::from_bytes(first_16(&hasher.finalize()))
    }
}

impl<E> EventId<E> {
    /// The id's 16 bytes, as ClickHouse stores them in `FixedString(16)`.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Wraps 16 bytes read from a `FixedString(16)` column.
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes, PhantomData)
    }

    /// The same id under another entity, for a row whose own `event_id` is known to be an
    /// `F`'s.
    pub(crate) const fn retype<F>(self) -> EventId<F> {
        EventId(self.0, PhantomData)
    }
}

impl<E: Entity> From<EventId<E>> for EventId {
    fn from(id: EventId<E>) -> Self {
        id.retype()
    }
}

impl<E> Clone for EventId<E> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<E> Copy for EventId<E> {}

impl<E> PartialEq for EventId<E> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<E> Eq for EventId<E> {}

impl<E> PartialOrd for EventId<E> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<E> Ord for EventId<E> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.cmp(&other.0)
    }
}

impl<E> Hash for EventId<E> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

/// A hash of what a linker read for one unit.
///
/// It covers the sorted (`event_id`, `normalizer_version`) pairs of the rows, so a new row or
/// a row rewritten by a normalizer replay changes it, and with it the batch's insert token.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct UnitDigest([u8; 16]);

impl UnitDigest {
    /// Hashes each row's `event_id` and `normalizer_version` in sorted order, so the digest
    /// doesn't depend on read order.
    pub fn of<'a>(rows: impl IntoIterator<Item = &'a CoreRow>) -> Self {
        let mut keys: Vec<(EventId, u32)> = rows
            .into_iter()
            .map(|row| {
                let header = row.header();
                (header.event_id, header.normalizer_version)
            })
            .collect();
        keys.sort_unstable();
        let mut hasher = Sha256::new();
        for (id, version) in &keys {
            hasher.update(id.as_bytes());
            hasher.update(version.to_be_bytes());
        }
        Self(first_16(&hasher.finalize()))
    }

    /// The digest's 16 bytes.
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Wraps 16 bytes read from a `FixedString(16)` column.
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }
}

/// A SHA-256 hash, as Claude Code's request records name a message or a request's shape by one,
/// and as scry notices a changed text, such as a migration's or a certified plan's SQL.
///
/// A `tail` entry, a blob's `hash`, a `shapeHash`, a stored run hash (`core_link.hash`) and a
/// migration's checksum are each one. Its text is 64 lowercase hex characters, as the records
/// write it; ClickHouse stores a record's hash as its 32 bytes in `FixedString(32)`, and a
/// migration's checksum as the text.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sha256Hash([u8; 32]);

impl Sha256Hash {
    /// The hash's 32 bytes, as ClickHouse stores them in `FixedString(32)`.
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Wraps 32 bytes read from a `FixedString(32)` column.
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// The SHA-256 hash of `bytes`.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(Sha256::digest(bytes).into())
    }
}

/// A text that isn't 64 lowercase hex characters.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid SHA-256 hash `{value}`: expected 64 lowercase hex characters")]
pub struct InvalidSha256HashError {
    value: Box<str>,
}

impl FromStr for Sha256Hash {
    type Err = InvalidSha256HashError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        parse_hex(text)
            .map(Self)
            .ok_or_else(|| InvalidSha256HashError { value: text.into() })
    }
}

impl fmt::Display for Sha256Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

impl fmt::Debug for Sha256Hash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256Hash({self})")
    }
}

impl Serialize for Sha256Hash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Sha256Hash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

fn first_16(digest: &[u8]) -> [u8; 16] {
    digest
        .get(..16)
        .and_then(|head| head.try_into().ok())
        .expect("SHA-256 digests are 32 bytes")
}

/// A text that isn't 32 lowercase hex characters.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid id `{value}`: expected 32 lowercase hex characters")]
pub struct InvalidHexIdError {
    value: Box<str>,
}

fn parse_hex_16(s: &str) -> Result<[u8; 16], InvalidHexIdError> {
    parse_hex(s).ok_or_else(|| InvalidHexIdError { value: s.into() })
}

/// The `N` bytes `s` writes as `2 * N` lowercase hex characters; `None` when it is anything else.
fn parse_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let nibble = |digit: u8| match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    };
    if s.len() != 2 * N {
        return None;
    }
    let mut bytes = [0; N];
    let (pairs, _) = s.as_bytes().as_chunks::<2>();
    for (byte, &[high, low]) in bytes.iter_mut().zip(pairs) {
        *byte = (nibble(high)? << 4) | nibble(low)?;
    }
    Some(bytes)
}

fn write_hex(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    bytes.iter().try_for_each(|b| write!(f, "{b:02x}"))
}

impl<E> fmt::Display for EventId<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

impl<E> fmt::Debug for EventId<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EventId({self})")
    }
}

impl<E> FromStr for EventId<E> {
    type Err = InvalidHexIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_hex_16(s).map(Self::from_bytes)
    }
}

impl fmt::Display for UnitDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

impl fmt::Debug for UnitDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UnitDigest({self})")
    }
}

impl FromStr for UnitDigest {
    type Err = InvalidHexIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_hex_16(s).map(Self)
    }
}

impl<E> Serialize for EventId<E> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de, E> Deserialize<'de> for EventId<E> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

impl Serialize for UnitDigest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for UnitDigest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::fixtures::session_end;

    fn native(text: &str) -> NativeId {
        text.parse().expect("valid native id")
    }

    #[test]
    fn a_hash_of_bytes_is_their_sha256_as_lowercase_hex() {
        assert_eq!(
            Sha256Hash::of(b"").to_string(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            Sha256Hash::of(b"abc").to_string(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn a_sha256_hash_reads_only_64_lowercase_hex_characters() {
        let text = "0123456789abcdef".repeat(4);
        let parsed: Sha256Hash = text.parse().expect("64 lowercase hex characters");
        assert_eq!(parsed.to_string(), text);
        assert!(format!("{parsed:?}").contains(&text));
        assert_eq!(
            parsed.as_bytes()[..8],
            [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]
        );
        for invalid in [
            "",
            &text[..62],
            &format!("{text}00"),
            &text.to_uppercase(),
            &format!("{}g", &text[..63]),
        ] {
            assert!(invalid.parse::<Sha256Hash>().is_err(), "{invalid}");
        }
    }

    // Computed with ClickHouse 26.3.62.3 (`clickhouse local`):
    // lower(hex(substring(SHA256('llm_call\x1Fclaude-code\x1Freq_011CTestVector'), 1, 16)))
    #[test]
    fn derive_matches_clickhouse_sha256() {
        let call = EventId::<LlmCallRow>::derive(
            Owner::Harness(&HarnessKind::ClaudeCode),
            &[&native("req_011CTestVector")],
        );
        assert_eq!(call.to_string(), "ed804d88aa134d41740a58d61b23649c");

        let synthetic: HarnessKind = "synthetic".parse().expect("valid kind");
        let session = SessionId::derive(Owner::Harness(&synthetic), &[&native("s-1")]);
        assert_eq!(session.to_string(), "caf96450f3ddeb007b57f12c47c46f06");
    }

    #[test]
    fn a_span_keys_on_its_trace_and_span_ids_as_native_ids() {
        let synthetic: HarnessKind = "synthetic".parse().expect("valid kind");
        let owner = Owner::Harness(&synthetic);
        let trace: TraceId = "0af7651916cd43dd8448eb211c80319c"
            .parse()
            .expect("valid trace id");
        let span: SpanId = "b7ad6b7169203331".parse().expect("valid span id");
        assert_eq!(
            EventId::for_span(CoreTable::ClaudeCodeSpan, owner, &trace, &span),
            EventId::derive_in(
                CoreTable::ClaudeCodeSpan,
                owner,
                &[&native(trace.as_str()), &native(span.as_str())]
            )
        );
    }

    #[test]
    fn typed_derive_keys_on_the_entity_table() {
        let synthetic: HarnessKind = "synthetic".parse().expect("valid kind");
        let owner = Owner::Harness(&synthetic);
        let part = native("t-1");
        let typed = TurnId::derive(owner, &[&part]);
        assert_eq!(
            EventId::from(typed),
            EventId::derive_in(CoreTable::Turn, owner, &[&part])
        );
        assert_ne!(
            EventId::from(typed),
            EventId::derive_in(CoreTable::Session, owner, &[&part])
        );
    }

    #[test]
    fn owner_role_does_not_enter_the_key() {
        let atuin: ExtId = "atuin".parse().expect("valid id");
        let kind: HarnessKind = "atuin".parse().expect("valid kind");
        let by_connector = SessionId::derive(Owner::Connector(&atuin), &[&native("1")]);
        let by_harness = SessionId::derive(Owner::Harness(&kind), &[&native("1")]);
        assert_eq!(
            by_connector, by_harness,
            "the key holds the owner's text, whichever role owns it"
        );
    }

    #[test]
    fn table_enters_the_key() {
        let atuin: ExtId = "atuin".parse().expect("valid id");
        let part = native("1");
        assert_ne!(
            EventId::derive_in(CoreTable::Session, Owner::Connector(&atuin), &[&part]),
            EventId::derive_in(CoreTable::Turn, Owner::Connector(&atuin), &[&part])
        );
    }

    #[test]
    fn a_typed_id_keeps_its_text() {
        let id: SessionId = "ed804d88aa134d41740a58d61b23649c"
            .parse()
            .expect("valid hex");
        assert_eq!(
            serde_json::to_value(id).expect("serializes"),
            serde_json::to_value(EventId::<AnyEntity>::from(id)).expect("serializes")
        );
    }

    #[test]
    fn hex_round_trip_and_rejects() {
        let id: EventId = "ed804d88aa134d41740a58d61b23649c"
            .parse()
            .expect("valid hex");
        assert_eq!(id.to_string(), "ed804d88aa134d41740a58d61b23649c");
        for bad in [
            "",
            "ED804D88AA134D41740A58D61B23649C",
            "ed804d88aa134d41740a58d61b23649",
            "+d804d88aa134d41740a58d61b23649c",
        ] {
            assert!(bad.parse::<EventId>().is_err(), "{bad}");
        }
    }

    #[test]
    fn unit_digest_ignores_order() {
        let a = session_end("s-1", 1);
        let b = session_end("s-2", 1);
        assert_eq!(UnitDigest::of([&a, &b]), UnitDigest::of([&b, &a]));
        assert_ne!(UnitDigest::of([&a]), UnitDigest::of([&a, &b]));
    }

    #[test]
    fn unit_digest_changes_with_the_normalizer_version() {
        assert_ne!(
            UnitDigest::of([&session_end("s-1", 1)]),
            UnitDigest::of([&session_end("s-1", 2)])
        );
    }
}
