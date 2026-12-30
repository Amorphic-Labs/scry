//! Tenants and hosts: the UUIDs that say whose data a row is and where it was captured.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

/// The data owner. Leads every sort key, and comes only from `TenantResolver`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TenantId(Uuid);

/// The id a scry agent generates on its first start and keeps in its state folder; the
/// hostname travels separately, as identity data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HostId(Uuid);

impl TenantId {
    /// Wraps a tenant's UUID.
    pub const fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }

    /// The tenant's UUID.
    pub const fn as_uuid(&self) -> &Uuid {
        &self.0
    }
}

impl HostId {
    /// Wraps a host's UUID.
    pub const fn from_uuid(id: Uuid) -> Self {
        Self(id)
    }

    /// The host's UUID.
    pub const fn as_uuid(&self) -> &Uuid {
        &self.0
    }
}

impl fmt::Display for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for HostId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// A text that isn't a UUID, named by the id type it was parsed as.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("invalid {type_name} `{value}`: expected a UUID")]
pub struct InvalidUuidError {
    type_name: &'static str,
    value: Box<str>,
    #[source]
    source: uuid::Error,
}

pub(crate) fn parse_uuid(type_name: &'static str, s: &str) -> Result<Uuid, InvalidUuidError> {
    s.parse().map_err(|source| InvalidUuidError {
        type_name,
        value: s.into(),
        source,
    })
}

impl FromStr for TenantId {
    type Err = InvalidUuidError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_uuid("TenantId", s).map(Self)
    }
}

impl FromStr for HostId {
    type Err = InvalidUuidError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_uuid("HostId", s).map(Self)
    }
}

/// A host's name as its machine states it, identity data: trimmed, never empty and free of
/// control characters, so it can be a key part.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct HostName(Box<str>);

/// Text that isn't a host name.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidHostNameError {
    /// It is empty or only whitespace.
    #[error("invalid host name: expected a non-empty name")]
    Empty,
    /// It holds a control character, such as 0x1F, which separates the parts of a key.
    #[error("invalid host name: expected no control character")]
    Control,
}

impl HostName {
    /// The name, trimmed.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for HostName {
    type Err = InvalidHostNameError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        match name.trim() {
            "" => Err(InvalidHostNameError::Empty),
            trimmed if trimmed.chars().any(char::is_control) => Err(InvalidHostNameError::Control),
            trimmed => Ok(Self(trimmed.into())),
        }
    }
}

impl TryFrom<String> for HostName {
    type Error = InvalidHostNameError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        name.parse()
    }
}

impl From<HostName> for String {
    fn from(name: HostName) -> Self {
        name.0.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bad_id_names_its_type_and_value() {
        let err = "nope".parse::<HostId>().expect_err("not a UUID");
        assert_eq!(err.to_string(), "invalid HostId `nope`: expected a UUID");
        let source = std::error::Error::source(&err).map(ToString::to_string);
        assert_eq!(source, "nope".parse::<Uuid>().err().map(|e| e.to_string()));
        assert!(source.is_some());
        assert_eq!(
            "00000000-0000-0000-0000-000000000007".parse::<TenantId>(),
            Ok(TenantId::from_uuid(Uuid::from_u128(7)))
        );
    }

    #[test]
    fn a_host_name_is_trimmed_text_with_no_control_character() {
        for (name, parsed) in [
            ("", Err(InvalidHostNameError::Empty)),
            (" \t ", Err(InvalidHostNameError::Empty)),
            ("host\u{1f}a", Err(InvalidHostNameError::Control)),
            ("host\ta", Err(InvalidHostNameError::Control)),
            (" host-a\n", Ok("host-a")),
        ] {
            let host = name.parse::<HostName>();
            assert_eq!(
                host.as_ref().map(HostName::as_str),
                parsed.as_ref().copied(),
                "{name:?}"
            );
            assert_eq!(
                host.map(String::from),
                parsed.map(str::to_owned),
                "{name:?}"
            );
        }
    }
}
