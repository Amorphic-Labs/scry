//! What an inbox item is about: a [`SubjectRef`], which attention mutes by and which every
//! inbox producer names.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
use uuid::Uuid;

use crate::{EventId, SessionId, UnknownNameError};

string_enum! {
    /// The kind of thing an inbox item is about, from a closed set.
    pub enum SubjectKind {
        /// A session, by its `EventId` in lowercase hex.
        Session => "session",
        /// A turn, by its `EventId` in lowercase hex.
        Turn => "turn",
        /// A model call, by its `EventId` in lowercase hex.
        Call => "call",
        /// A tool, as `<harness>/<name>` with the name tool semantics normalizes.
        Tool => "tool",
        /// An MCP server, by its name.
        McpServer => "mcp_server",
        /// A skill, by its name.
        Skill => "skill",
        /// A monitor, by its id as a lowercase, hyphenated UUID.
        Monitor => "monitor",
        /// A harness, by its kind.
        Harness => "harness",
        /// A hook, by a digest of its harness, event and command.
        Hook => "hook",
    }
}

/// What an inbox item is about: a kind and its id, written `kind:id`, as Backstage's entity
/// refs are.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SubjectRef {
    kind: SubjectKind,
    id: Box<str>,
}

/// Text that isn't a `kind:id` subject.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidSubjectRefError {
    /// It has no `:` between a kind and an id, or no id after it.
    #[error("subject `{0}` isn't `kind:id`")]
    Shape(Box<str>),
    /// Its kind isn't one of [`SubjectKind`]'s.
    #[error(transparent)]
    Kind(#[from] UnknownNameError),
    /// Its id isn't in the form its kind's ids take.
    #[error("`{id}` isn't the id of a {kind}")]
    Id {
        /// The subject's kind.
        kind: SubjectKind,
        /// The id it was given.
        id: Box<str>,
    },
}

impl SubjectRef {
    /// The subject of `kind` whose id is `id`, which must take the form [`SubjectKind`] gives
    /// for the kind: so two producers that name one subject spell it alike.
    pub fn new(kind: SubjectKind, id: &str) -> Result<Self, InvalidSubjectRefError> {
        let is_well_formed = match kind {
            SubjectKind::Session | SubjectKind::Turn | SubjectKind::Call => {
                id.parse::<EventId>().is_ok()
            }
            SubjectKind::Monitor => Uuid::try_parse(id).is_ok_and(|uuid| uuid.to_string() == id),
            SubjectKind::Tool => id
                .split_once('/')
                .is_some_and(|(harness, name)| !harness.is_empty() && !name.is_empty()),
            SubjectKind::McpServer
            | SubjectKind::Skill
            | SubjectKind::Harness
            | SubjectKind::Hook => !id.is_empty(),
        };
        if !is_well_formed {
            return Err(InvalidSubjectRefError::Id {
                kind,
                id: id.into(),
            });
        }
        Ok(Self {
            kind,
            id: id.into(),
        })
    }

    /// The subject of the monitor whose id is `monitor_id`.
    pub fn monitor(monitor_id: Uuid) -> Self {
        Self {
            kind: SubjectKind::Monitor,
            id: monitor_id.to_string().into(),
        }
    }

    /// The subject of the session whose id is `session_id`.
    pub fn session(session_id: SessionId) -> Self {
        Self {
            kind: SubjectKind::Session,
            id: session_id.to_string().into(),
        }
    }

    /// Its kind.
    pub const fn kind(&self) -> SubjectKind {
        self.kind
    }

    /// Its id within its kind.
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl fmt::Display for SubjectRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.kind, self.id)
    }
}

impl FromStr for SubjectRef {
    type Err = InvalidSubjectRefError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let shape = || InvalidSubjectRefError::Shape(text.into());
        let (kind, id) = text
            .split_once(':')
            .filter(|(_, id)| !id.is_empty())
            .ok_or_else(shape)?;
        Self::new(kind.parse()?, id)
    }
}

impl Serialize for SubjectRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for SubjectRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subject_reads_back_from_its_kind_and_id() {
        let tool: SubjectRef = "tool:codex/shell".parse().expect("a subject");
        assert_eq!((tool.kind(), tool.id()), (SubjectKind::Tool, "codex/shell"));
        assert_eq!(tool.to_string(), "tool:codex/shell");
        let json = serde_json::to_string(&tool).expect("serializes");
        assert_eq!(json, "\"tool:codex/shell\"");
        assert_eq!(serde_json::from_str::<SubjectRef>(&json).ok(), Some(tool));
    }

    #[test]
    fn each_kind_takes_its_own_id_form_and_refuses_another() {
        let hex = "0123456789abcdef0123456789abcdef";
        let uuid = "67e55044-10b1-426f-9247-bb680e5fe0c8";
        let accepted = [
            format!("session:{hex}"),
            format!("turn:{hex}"),
            format!("call:{hex}"),
            format!("monitor:{uuid}"),
            "tool:codex/shell".to_owned(),
            "mcp_server:linear".to_owned(),
            "skill:review".to_owned(),
            "harness:codex".to_owned(),
            "hook:0f1e".to_owned(),
        ];
        for text in accepted {
            assert_eq!(
                text.parse::<SubjectRef>()
                    .map(|subject| subject.to_string()),
                Ok(text.clone()),
                "{text}"
            );
        }
        let refused = [
            // Not hex, upper-case hex, and too short.
            "session:anything".to_owned(),
            format!("turn:{}", hex.to_uppercase()),
            "call:0123".to_owned(),
            // Not a UUID, and one spelled other than lowercase and hyphenated.
            "monitor:not-a-uuid".to_owned(),
            format!("monitor:{}", uuid.to_uppercase()),
            format!("monitor:{}", uuid.replace('-', "")),
            // No harness, no name, and no `/`.
            "tool:/shell".to_owned(),
            "tool:codex/".to_owned(),
            "tool:shell".to_owned(),
        ];
        for text in refused {
            assert!(
                matches!(
                    text.parse::<SubjectRef>(),
                    Err(InvalidSubjectRefError::Id { .. })
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn a_monitors_subject_is_its_id() {
        let id = Uuid::from_u128(7);
        let subject = SubjectRef::monitor(id);
        assert_eq!(subject.to_string(), format!("monitor:{id}"));
        assert_eq!(subject.to_string().parse::<SubjectRef>(), Ok(subject));
    }

    #[test]
    fn a_sessions_subject_is_its_id() {
        let id: SessionId = "0123456789abcdef0123456789abcdef"
            .parse()
            .expect("a session id");
        let subject = SubjectRef::session(id);
        assert_eq!(subject.to_string(), format!("session:{id}"));
        assert_eq!(subject.to_string().parse::<SubjectRef>(), Ok(subject));
    }

    #[test]
    fn a_subject_names_a_known_kind_and_an_id() {
        assert!(matches!(
            "detector:loop".parse::<SubjectRef>(),
            Err(InvalidSubjectRefError::Kind(_))
        ));
        for text in ["monitor", "monitor:"] {
            assert!(matches!(
                text.parse::<SubjectRef>(),
                Err(InvalidSubjectRefError::Shape(_))
            ));
        }
    }
}
