//! Database naming: the one place every statement and the collector config get the database name
//! from, so none forgets a worktree's or a test's prefix and uses the install's database.

use std::fmt;
use std::str::FromStr;

use thiserror::Error;

/// Whose databases a process uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// A user's install: `scry`.
    Install,
    /// A worktree while building scry: `scry_wt_<slug>`.
    Worktree(WorktreeSlug),
    /// A worktree's integration tests: `scry_wt_<slug>_test`.
    WorktreeTest(WorktreeSlug),
}

/// A worktree's folder name, as `SCRY_WORKTREE` passes it.
///
/// Lowercase letters, digits and hyphens, at most [`WorktreeSlug::MAX_LEN`] bytes, and never
/// ending in `-test`, so no two targets share a database and no database or role name passes
/// Postgres's 63-byte limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorktreeSlug(Box<str>);

/// A slug that can't name a worktree's databases.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum InvalidSlugError {
    /// It holds characters other than lowercase letters, digits and hyphens, or starts with
    /// a hyphen.
    #[error("invalid worktree slug `{slug}`: expected lowercase letters, digits and hyphens")]
    Characters {
        /// The slug.
        slug: Box<str>,
    },
    /// It ends in `-test`, so its database would be another slug's test database.
    #[error("invalid worktree slug `{slug}`: it must not end in `-test`")]
    TestSuffix {
        /// The slug.
        slug: Box<str>,
    },
    /// Its test database's feature role would pass 63 bytes, which Postgres truncates.
    #[error("invalid worktree slug `{slug}`: longer than {max} bytes", max = WorktreeSlug::MAX_LEN)]
    TooLong {
        /// The slug.
        slug: Box<str>,
    },
}

impl WorktreeSlug {
    /// The longest slug: the role `scry_wt_<slug>_test_feature` fills Postgres's 63-byte name
    /// limit.
    pub const MAX_LEN: usize =
        63 - WORKTREE_PREFIX.len() - TEST_SUFFIX.len() - FEATURE_SUFFIX.len();

    /// The slug as `SCRY_WORKTREE` gave it.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The longest suffix a site named after a worktree adds after its
    /// [`WorktreeSlug::site_prefix`] and a hyphen: a test database's 8 random hex digits, or an
    /// end-to-end site's `e2e` or `smoke`.
    pub const SITE_SUFFIX_MAX_LEN: usize = 8;

    /// How every site named after the worktree `worktree` starts, its end-to-end sites' and its
    /// tests' own databases' slugs: the whole name, or as much as leaves room for a hyphen and a
    /// suffix of [`WorktreeSlug::SITE_SUFFIX_MAX_LEN`].
    pub fn site_prefix(worktree: &str) -> &str {
        let kept = worktree
            .len()
            .min(Self::MAX_LEN - "-".len() - Self::SITE_SUFFIX_MAX_LEN);
        // A folder name may hold more than ASCII, where `get` refuses a cut inside a character.
        worktree
            .get(..kept)
            .unwrap_or(worktree)
            .trim_end_matches('-')
    }

    /// The slug whose test database is named `name`, or `None` when `name` is no worktree's test
    /// database: the inverse of [`DatabaseName::for_target`] of a [`Target::WorktreeTest`].
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn of_test_database(name: &str) -> Option<Self> {
        name.strip_prefix(WORKTREE_PREFIX)?
            .strip_suffix(TEST_SUFFIX)?
            .replace('_', "-")
            .parse()
            .ok()
    }

    /// Whether this is one of the worktree `worktree`'s sites: the worktree itself, or a site
    /// named after it. A worktree whose name, then a hyphen, starts another's counts as owning
    /// that one's sites too.
    pub fn is_site_of(&self, worktree: &str) -> bool {
        let site = self.as_str();
        site == worktree
            || [worktree, Self::site_prefix(worktree)]
                .iter()
                .any(|prefix| {
                    site.strip_prefix(prefix)
                        .is_some_and(|rest| rest.starts_with('-'))
                })
    }
}

impl FromStr for WorktreeSlug {
    type Err = InvalidSlugError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let valid = s.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        let slug = s.into();
        if !valid {
            Err(InvalidSlugError::Characters { slug })
        } else if s.ends_with("-test") {
            Err(InvalidSlugError::TestSuffix { slug })
        } else if s.len() > Self::MAX_LEN {
            Err(InvalidSlugError::TooLong { slug })
        } else {
            Ok(Self(slug))
        }
    }
}

/// How every worktree's database name starts, its test database's included.
pub(crate) const WORKTREE_PREFIX: &str = "scry_wt_";

/// What a worktree's test database's name adds to its own.
pub(crate) const TEST_SUFFIX: &str = "_test";

/// What the feature reader's name adds to its database's.
const FEATURE_SUFFIX: &str = "_feature";

/// A database name in both ClickHouse and Postgres.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DatabaseName(Box<str>);

impl DatabaseName {
    /// The database of `target`. A slug's hyphens become underscores, so the name needs no
    /// quoting.
    pub fn for_target(target: &Target) -> Self {
        let name = match target {
            Target::Install => "scry".to_owned(),
            Target::Worktree(slug) => format!("{WORKTREE_PREFIX}{}", slug.0.replace('-', "_")),
            Target::WorktreeTest(slug) => {
                format!("{WORKTREE_PREFIX}{}{TEST_SUFFIX}", slug.0.replace('-', "_"))
            }
        };
        Self(name.into())
    }

    /// The name.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The site's reader: a ClickHouse user and settings profile that read only the site's tenant,
    /// for the SQL a person or a monitor wrote. Users are server-wide, so each site's are named
    /// after its database.
    pub fn reader_user(&self) -> String {
        format!("{}_reader", self.0)
    }

    /// The site's feature reader: the ClickHouse user that [`ClickHouse::fetch`] logs in as,
    /// and the Postgres role of [`Postgres::fetch`] and [`Postgres::execute`].
    ///
    /// [`ClickHouse::fetch`]: crate::ClickHouse::fetch
    /// [`Postgres::fetch`]: crate::Postgres::fetch
    /// [`Postgres::execute`]: crate::Postgres::execute
    pub fn feature_user(&self) -> String {
        format!("{}{FEATURE_SUFFIX}", self.0)
    }

    /// The name of the row policy on each of the site's tables that the readers read.
    pub(crate) fn tenant_policy(&self) -> String {
        format!("{}_tenant", self.0)
    }
}

impl fmt::Display for DatabaseName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        // `SCRY_WORKTREE` is outside input: its parser returns a value or an error, never panics.
        #[test]
        fn slug_parser_never_panics(text in any::<String>()) {
            let _ = text.parse::<WorktreeSlug>();
        }
    }

    #[test]
    fn names_by_target() {
        let slug: WorktreeSlug = "feat-login-2".parse().expect("valid slug");
        assert_eq!(slug.as_str(), "feat-login-2");
        let install = DatabaseName::for_target(&Target::Install);
        assert_eq!(install.as_str(), "scry");
        assert_eq!(install.reader_user(), "scry_reader");
        assert_eq!(install.feature_user(), "scry_feature");
        assert_eq!(install.tenant_policy(), "scry_tenant");
        assert_eq!(
            DatabaseName::for_target(&Target::Worktree(slug.clone())).as_str(),
            "scry_wt_feat_login_2"
        );
        assert_eq!(
            DatabaseName::for_target(&Target::WorktreeTest(slug)).as_str(),
            "scry_wt_feat_login_2_test"
        );
        for bad in ["", "Feat", "feat_x", "-feat", "a b"] {
            assert!(bad.parse::<WorktreeSlug>().is_err(), "{bad}");
        }
    }

    // Only a worktree's test database names a slug, the one it was named for.
    #[test]
    fn a_test_database_names_back_the_slug_it_was_named_for() {
        let slug: WorktreeSlug = "feat-login-2".parse().expect("valid slug");
        let test = DatabaseName::for_target(&Target::WorktreeTest(slug.clone()));
        assert_eq!(
            WorktreeSlug::of_test_database(test.as_str()),
            Some(slug.clone())
        );
        for other in [
            DatabaseName::for_target(&Target::Install).as_str(),
            DatabaseName::for_target(&Target::Worktree(slug)).as_str(),
            "scry_wt_Feat_test",
            "other_feat_test",
        ] {
            assert_eq!(WorktreeSlug::of_test_database(other), None, "{other}");
        }
    }

    #[test]
    fn slugs_never_share_or_truncate_a_database_or_role() {
        let longest = "a".repeat(WorktreeSlug::MAX_LEN);
        let slug: WorktreeSlug = longest.parse().expect("valid slug");
        let database = DatabaseName::for_target(&Target::WorktreeTest(slug));
        assert_eq!(database.feature_user().len(), 63);
        assert!(database.reader_user().len() < 63);
        for ok in ["test", "foo-tests", "foo-test1", "testing"] {
            assert!(ok.parse::<WorktreeSlug>().is_ok(), "{ok}");
        }
        let too_long = "a".repeat(WorktreeSlug::MAX_LEN + 1);
        for bad in ["foo-test", "a-b-test", too_long.as_str()] {
            assert!(bad.parse::<WorktreeSlug>().is_err(), "{bad}");
        }
    }
}
