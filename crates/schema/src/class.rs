//! Data classes: every stored field carries one.

string_enum! {
    /// How sensitive a field is. `Content` and `Secret` fields live only in `core_content_*` tables:
    /// secrets are masked out of the `Content` ones, and no reader user can select a `Secret` one.
    pub enum DataClass {
        /// Counts, times, ids and names that identify no person.
        Meta => "meta",
        /// Names a person, host, path or account.
        Identity => "identity",
        /// Prompts, responses, tool input and output, bodies: only in content tables.
        Content => "content",
        /// A credential: the values masked out of a row's content.
        Secret => "secret",
    }
}

/// The prefix of the resource, log and span attributes that tag secrets, one per match. The
/// sanitizer writes the keys; a reader finds every tag by this prefix.
pub const SECRET_PREFIX: &str = "scry.secret.";

/// One stored column and its data class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Column {
    /// The column name, equal to the row type's serde field name.
    pub name: &'static str,
    /// The column's data class.
    pub class: DataClass,
}

impl Column {
    pub(crate) const fn meta(name: &'static str) -> Self {
        Self {
            name,
            class: DataClass::Meta,
        }
    }

    pub(crate) const fn identity(name: &'static str) -> Self {
        Self {
            name,
            class: DataClass::Identity,
        }
    }

    pub(crate) const fn content(name: &'static str) -> Self {
        Self {
            name,
            class: DataClass::Content,
        }
    }

    pub(crate) const fn secret(name: &'static str) -> Self {
        Self {
            name,
            class: DataClass::Secret,
        }
    }
}
