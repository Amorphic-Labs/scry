//! ClickHouse migrations, grouped by the owner that declares them.

use crate::ExtId;

/// One embedded migration file.
///
/// Every statement in it MUST be safe to run twice (`CREATE TABLE IF NOT EXISTS`, `ADD COLUMN IF NOT EXISTS`); its tables are unqualified,
/// because the client's database comes from `scry-store`'s naming function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Migration {
    /// The file's name without `.sql`: the UTC time it was written, `YYYYMMDDHHMMSS`, then `_`
    /// and a slug of `[a-z0-9_]`, as in `20261228105801_raw_tables`. It orders the owner's
    /// migrations and keys the runner's record of them.
    pub name: &'static str,
    /// The file's SQL, one or more statements separated by `;`. A `;` inside a quoted string
    /// or identifier or a comment separates nothing.
    pub sql: &'static str,
}

impl Migration {
    /// Whether the name is a timestamp, `_` and a non-empty slug of `[a-z0-9_]`.
    fn is_well_named(&self) -> bool {
        let (timestamp, rest) = self
            .name
            .split_at_checked(TIMESTAMP_LEN)
            .unwrap_or_default();
        timestamp.len() == TIMESTAMP_LEN
            && timestamp.bytes().all(|b| b.is_ascii_digit())
            && rest.strip_prefix('_').is_some_and(|slug| {
                !slug.is_empty()
                    && slug
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            })
    }
}

/// The digits of a migration name's timestamp, `YYYYMMDDHHMMSS`.
const TIMESTAMP_LEN: usize = 14;

/// The migrations of one owner: `core` for the stem's tables, a feature's name for its own.
///
/// A feature's tables are `feat_<name>_*`. The runner records each applied migration by (owner,
/// name), so a feature declares its tables without depending on `scry-store`. The migrations
/// apply in name order, which is the order they were written in: each owner's build script
/// embeds every `.sql` file of its `migrations/` folder, sorted (`build/embed_migrations.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrationSet {
    owner: ExtId,
    migrations: &'static [Migration],
}

impl MigrationSet {
    /// The migrations of `owner`, which MUST be sorted by name, as the build script lists them.
    ///
    /// # Panics
    ///
    /// When a name isn't a timestamp, `_` and a slug of `[a-z0-9_]`, or the names aren't in
    /// increasing order.
    pub fn new(owner: ExtId, migrations: &'static [Migration]) -> Self {
        if let Some(migration) = migrations.iter().find(|m| !m.is_well_named()) {
            panic!(
                "migration {} isn't named YYYYMMDDHHMMSS_slug",
                migration.name
            );
        }
        if let Some(pair) = migrations
            .windows(2)
            .find(|pair| pair[0].name >= pair[1].name)
        {
            panic!(
                "migrations {} and {} are out of order",
                pair[0].name, pair[1].name
            );
        }
        Self { owner, migrations }
    }

    /// Who declares these migrations.
    pub const fn owner(&self) -> &ExtId {
        &self.owner
    }

    /// The migrations, in the order they apply.
    pub const fn migrations(&self) -> &'static [Migration] {
        self.migrations
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core() -> ExtId {
        "core".parse().expect("valid id")
    }

    #[test]
    fn a_set_keeps_its_migrations_in_name_order() {
        const TWO: &[Migration] = &[
            Migration {
                name: "20261228105801_raw_tables",
                sql: "",
            },
            Migration {
                name: "20261228105802_sessions_and_messages",
                sql: "",
            },
        ];
        let names: Vec<&str> = MigrationSet::new(core(), TWO)
            .migrations()
            .iter()
            .map(|m| m.name)
            .collect();
        assert_eq!(
            names,
            [
                "20261228105801_raw_tables",
                "20261228105802_sessions_and_messages"
            ]
        );
    }

    #[test]
    fn a_set_refuses_a_name_without_a_timestamp_and_slug() {
        for name in [
            "0001_raw_tables",
            "20261228105801",
            "20261228105801_",
            "20261228105801-raw_tables",
            "20261228105801_Raw_tables",
            "2026122810580a_raw_tables",
        ] {
            let migrations: &'static [Migration] =
                Box::leak(Box::new([Migration { name, sql: "" }]));
            let refused = std::panic::catch_unwind(|| MigrationSet::new(core(), migrations));
            assert!(refused.is_err(), "{name}");
        }
    }

    mod embed {
        #![expect(
            dead_code,
            reason = "the build scripts call `embed_migrations`; the tests call only its filter"
        )]
        #![expect(
            clippy::print_stdout,
            reason = "Cargo reads a build step's stdout; Clippy allows it only in build scripts"
        )]
        include!("../build/embed_migrations.rs");

        #[test]
        fn the_build_embeds_only_the_visible_sql_files_of_a_folder() {
            for (name, is_embedded) in [
                ("20261228105801_raw_tables.sql", true),
                (".#20261228105801_raw_tables.sql", false),
                (".20261228105801_raw_tables.sql.swp", false),
                ("20261228105801_raw_tables.sql~", false),
                ("20261228105801_raw_tables.sql.orig", false),
                ("20261228105801_notes.md", false),
            ] {
                let path = Path::new("migrations").join(name);
                assert_eq!(is_migration_file(&path), is_embedded, "{name}");
            }
        }
    }

    #[test]
    #[should_panic(expected = "out of order")]
    fn a_set_refuses_migrations_out_of_name_order() {
        const SWAPPED: &[Migration] = &[
            Migration {
                name: "20261228105802_sessions_and_messages",
                sql: "",
            },
            Migration {
                name: "20261228105801_raw_tables",
                sql: "",
            },
        ];
        MigrationSet::new(core(), SWAPPED);
    }
}
