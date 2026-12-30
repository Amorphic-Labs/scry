//! One thing in Attention's inbox, as each producer gives it: an [`InboxItem`], with the
//! [`InboxFingerprint`] that attention acknowledges it by.

use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
use uuid::Uuid;

use crate::{EventId, SessionId, SubjectRef, UnknownNameError};

string_enum! {
    /// What put an item in the inbox.
    pub enum InboxProducer {
        /// A monitor's alert.
        Monitors => "monitors",
        /// A session waiting on a person: a permission prompt or a question.
        AttentionWait => "attention.wait",
    }
}

/// An inbox item's stable identity: its producer, then the producer's key for it, joined by
/// `:`.
///
/// A monitor's key is its id and its group or `no_data`, a wait's its `event_id`; neither
/// holds a window or a version, so an acknowledgement keyed on it holds while its group fires
/// again.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InboxFingerprint {
    producer: InboxProducer,
    key: Box<str>,
}

/// Text that isn't an inbox fingerprint.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidInboxFingerprintError {
    /// It has no `:` between a producer and a key, or an empty key.
    #[error("fingerprint `{0}` isn't `producer:key`")]
    Shape(Box<str>),
    /// Its producer isn't one of [`InboxProducer`]'s.
    #[error(transparent)]
    Producer(#[from] UnknownNameError),
}

impl InboxFingerprint {
    /// The fingerprint `producer` gives the item it keys `key`; a `Shape` error when `key` is
    /// empty, which would print text no fingerprint parses from.
    pub fn new(producer: InboxProducer, key: String) -> Result<Self, InvalidInboxFingerprintError> {
        if key.is_empty() {
            return Err(InvalidInboxFingerprintError::Shape(
                format!("{producer}:").into(),
            ));
        }
        Ok(Self {
            producer,
            key: key.into(),
        })
    }
}

impl fmt::Display for InboxFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.producer, self.key)
    }
}

impl FromStr for InboxFingerprint {
    type Err = InvalidInboxFingerprintError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (producer, key) = text
            .split_once(':')
            .ok_or_else(|| InvalidInboxFingerprintError::Shape(text.into()))?;
        Self::new(producer.parse()?, key.to_owned())
    }
}

impl Serialize for InboxFingerprint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for InboxFingerprint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// An inbox item's episode, by its id within its producer: a wait's `event_id`, an alert's
/// `alert_id`. Every episode of one group shares the fingerprint, and has an id of its own.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InboxEpisodeId(Box<str>);

impl From<EventId> for InboxEpisodeId {
    fn from(event_id: EventId) -> Self {
        Self(event_id.to_string().into())
    }
}

impl From<Uuid> for InboxEpisodeId {
    fn from(uuid: Uuid) -> Self {
        Self(uuid.to_string().into())
    }
}

impl fmt::Display for InboxEpisodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One thing in the inbox: what every producer says of it, beside the producer's own detail.
///
/// The producer owns when it opens and resolves; attention owns its acknowledgement, by
/// fingerprint, and its mutes, by subject.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboxItem {
    /// Its episode.
    pub id: InboxEpisodeId,
    /// Its stable identity.
    pub fingerprint: InboxFingerprint,
    /// What it is about besides its session, each a subject a mute can name: an alert's monitor,
    /// a wait's tool. [`InboxItem::subjects`] adds the session.
    pub other_subjects: Vec<SubjectRef>,
    /// The session it happened in; null when it is about no one session.
    pub session_id: Option<SessionId>,
    /// A line naming it for a person, from metadata only.
    pub title: Box<str>,
    /// Whether it needs a person now: a wait, or a critical alert.
    pub is_urgent: bool,
    /// When it opened: a wait's start, an alert's firing.
    pub opened_at: DateTime<Utc>,
    /// When it resolved; null while it is open.
    pub resolved_at: Option<DateTime<Utc>>,
}

impl InboxItem {
    /// Every subject a mute of it can name: its other subjects, then its session, if any.
    pub fn subjects(&self) -> impl Iterator<Item = SubjectRef> {
        self.other_subjects
            .iter()
            .cloned()
            .chain(self.session_id.map(SubjectRef::session))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fingerprint_reads_back_from_its_producer_and_key() {
        let fingerprint =
            InboxFingerprint::new(InboxProducer::AttentionWait, "0a1b".to_owned()).expect("a key");
        assert_eq!(fingerprint.to_string(), "attention.wait:0a1b");
        let json = serde_json::to_string(&fingerprint).expect("serializes");
        assert_eq!(
            serde_json::from_str::<InboxFingerprint>(&json).ok(),
            Some(fingerprint)
        );
        // A monitor's key holds `:` of its own, which stays in the key.
        let text = "monitors:67e55044-10b1-426f-9247-bb680e5fe0c8:no_data";
        let monitor: InboxFingerprint = text.parse().expect("a fingerprint");
        assert_eq!(monitor.to_string(), text);
        assert_eq!(
            Ok(monitor),
            InboxFingerprint::new(
                InboxProducer::Monitors,
                "67e55044-10b1-426f-9247-bb680e5fe0c8:no_data".to_owned()
            )
        );
    }

    #[test]
    fn a_fingerprint_needs_a_known_producer_and_a_key() {
        assert!(matches!(
            "alerts:1".parse::<InboxFingerprint>(),
            Err(InvalidInboxFingerprintError::Producer(_))
        ));
        // An empty key is refused when built as when parsed, so every fingerprint reads back.
        assert_eq!(
            InboxFingerprint::new(InboxProducer::Monitors, String::new()),
            Err(InvalidInboxFingerprintError::Shape("monitors:".into()))
        );
        for text in ["monitors", "monitors:", ""] {
            assert!(
                matches!(
                    text.parse::<InboxFingerprint>(),
                    Err(InvalidInboxFingerprintError::Shape(_))
                ),
                "{text}"
            );
        }
    }
}
