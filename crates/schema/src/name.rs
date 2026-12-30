//! Validated names: owner-prefixed ids, extension ids and native ids.

use thiserror::Error;

/// A text that failed its type's rules.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid {type_name} `{value}`: expected {expected}")]
pub struct InvalidNameError {
    type_name: &'static str,
    value: Box<str>,
    expected: &'static str,
}

impl InvalidNameError {
    pub(crate) fn new(type_name: &'static str, value: &str, expected: &'static str) -> Self {
        Self {
            type_name,
            value: value.into(),
            expected,
        }
    }
}

/// A text that names no variant of a closed set.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("unknown {type_name} `{value}`")]
pub struct UnknownNameError {
    type_name: &'static str,
    value: Box<str>,
}

impl UnknownNameError {
    pub(crate) fn new(type_name: &'static str, value: &str) -> Self {
        Self {
            type_name,
            value: value.into(),
        }
    }
}

const EXT_ID: &str = "a lowercase id such as `atuin` or `acme.jira`";
const OWNED_NAME: &str = "an owner id, a dot and a lowercase name, such as `atuin.history`";
const ATTRIBUTE_KEY: &str = "an owner id other than `scry`, a dot and a lowercase name, such as `codex.thread_service_tier`";
const NON_EMPTY: &str = "a non-empty text";
const KEY_PART: &str = "a non-empty text without the unit separator (0x1F)";

/// Checks `^[a-z][a-z0-9-]*(\.[a-z0-9-]+)*$`.
pub(crate) fn check_ext_id(s: &str) -> Result<(), &'static str> {
    let mut labels = s.split('.');
    let first_ok = labels.next().is_some_and(|first| {
        first.starts_with(|c: char| c.is_ascii_lowercase()) && first.bytes().all(is_label_byte)
    });
    if first_ok && labels.all(|label| !label.is_empty() && label.bytes().all(is_label_byte)) {
        Ok(())
    } else {
        Err(EXT_ID)
    }
}

/// Checks `^[a-z][a-z0-9-]*(\.[a-z0-9_-]+)+$`: an owner id followed by at least one name.
fn check_owned_name(s: &str) -> Result<(), &'static str> {
    let Some((owner, name)) = s.split_once('.') else {
        return Err(OWNED_NAME);
    };
    let owner_ok =
        owner.starts_with(|c: char| c.is_ascii_lowercase()) && owner.bytes().all(is_label_byte);
    let name_ok = name
        .split('.')
        .all(|part| !part.is_empty() && part.bytes().all(|b| is_label_byte(b) || b == b'_'));
    if owner_ok && name_ok {
        Ok(())
    } else {
        Err(OWNED_NAME)
    }
}

/// Checks an owned name whose owner isn't `scry`: the envelope's `scry.*` keys are the
/// agent's to write.
fn check_attribute_key(s: &str) -> Result<(), &'static str> {
    check_owned_name(s).map_err(|_| ATTRIBUTE_KEY)?;
    match s.split_once('.') {
        Some(("scry", _)) => Err(ATTRIBUTE_KEY),
        _ => Ok(()),
    }
}

pub(crate) fn check_non_empty(s: &str) -> Result<(), &'static str> {
    if s.is_empty() { Err(NON_EMPTY) } else { Ok(()) }
}

/// Checks a non-empty text without 0x1F, the separator between the parts of a key scry hashes,
/// so two keys never alias.
pub(crate) fn check_key_part(s: &str) -> Result<(), &'static str> {
    if s.is_empty() || s.bytes().any(|b| b == crate::event_id::KEY_SEPARATOR) {
        Err(KEY_PART)
    } else {
        Ok(())
    }
}

const fn is_label_byte(b: u8) -> bool {
    b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'
}

string_newtype! {
    /// A connector, extension or notifier id: bare for first party (`atuin`), reverse-DNS for
    /// third party (`acme.jira`).
    pub struct ExtId, checked by check_ext_id;
}

impl ExtId {
    /// Whether this owner wrote `stream`: the stream's name is the id, a dot and a name. A
    /// connector's linker queues only units of rows it wrote, as a harness's does.
    pub fn writes(&self, stream: &StreamName) -> bool {
        stream.is_owned_by(self.as_str())
    }
}

string_newtype! {
    /// A raw stream, prefixed by its owner: `claude-code.transcript`, `atuin.history`.
    pub struct StreamName, checked by check_owned_name;
}

impl StreamName {
    /// Whether `owner`, a harness kind or connector id, prefixes the stream.
    // shortcut: an owner that prefixes another (`acme`, `acme.agent`) matches both's streams;
    // give owners a stream list to check against when two such owners can coexist.
    pub(crate) fn is_owned_by(&self, owner: &str) -> bool {
        self.as_str()
            .strip_prefix(owner)
            .is_some_and(|rest| rest.starts_with('.'))
    }
}

string_newtype! {
    /// A normalizer, prefixed by its owner: `claude-code.otel`. With its version it keys a
    /// normalize cursor.
    pub struct NormalizerId, checked by check_owned_name;
}

string_newtype! {
    /// A linking rule, prefixed by its owner: `claude-code.retry`. With its version it keys a
    /// link batch and its cursor.
    pub struct LinkerId, checked by check_owned_name;
}

string_newtype! {
    /// A metric in the registry, prefixed by its owner: `scry.tokens`, `quota.runway_hours`.
    pub struct MetricId, checked by check_owned_name;
}

string_newtype! {
    /// An attribute key a harness or source sets, prefixed by its owner
    /// (`codex.thread_service_tier`). Never a `scry.*` key, which only the agent writes.
    pub struct AttributeKey, checked by check_attribute_key;
}

string_newtype! {
    /// An id a harness assigns (a session id, a `requestId`, a `turn_id`), kept as received.
    /// It never holds 0x1F, which separates the parts of an `event_id` key.
    pub struct NativeId, checked by check_key_part;
}

string_newtype! {
    /// The id scry's hook command mints once per hook invocation and reuses on its own retries.
    /// The agent writes it as `scry.hook_id`.
    pub struct HookId, checked by check_non_empty;
}

string_newtype! {
    /// A harness version as the record states it (`2.1.312`, `0.165.0`). It never holds 0x1F,
    /// so it can be a key part.
    pub struct HarnessVersion, checked by check_key_part;
}

string_newtype! {
    /// A model name as a harness or provider reports it.
    pub struct ModelId, checked by check_non_empty;
}

string_newtype! {
    /// A raw record's kind as its harness spells it: a transcript line's `type` (`assistant`,
    /// `system/compact_boundary`), an OTel event's name, a hook's event name. It never holds
    /// 0x1F, so it can be a key part.
    pub struct RecordKind, checked by check_key_part;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_ids() {
        for ok in ["atuin", "acme.jira", "claude-code", "a1-b"] {
            assert!(ok.parse::<ExtId>().is_ok(), "{ok}");
        }
        for bad in [
            "",
            "Atuin",
            "1atuin",
            "acme..jira",
            "acme.",
            "acme_jira",
            ".acme",
        ] {
            assert!(bad.parse::<ExtId>().is_err(), "{bad}");
        }
    }

    #[test]
    fn an_owner_writes_the_streams_named_after_it() {
        let stream = |s: &str| s.parse::<StreamName>().expect("valid name");
        let owner = |s: &str| s.parse::<ExtId>().expect("valid id");
        let claude = owner("claude-code");
        assert!(claude.writes(&stream("claude-code.transcript")));
        assert!(!claude.writes(&stream("codex.rollout")));
        assert!(!claude.writes(&stream("claude.transcript")));
        assert!(!claude.writes(&stream("claude-code-x.transcript")));
        // A third party's dotted id owns the streams under all of it.
        let jira = owner("acme.jira");
        assert!(jira.writes(&stream("acme.jira.issues")));
        assert!(!jira.writes(&stream("acme.issues")));
        assert!(!jira.writes(&stream("acme.jiras.issues")));
    }

    #[test]
    fn owned_names() {
        for ok in [
            "atuin.history",
            "claude-code.transcript",
            "quota.runway_hours",
            "acme.jira.issues",
        ] {
            assert!(ok.parse::<StreamName>().is_ok(), "{ok}");
        }
        for bad in [
            "",
            "atuin",
            "atuin.",
            ".history",
            "Atuin.history",
            "atuin..history",
            "atuin.His",
        ] {
            assert!(bad.parse::<StreamName>().is_err(), "{bad}");
        }
    }

    #[test]
    fn attribute_keys_are_owned_and_never_scry() {
        for ok in [
            "codex.thread_service_tier",
            "claude-code.hook_event",
            "scryx.a",
        ] {
            assert!(ok.parse::<AttributeKey>().is_ok(), "{ok}");
        }
        for bad in [
            "scry.tenant_id",
            "scry.harness_version",
            "scry",
            "tenant_id",
            "",
        ] {
            assert!(bad.parse::<AttributeKey>().is_err(), "{bad}");
        }
    }

    #[test]
    fn error_names_the_type_and_value() {
        let err = "nodot".parse::<MetricId>().expect_err("no owner prefix");
        assert_eq!(
            err.to_string(),
            "invalid MetricId `nodot`: expected an owner id, a dot and a lowercase name, such as `atuin.history`"
        );
    }

    #[test]
    fn key_parts_never_hold_the_key_separator() {
        assert!("req_1".parse::<NativeId>().is_ok());
        assert!("2.1.312".parse::<HarnessVersion>().is_ok());
        assert!("system/compact_boundary".parse::<RecordKind>().is_ok());
        for bad in ["", "\u{1f}", "a\u{1f}b", "ab\u{1f}"] {
            assert!(bad.parse::<NativeId>().is_err(), "{bad:?}");
            assert!(bad.parse::<HarnessVersion>().is_err(), "{bad:?}");
            assert!(bad.parse::<RecordKind>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn hook_ids_are_non_empty() {
        assert_eq!(
            "h-1".parse::<HookId>().map(|id| id.to_string()),
            Ok("h-1".to_owned())
        );
        assert!("".parse::<HookId>().is_err());
    }

    #[test]
    fn serde_parses_through_the_rules() {
        assert!(serde_json::from_str::<NativeId>(r#""""#).is_err());
        let id: StreamName = serde_json::from_str(r#""synthetic.transcript""#).expect("valid name");
        assert_eq!(
            serde_json::to_string(&id).expect("serializes"),
            r#""synthetic.transcript""#
        );
    }
}

#[cfg(test)]
mod properties {
    use proptest::prelude::*;

    use crate::{
        AttributeKey, EventId, ExtId, HarnessKind, NativeId, Sha256Hash, SpanId, StreamName,
        TraceId, UnitDigest,
    };

    proptest! {
        // Every hand-written parser of outside input returns a value or an error, never panics.
        #[test]
        fn parsers_never_panic(text in any::<String>()) {
            let _ = text.parse::<ExtId>();
            let _ = text.parse::<StreamName>();
            let _ = text.parse::<AttributeKey>();
            let _ = text.parse::<NativeId>();
            let _ = text.parse::<HarnessKind>();
            let _ = text.parse::<EventId>();
            let _ = text.parse::<UnitDigest>();
            let _ = text.parse::<TraceId>();
            let _ = text.parse::<SpanId>();
            let _ = text.parse::<Sha256Hash>();
        }

        #[test]
        fn event_id_text_round_trips(bytes in any::<[u8; 16]>()) {
            let id: EventId = EventId::from_bytes(bytes);
            prop_assert_eq!(id.to_string().parse::<EventId>(), Ok(id));
        }

        #[test]
        fn sha256_hash_text_round_trips(bytes in any::<[u8; 32]>()) {
            let hash = Sha256Hash::from_bytes(bytes);
            prop_assert_eq!(hash.to_string().parse::<Sha256Hash>(), Ok(hash));
        }
    }
}
