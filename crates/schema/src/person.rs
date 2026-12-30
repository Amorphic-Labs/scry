//! People: who a host's, an account's or a session's usage belongs to.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::Column;
use crate::tenant::{InvalidUuidError, parse_uuid};

/// The people mapping's ClickHouse table, which reads Postgres's `people_all_tenants` view; no
/// row type writes it.
pub const PEOPLE_TABLE: &str = "core_people";

/// [`PEOPLE_TABLE`]'s columns with their data classes, in table order. An identity (an email, a
/// host, an account or a `scry.person`) names a person; the person's id names no one by itself.
pub const PEOPLE_COLUMNS: &[Column] = &[
    Column::meta("tenant_id"),
    Column::meta("identity_kind"),
    Column::identity("identity"),
    Column::meta("person_id"),
    Column::meta("is_shared"),
];

string_enum! {
    /// What an identity is, as [`PEOPLE_TABLE`]'s and `person_identities`'s `identity_kind` store
    /// it.
    pub enum IdentityKind {
        /// An email a harness's OTel records carry.
        Email => "email",
        /// A scry agent's host id.
        Host => "host",
        /// An account id a harness's OTel records carry, or a harness install's id for a call on no
        /// login.
        Account => "account",
        /// The `scry.person` a record's sender names, which `[agent] person` sets.
        ScryPerson => "scry_person",
    }
}

/// A person's name: what they are called, and the value of their `scry_person` identity, which
/// `[agent] person` sets. Trimmed and never empty.
///
/// Personal data: its `Debug` hides it, and nothing logs it.
#[derive(Clone, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Person(Box<str>);

/// A person that is empty or only whitespace.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid person: expected a non-empty name")]
pub struct EmptyPersonError;

impl Person {
    /// The person's name, trimmed.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for Person {
    type Err = EmptyPersonError;

    fn from_str(person: &str) -> Result<Self, Self::Err> {
        match person.trim() {
            "" => Err(EmptyPersonError),
            trimmed => Ok(Self(trimmed.into())),
        }
    }
}

impl TryFrom<String> for Person {
    type Error = EmptyPersonError;

    fn try_from(person: String) -> Result<Self, Self::Error> {
        person.parse()
    }
}

impl fmt::Debug for Person {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Person(..)")
    }
}

/// A person's id: what every identity of theirs names, and what API paths carry in place of an
/// identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PersonId(Uuid);

impl PersonId {
    /// Wraps a person's UUID, which the server draws as a `UUIDv7` when it adds them.
    pub const fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }
}

impl fmt::Display for PersonId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for PersonId {
    type Err = InvalidUuidError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_uuid("PersonId", s).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_person_is_trimmed_and_never_empty() {
        let parse = |text: &str| text.parse::<Person>().map(|p| p.as_str().to_owned());
        assert_eq!(
            parse(" ada@example.com\n"),
            Ok("ada@example.com".to_owned())
        );
        assert_eq!(parse("Ada"), Ok("Ada".to_owned()));
        for empty in ["", " ", "\t\n"] {
            assert_eq!(parse(empty), Err(EmptyPersonError), "{empty:?}");
        }
    }
}
