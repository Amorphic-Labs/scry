//! A session as a person names it, in a path, a request body or a command.

use std::fmt;
use std::str::FromStr;

use scry_feature_sessions::{NamedSessionRow, sessions_named};
use scry_schema::{SessionId, TenantId};
use scry_store::ReaderPool;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::metrics::invalid;
use crate::{App, Problem};

/// A session as a person names it: by its `event_id`, which every link of scry's holds, by its
/// harness's own id, which the harness's files and its `--resume` show, or by the start of either.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SessionRef(Named);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Named {
    /// By its whole `event_id`.
    Id(SessionId),
    /// By the harness's own id, or the start of either.
    Start(String),
}

/// Text that can't be a session's id or the start of one.
#[derive(Debug, Error)]
#[error("a session's id, or the start of one, is a single word")]
pub struct InvalidSessionRefError;

impl FromStr for SessionRef {
    type Err = InvalidSessionRefError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        if let Ok(id) = text.parse() {
            return Ok(Self(Named::Id(id)));
        }
        if text.is_empty() || text.contains(|c: char| c.is_whitespace() || c.is_control()) {
            return Err(InvalidSessionRefError);
        }
        Ok(Self(Named::Start(text.to_owned())))
    }
}

impl TryFrom<String> for SessionRef {
    type Error = InvalidSessionRefError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<SessionRef> for String {
    fn from(session: SessionRef) -> Self {
        session.to_string()
    }
}

impl From<SessionId> for SessionRef {
    fn from(id: SessionId) -> Self {
        Self(Named::Id(id))
    }
}

impl fmt::Display for SessionRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Named::Id(id) => id.fmt(f),
            Named::Start(start) => f.write_str(start),
        }
    }
}

impl SessionRef {
    /// The `event_id` it names the session by; `None` when it names it by the harness's own id, or
    /// by the start of either.
    pub const fn id(&self) -> Option<SessionId> {
        match self.0 {
            Named::Id(id) => Some(id),
            Named::Start(_) => None,
        }
    }

    /// The session of `tenant` it names: a whole `event_id` as it stands, without asking whether
    /// the session is stored, and a start when it fits one session, or is one's whole own id. Any
    /// other start is refused with an invalid-request [`Problem`].
    pub(crate) async fn find(&self, app: &App, tenant: TenantId) -> Result<SessionId, Problem> {
        let start = match &self.0 {
            Named::Id(id) => return Ok(*id),
            Named::Start(start) => start,
        };
        let named = app
            .stores
            .clickhouse
            .fetch_in(ReaderPool::Session, &sessions_named(tenant, start))
            .await
            .map_err(Problem::internal)?;
        picked(start, &named).map_err(invalid)
    }
}

/// The session `start` names among `named`, the first sessions whose id starts so, as
/// [`sessions_named`] orders them; why it names none otherwise.
fn picked(start: &str, named: &[NamedSessionRow]) -> Result<SessionId, String> {
    match named {
        [] => Err(format!("no session's id starts with `{start}`")),
        [only] => Ok(only.id),
        // The whole id of one session may be the start of another's.
        [exact, next, ..] if &*exact.own_id == start && next.own_id != exact.own_id => Ok(exact.id),
        several => {
            let ids: Vec<String> = several
                .iter()
                .map(|NamedSessionRow { id, own_id }| format!("{own_id} ({id})"))
                .collect();
            Err(format!(
                "more than one session's id starts with `{start}`, such as {}: give more of it",
                ids.join(", ")
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(n: u8, own_id: &str) -> NamedSessionRow {
        NamedSessionRow {
            id: SessionId::from_bytes([n; 16]),
            own_id: own_id.into(),
        }
    }

    #[test]
    fn a_start_names_the_one_session_it_fits_or_the_one_whose_whole_id_it_is() {
        let id = |n| Ok(SessionId::from_bytes([n; 16]));
        assert_eq!(picked("0197", &[row(1, "0197-a")]), id(1));
        assert_eq!(
            picked("agent", &[row(1, "agent"), row(2, "agent-2")]),
            id(1)
        );
        assert_eq!(
            picked("0197", &[]),
            Err("no session's id starts with `0197`".to_owned())
        );
        let several = picked("01", &[row(1, "0197"), row(2, "0198")]).expect_err("two fit");
        assert!(
            several.contains("0197 (01010101010101010101010101010101), 0198 ("),
            "{several}"
        );
        // Two harnesses may give two sessions one id.
        assert!(picked("same", &[row(1, "same"), row(2, "same")]).is_err());
    }

    #[test]
    fn a_reference_is_one_word_and_reads_back_as_written() {
        let id = "0123456789abcdef0123456789abcdef";
        for text in [id, "0197c0de-1b", "agent-a1b2"] {
            let session: SessionRef = text.parse().expect("a reference");
            assert_eq!(session.to_string(), text);
            assert_eq!(
                session == SessionId::from_str(id).expect("an id").into(),
                text == id
            );
        }
        for text in ["", "two words", "a\nb"] {
            assert!(text.parse::<SessionRef>().is_err(), "{text:?}");
        }
    }
}
