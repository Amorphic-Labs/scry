//! Harness kinds: known variants plus validated others.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::name::check_ext_id;
use crate::{ExtId, InvalidNameError};

/// A coding tool scry observes. Built-in harnesses have variants; any other kind is an
/// [`OtherHarness`], which can never spell a built-in one.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum HarnessKind {
    /// Anthropic's Claude Code.
    ClaudeCode,
    /// OpenAI's Codex.
    Codex,
    /// Google's Antigravity.
    Antigravity,
    /// Grok Build, independently of which model the session uses.
    GrokBuild,
    /// Any other harness, such as the test-only `synthetic`.
    Other(OtherHarness),
}

/// The kind of a harness without a variant of its own. Built only by parsing a
/// [`HarnessKind`], so it never holds a built-in kind.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OtherHarness(Box<str>);

impl HarnessKind {
    /// The kind's text form, as stored and as the prefix of its streams.
    pub fn as_str(&self) -> &str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
            Self::GrokBuild => "grok-build",
            Self::Other(other) => &other.0,
        }
    }
}

impl fmt::Display for HarnessKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for HarnessKind {
    type Err = InvalidNameError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "claude-code" => Ok(Self::ClaudeCode),
            "codex" => Ok(Self::Codex),
            "antigravity" => Ok(Self::Antigravity),
            "grok-build" => Ok(Self::GrokBuild),
            _ => {
                check_ext_id(s)
                    .map_err(|expected| InvalidNameError::new("HarnessKind", s, expected))?;
                Ok(Self::Other(OtherHarness(s.into())))
            }
        }
    }
}

impl From<&HarnessKind> for ExtId {
    fn from(kind: &HarnessKind) -> Self {
        kind.as_str()
            .parse()
            .expect("every harness kind is a valid extension id")
    }
}

impl Serialize for HarnessKind {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for HarnessKind {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_kinds_never_become_other() {
        assert_eq!(
            "antigravity".parse::<HarnessKind>(),
            Ok(HarnessKind::Antigravity)
        );
        assert_eq!(
            "grok-build".parse::<HarnessKind>(),
            Ok(HarnessKind::GrokBuild)
        );
        assert_eq!("codex".parse::<HarnessKind>(), Ok(HarnessKind::Codex));
        assert_eq!(
            "claude-code".parse::<HarnessKind>(),
            Ok(HarnessKind::ClaudeCode)
        );
        let other: HarnessKind = "synthetic".parse().expect("valid kind");
        assert_eq!(other.as_str(), "synthetic");
        assert!(matches!(other, HarnessKind::Other(_)));
        assert!("Synthetic".parse::<HarnessKind>().is_err());
    }
}
