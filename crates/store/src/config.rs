//! Connection settings, read from `config.toml` and `secrets.env` by `scry-cli`.

use std::fmt;

/// A store password. Its `Debug` and `Display` never show it.
#[derive(Clone, PartialEq, Eq)]
pub struct Password(Box<str>);

impl Password {
    /// Wraps a password read from `secrets.env`.
    pub fn new(password: impl Into<Box<str>>) -> Self {
        Self(password.into())
    }

    /// The password, for the one call that sends it to the store.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Password {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Password(<redacted>)")
    }
}

/// How to reach ClickHouse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClickHouseConfig {
    /// The HTTP endpoint, `http://127.0.0.1:<port>`.
    pub url: String,
    /// The user, `CLICKHOUSE_USER`.
    pub user: String,
    /// The generated password.
    pub password: Password,
    /// The generated password of the site's reader user, `<database>_reader`, which SQL
    /// a person or a monitor wrote runs as.
    pub reader_password: Password,
    /// The generated password of the site's feature reader, `<database>_feature`, which
    /// [`ClickHouse::fetch`](crate::ClickHouse::fetch) logs in as.
    pub feature_password: Password,
    /// Postgres's host as the ClickHouse server reaches it, the price dictionaries' source
    /// (`postgres` on the compose network).
    pub postgres_host: String,
    /// Postgres's port as the ClickHouse server reaches it.
    pub postgres_port: u16,
}

/// How to reach Postgres.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PostgresConfig {
    /// The host, `127.0.0.1`.
    pub host: String,
    /// The port.
    pub port: u16,
    /// The user.
    pub user: String,
    /// The generated password.
    pub password: Password,
    /// The generated password of the site's feature role, `<database>_feature`, which
    /// [`Postgres::fetch`](crate::Postgres::fetch) and [`Postgres::execute`](crate::Postgres::execute)
    /// log in as, and which the price dictionaries read Postgres with.
    pub feature_password: Password,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_the_password() {
        let config = PostgresConfig {
            host: "127.0.0.1".to_owned(),
            port: 5432,
            user: "scry".to_owned(),
            password: Password::new("synthetic-password"),
            feature_password: Password::new("synthetic-feature-password"),
        };
        let debug = format!("{config:?}");
        assert!(!debug.contains("synthetic-password"), "{debug}");
        assert!(!debug.contains("synthetic-feature-password"), "{debug}");
    }
}
