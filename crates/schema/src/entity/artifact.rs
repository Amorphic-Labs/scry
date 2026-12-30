//! `core_artifact`: what a session published, such as a pull request or a frame.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::RowHeader;
use crate::SessionId;
use crate::class::Column;

string_enum! {
    /// What kind of thing a session published.
    pub enum ArtifactKind {
        /// A pull request (Claude Code `pr-link`).
        PullRequest => "pull_request",
        /// A published frame (Claude Code `frame-link`).
        Frame => "frame",
    }
}

string_enum! {
    /// Whether a session made an artifact or only named it.
    pub enum ArtifactRole {
        /// The session made it: it opened the pull request, or published the frame.
        Opened => "opened",
        /// The session named it without making it, such as a pull request it viewed or linked.
        Referenced => "referenced",
    }
}

/// The row attribute that states an [`ArtifactRole`].
///
/// A source that records the role writes it (T3 Code's link `source`); a row without it takes
/// the role the sessions feature reads from the session's own calls.
pub const ARTIFACT_ROLE_ATTRIBUTE: &str = "artifact.role";

/// What a session published, with the facts only that kind of artifact has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ArtifactColumns", into = "ArtifactColumns")]
pub enum Artifact {
    /// A pull request (Claude Code `pr-link`).
    PullRequest {
        /// Its repository, as the harness names it (`owner/name`).
        repository: Box<str>,
        /// The pull request's number within its repository (`prNumber`).
        number: u64,
    },
    /// A published frame (Claude Code `frame-link`).
    Frame,
}

/// An [`Artifact`] as its row's columns: a pull request's repository and number, and null for
/// any other kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactColumns {
    /// The kind of artifact the row holds; only a pull request fills `repository` and `number`.
    pub kind: ArtifactKind,
    /// A pull request's repository.
    pub repository: Option<Box<str>>,
    /// A pull request's number.
    pub number: Option<u64>,
}

/// Stored artifact columns that no [`Artifact`] writes.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("a pull request names its repository and number, and no other artifact does")]
pub struct InvalidArtifactError;

impl From<Artifact> for ArtifactColumns {
    fn from(artifact: Artifact) -> Self {
        match artifact {
            Artifact::PullRequest { repository, number } => Self {
                kind: ArtifactKind::PullRequest,
                repository: Some(repository),
                number: Some(number),
            },
            Artifact::Frame => Self {
                kind: ArtifactKind::Frame,
                repository: None,
                number: None,
            },
        }
    }
}

impl TryFrom<ArtifactColumns> for Artifact {
    type Error = InvalidArtifactError;

    fn try_from(columns: ArtifactColumns) -> Result<Self, Self::Error> {
        let ArtifactColumns {
            kind,
            repository,
            number,
        } = columns;
        match (kind, repository, number) {
            (ArtifactKind::PullRequest, Some(repository), Some(number)) => {
                Ok(Self::PullRequest { repository, number })
            }
            (ArtifactKind::Frame, None, None) => Ok(Self::Frame),
            (ArtifactKind::PullRequest | ArtifactKind::Frame, _, _) => Err(InvalidArtifactError),
        }
    }
}

/// A `core_artifact` row: one record that a session published an artifact, or that its
/// orchestrator linked one to it.
///
/// A harness keys its `event_id` on (session, URL, time), so repeats of one record collapse and a
/// later record of the same artifact is a row of its own. T3 Code keys a linked pull request on
/// (session, URL, thread state: its event sequence and `updatedAt`), since every state of a link
/// carries the link's time. An artifact's first and last time are its rows' `ts` range at read
/// time.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRow {
    /// The row header.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session that published it, or that its orchestrator linked it to.
    pub session_id: SessionId,
    /// What it is, stored as its [`ArtifactColumns`].
    #[serde(flatten)]
    pub artifact: Artifact,
    /// Where it is.
    pub url: Box<str>,
    /// Its title, when the record gives one.
    pub title: Option<Box<str>>,
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("kind"),
    Column::identity("url"),
    Column::identity("repository"),
    Column::meta("number"),
    Column::identity("title"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::fixtures::{assert_round_trip, header, id};

    pub(crate) fn artifact_row() -> ArtifactRow {
        ArtifactRow {
            header: header(CoreTable::Artifact, "a-1"),
            session_id: id("s-1"),
            artifact: Artifact::PullRequest {
                repository: "org/repo".into(),
                number: 7,
            },
            url: "https://example.com/org/repo/pull/7".into(),
            title: None,
        }
    }

    #[test]
    fn artifact_round_trip() {
        let frame = ArtifactRow {
            artifact: Artifact::Frame,
            ..artifact_row()
        };
        for row in [artifact_row(), frame] {
            assert_round_trip(CoreTable::Artifact, &row);
        }
    }

    #[test]
    fn only_a_pull_request_has_a_repository_and_a_number() {
        let columns = |kind, repository: Option<&str>, number| ArtifactColumns {
            kind,
            repository: repository.map(Box::from),
            number,
        };
        let cases = [
            (
                columns(ArtifactKind::PullRequest, Some("org/repo"), Some(7)),
                true,
            ),
            (columns(ArtifactKind::PullRequest, None, Some(7)), false),
            (
                columns(ArtifactKind::PullRequest, Some("org/repo"), None),
                false,
            ),
            (columns(ArtifactKind::Frame, None, None), true),
            (
                columns(ArtifactKind::Frame, Some("org/repo"), Some(7)),
                false,
            ),
            (columns(ArtifactKind::Frame, None, Some(7)), false),
        ];
        for (stored, is_valid) in cases {
            let artifact = Artifact::try_from(stored.clone());
            assert_eq!(artifact.is_ok(), is_valid, "{stored:?}");
            if let Ok(artifact) = artifact {
                assert_eq!(ArtifactColumns::from(artifact), stored);
            }
        }
    }
}
