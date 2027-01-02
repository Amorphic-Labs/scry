//! `secrets.env`: the generated store passwords, the stores' own users' and the site's readers',
//! the sign-in key, and the collector token derived from ClickHouse's password.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{Context, bail};
use scry_agent::CollectorToken;
use scry_sanitizer::{Policy, SecretFingerprint};
use scry_server::SignInKey;
use scry_store::Password;
use sha2::{Digest, Sha256};

use crate::files;

const CLICKHOUSE: &str = "SCRY_CLICKHOUSE_PASSWORD";
const POSTGRES: &str = "SCRY_POSTGRES_PASSWORD";
const CLICKHOUSE_READER: &str = "SCRY_CLICKHOUSE_READER_PASSWORD";
const CLICKHOUSE_FEATURE: &str = "SCRY_CLICKHOUSE_FEATURE_PASSWORD";
const POSTGRES_FEATURE: &str = "SCRY_POSTGRES_FEATURE_PASSWORD";
const SIGN_IN: &str = "SCRY_SIGN_IN_KEY";

/// What the collector token hashes before ClickHouse's password, so it never equals a hash of
/// that password made for another purpose.
const COLLECTOR_TOKEN_DOMAIN: &[u8] = b"scry collector token\0";

/// Every key, in the order `create` writes them; `just services-up` writes the same set.
const KEYS: [&str; 6] = [
    CLICKHOUSE,
    POSTGRES,
    CLICKHOUSE_READER,
    CLICKHOUSE_FEATURE,
    POSTGRES_FEATURE,
    SIGN_IN,
];

/// The keys whose passwords the stores keep with their data: Postgres's own user's, which its
/// volume was created with, ClickHouse's, and the Postgres feature role's, which the price
/// dictionaries' DDL holds. `up` sets the readers' passwords at each start.
const STORE_KEYS: [&str; 3] = [CLICKHOUSE, POSTGRES, POSTGRES_FEATURE];

/// The store passwords, the stores' own users' and the site's readers', and the sign-in key.
/// Their `Debug` never shows them.
#[derive(Debug)]
pub(crate) struct Secrets {
    clickhouse: Password,
    postgres: Password,
    clickhouse_reader: Password,
    clickhouse_feature: Password,
    postgres_feature: Password,
    sign_in: Password,
}

impl Secrets {
    /// ClickHouse's password.
    pub(crate) const fn clickhouse(&self) -> &Password {
        &self.clickhouse
    }

    /// Postgres's password.
    pub(crate) const fn postgres(&self) -> &Password {
        &self.postgres
    }

    /// The password of ClickHouse's reader user, which MCP's `query_sql` logs in as.
    pub(crate) const fn clickhouse_reader(&self) -> &Password {
        &self.clickhouse_reader
    }

    /// The password of ClickHouse's feature reader, which features read as.
    pub(crate) const fn clickhouse_feature(&self) -> &Password {
        &self.clickhouse_feature
    }

    /// The password of Postgres's feature role, which features read and write as.
    pub(crate) const fn postgres_feature(&self) -> &Password {
        &self.postgres_feature
    }

    /// The key the server requires of every caller of its API. A new one, which `up` writes when
    /// its line is gone, signs every browser out.
    pub(crate) fn sign_in_key(&self) -> SignInKey {
        SignInKey::new(self.sign_in.expose())
    }

    /// The token the collector's receiver requires of every request, which only the agent shows,
    /// derived from ClickHouse's password rather than stored, since whoever reads that password
    /// can write the raw tables without the token: the SHA-256 of [`COLLECTOR_TOKEN_DOMAIN`] and
    /// the password, as lowercase hex.
    pub(crate) fn collector_token(&self) -> CollectorToken {
        let digest = Sha256::new()
            .chain_update(COLLECTOR_TOKEN_DOMAIN)
            .chain_update(self.clickhouse.expose())
            .finalize();
        CollectorToken::new(&files::hex(&digest)).expect("hex digits are visible ASCII")
    }

    /// Compiles the local sanitize policy, which tags each of these passwords and the collector
    /// token wherever it appears and ignores the values of the `ignored` secret fingerprints.
    /// Compiles every rule, so call it once per process.
    pub(crate) fn compile_policy(&self, ignored: &[SecretFingerprint]) -> Policy {
        let token = self.collector_token();
        let Self {
            clickhouse,
            postgres,
            clickhouse_reader,
            clickhouse_feature,
            postgres_feature,
            sign_in,
        } = self;
        let passwords = [
            clickhouse,
            postgres,
            clickhouse_reader,
            clickhouse_feature,
            postgres_feature,
            sign_in,
        ];
        let secrets: Vec<&str> = passwords
            .iter()
            .map(|password| password.expose())
            .chain([token.expose()])
            .collect();
        Policy::local_on_host(&secrets, ignored)
    }

    /// Reads `path`, `KEY=value` lines as `just services-up` writes them. Errors name the key,
    /// never a value.
    pub(crate) fn read(path: &Path) -> anyhow::Result<Self> {
        let text =
            fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("cannot parse {}", path.display()))
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        let mut values = entries(text)?;
        let mut take = |key: &str| {
            values
                .remove(key)
                .with_context(|| format!("{key} is missing"))
        };
        Ok(Self {
            clickhouse: take(CLICKHOUSE)?,
            postgres: take(POSTGRES)?,
            clickhouse_reader: take(CLICKHOUSE_READER)?,
            clickhouse_feature: take(CLICKHOUSE_FEATURE)?,
            postgres_feature: take(POSTGRES_FEATURE)?,
            sign_in: take(SIGN_IN)?,
        })
    }

    /// Whether the files at `ours` and `theirs` hold the same passwords for [`STORE_KEYS`]; a
    /// key either lacks counts as different. Other keys may differ or be missing, as in a file
    /// written before a key existed.
    pub(crate) fn have_same_store_passwords(ours: &Path, theirs: &Path) -> anyhow::Result<bool> {
        let read = |path: &Path| {
            fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
        };
        let (ours_text, theirs_text) = (read(ours)?, read(theirs)?);
        let ours_entries =
            entries(&ours_text).with_context(|| format!("cannot parse {}", ours.display()))?;
        let theirs_entries =
            entries(&theirs_text).with_context(|| format!("cannot parse {}", theirs.display()))?;
        Ok(STORE_KEYS.iter().all(|key| {
            matches!(
                (ours_entries.get(key), theirs_entries.get(key)),
                (Some(ours), Some(theirs)) if ours == theirs
            )
        }))
    }

    /// Writes new passwords to `path` with mode 0600, unless the file exists. The file is
    /// written under a private name and published with a hard link, which fails when another
    /// run won, so no reader ever sees half a file. The folder is synced before this returns,
    /// so the name survives a crash once `up` creates the store volumes.
    pub(crate) fn create(path: &Path) -> anyhow::Result<()> {
        let tmp = path.with_extension(format!("env.{}", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("cannot create {}", tmp.display()))?;
        let lines = KEYS
            .iter()
            .map(|key| password_line(key))
            .collect::<anyhow::Result<String>>()?;
        let written = file
            .write_all(lines.as_bytes())
            .and_then(|()| file.sync_all())
            .context("cannot write the passwords");
        let linked = written.and_then(|()| match fs::hard_link(&tmp, path) {
            Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => {
                Err(e).with_context(|| format!("cannot create {}", path.display()))
            }
            _ => Ok(()),
        });
        fs::remove_file(&tmp).with_context(|| format!("cannot remove {}", tmp.display()))?;
        linked?;
        let dir = path
            .parent()
            .with_context(|| format!("{} has no folder", path.display()))?;
        files::sync_dir(dir)
    }

    /// Writes `from`'s lines to `to`, private to the user and on disk, without its sign-in key and
    /// with `sign_in_of`'s, when that file has one. A key made anew since a backup signed out
    /// everyone who had the old one, so a backup neither holds nor brings back one. A release from
    /// before sign-in also refuses to restore a file that holds one.
    pub(crate) fn copy_store_passwords(
        from: &Path,
        to: &Path,
        sign_in_of: Option<&Path>,
    ) -> anyhow::Result<()> {
        let read = |path: &Path| {
            fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))
        };
        let is_sign_in = |line: &&str| line.trim().starts_with(SIGN_IN);
        let (theirs, ours) = (read(from)?, sign_in_of.map(read).transpose()?);
        let text: String = theirs
            .lines()
            .filter(|line| !is_sign_in(line))
            .chain(ours.iter().flat_map(|ours| ours.lines().filter(is_sign_in)))
            .flat_map(|line| [line, "\n"])
            .collect();
        // Over the file's old bytes only once whole, since the stores open with no other password.
        let tmp = to.with_extension(format!("env.{}", std::process::id()));
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .and_then(|mut file| {
                file.write_all(text.as_bytes())?;
                file.sync_all()
            })
            .and_then(|()| fs::rename(&tmp, to))
            .with_context(|| format!("cannot write {}", to.display()))
    }

    /// Appends a new password for each key `path` lacks, as `just services-up` does, so a file
    /// written before a key existed gains it before [`Self::read`] asks for every key. `up` sets
    /// the reader and feature passwords at each start, so an added one takes effect.
    pub(crate) fn add_missing(path: &Path) -> anyhow::Result<()> {
        let text =
            fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        let present: Vec<&str> = text
            .lines()
            .filter_map(|line| line.trim().split_once('=').map(|(key, _)| key))
            .collect();
        let lines = KEYS
            .iter()
            .filter(|key| !present.contains(key))
            .map(|key| password_line(key))
            .collect::<anyhow::Result<String>>()?;
        if lines.is_empty() {
            return Ok(());
        }
        // A file edited by hand can end inside its last line, which the first added one would join.
        let separator = if text.is_empty() || text.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        OpenOptions::new()
            .append(true)
            .open(path)
            .and_then(|mut file| {
                file.write_all(format!("{separator}{lines}").as_bytes())?;
                file.sync_all()
            })
            .with_context(|| format!("cannot add the missing passwords to {}", path.display()))
    }
}

/// The passwords of `text`'s `KEY=value` lines, by key; keys may be missing.
fn entries(text: &str) -> anyhow::Result<BTreeMap<&'static str, Password>> {
    let mut values = BTreeMap::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let Some((key, value)) = line.split_once('=') else {
            bail!("a line has no `=`");
        };
        let Some(&key) = KEYS.iter().find(|known| **known == key) else {
            bail!("unknown key `{key}`");
        };
        values.insert(key, Password::new(value));
    }
    Ok(values)
}

/// One `KEY=value` line of `secrets.env` with a new password.
fn password_line(key: &str) -> anyhow::Result<String> {
    Ok(format!("{key}={}\n", random_hex()?))
}

/// 24 random bytes as 48 hex characters, as `openssl rand -hex 24` gives.
fn random_hex() -> anyhow::Result<String> {
    let mut bytes = [0_u8; 24];
    fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .context("cannot read /dev/urandom")?;
    Ok(files::hex(&bytes))
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;
    use std::os::unix::fs::PermissionsExt;

    use proptest::prelude::*;
    use tempfile::tempdir;

    use super::*;

    proptest! {
        // secrets.env is user-editable: its parser returns a value or an error, never panics.
        #[test]
        fn secrets_parse_never_panics(text in any::<String>()) {
            let _ = Secrets::parse(&text);
        }
    }

    #[test]
    fn a_snapshot_keeps_the_store_passwords_without_the_sign_in_key() {
        let dir = tempdir().expect("tempdir");
        let live = dir.path().join("secrets.env");
        let backup = dir.path().join("snapshot.env");
        Secrets::create(&live).expect("created");
        Secrets::copy_store_passwords(&live, &backup, None).expect("snapshot");
        let text = fs::read_to_string(&backup).expect("snapshot");
        let snapshot = entries(&text).expect("passwords");
        assert!(!snapshot.contains_key(SIGN_IN));
        assert_eq!(snapshot.len(), KEYS.len() - 1);
        assert!(Secrets::have_same_store_passwords(&live, &backup).expect("reads"));
        Secrets::read(&live).expect("the live key stays");
    }

    #[test]
    fn creates_private_passwords_once() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("secrets.env");
        Secrets::create(&path).expect("created");
        let mode = fs::metadata(&path).expect("exists").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let first = Secrets::read(&path).expect("reads");
        let passwords = [
            first.clickhouse(),
            first.postgres(),
            first.clickhouse_reader(),
            first.clickhouse_feature(),
            first.postgres_feature(),
            &first.sign_in,
        ];
        for (index, password) in passwords.iter().enumerate() {
            assert_eq!(password.expose().len(), 48);
            assert!(!passwords[..index].contains(password), "{index} repeats");
        }

        // A second run keeps the first passwords, which the store volumes were created with.
        Secrets::create(&path).expect("no-op");
        let second = Secrets::read(&path).expect("reads");
        assert_eq!(second.clickhouse(), first.clickhouse());
        assert_eq!(fs::read_dir(dir.path()).expect("lists").count(), 1);
    }

    #[test]
    fn an_older_file_gains_the_missing_passwords_and_keeps_its_own() {
        let dir = tempdir().expect("tempdir");
        let path = dir.path().join("secrets.env");
        fs::write(
            &path,
            // Edited by hand, so without the newline at its end.
            format!("{CLICKHOUSE}=synthetic-a\n{POSTGRES}=synthetic-b"),
        )
        .expect("writes");
        Secrets::add_missing(&path).expect("adds");
        let secrets = Secrets::read(&path).expect("every key is present");
        assert_eq!(secrets.clickhouse().expose(), "synthetic-a");
        assert_eq!(secrets.postgres().expose(), "synthetic-b");

        // A complete file stays as it is.
        let complete = fs::read_to_string(&path).expect("reads");
        Secrets::add_missing(&path).expect("no-op");
        assert_eq!(fs::read_to_string(&path).expect("reads"), complete);
    }

    #[test]
    fn only_the_passwords_the_stores_keep_must_match() {
        let dir = tempdir().expect("tempdir");
        let file = |name: &str, lines: &[(&str, &str)]| {
            let path = dir.path().join(name);
            let text = lines.iter().fold(String::new(), |mut text, (key, value)| {
                writeln!(text, "{key}={value}").expect("writing to a String");
                text
            });
            fs::write(&path, text).expect("writes");
            path
        };
        let every = KEYS.map(|key| (key, "synthetic"));
        let ours = file("ours.env", &every);
        let with = |key: &str, value: &'static str| -> Vec<(&str, &str)> {
            every
                .iter()
                .map(|&(k, v)| if k == key { (k, value) } else { (k, v) })
                .collect()
        };
        let without = |key: &str| -> Vec<(&str, &str)> {
            every.iter().copied().filter(|&(k, _)| k != key).collect()
        };
        let cases = [
            ("the same file", every.to_vec(), true),
            (
                "an older file without a reader key",
                without(CLICKHOUSE_FEATURE),
                true,
            ),
            (
                "another reader password",
                with(CLICKHOUSE_READER, "other"),
                true,
            ),
            (
                "another feature reader password",
                with(CLICKHOUSE_FEATURE, "other"),
                true,
            ),
            (
                "another ClickHouse password",
                with(CLICKHOUSE, "other"),
                false,
            ),
            ("another Postgres password", with(POSTGRES, "other"), false),
            (
                "another feature role password",
                with(POSTGRES_FEATURE, "other"),
                false,
            ),
            ("no feature role password", without(POSTGRES_FEATURE), false),
        ];
        for (case, lines, same) in cases {
            let theirs = file("theirs.env", &lines);
            let compared = Secrets::have_same_store_passwords(&ours, &theirs).expect("compares");
            assert_eq!(compared, same, "{case}");
        }
    }

    #[test]
    fn the_published_name_is_synced_before_create_returns() {
        // Writable and searchable but unreadable: everything but opening the folder to sync it
        // succeeds, so only the sync can fail.
        let dir = tempdir().expect("tempdir");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o300)).expect("restricts");
        let path = dir.path().join("secrets.env");
        let error = Secrets::create(&path).expect_err("the folder can't be opened");
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).expect("restores");
        assert!(format!("{error}").starts_with("cannot sync"), "{error:#}");
        assert!(path.exists());
    }

    #[test]
    fn errors_never_show_a_value() {
        let secret = "synthetic-secret-value";
        for text in [
            format!("{CLICKHOUSE}={secret}\n"),
            format!("{CLICKHOUSE}={secret}\nOTHER={secret}\n"),
            format!("{CLICKHOUSE}{secret}\n"),
        ] {
            let error = Secrets::parse(&text).expect_err("invalid");
            assert!(!format!("{error:#}").contains(secret), "{error:#}");
        }
        let every = KEYS.iter().fold(String::new(), |mut text, key| {
            writeln!(text, "{key}={secret}").expect("writing to a String");
            text
        });
        let secrets = Secrets::parse(&format!("# generated\n\n{every}")).expect("valid");
        assert!(!format!("{secrets:?}").contains(secret));
    }

    /// Secrets whose ClickHouse password is `synthetic-password` and every other one
    /// `synthetic-<key>`.
    fn synthetic() -> Secrets {
        let text = KEYS.iter().fold(String::new(), |mut text, &key| {
            let value = if key == CLICKHOUSE {
                "synthetic-password".to_owned()
            } else {
                format!("synthetic-{key}")
            };
            writeln!(text, "{key}={value}").expect("writing to a String");
            text
        });
        Secrets::parse(&text).expect("valid")
    }

    #[test]
    fn the_policy_tags_every_password_and_the_collector_token() {
        let secrets = synthetic();
        let token = secrets.collector_token();
        let values: Vec<String> = KEYS
            .iter()
            .map(|key| format!("synthetic-{key}"))
            .chain(["synthetic-password".to_owned(), token.expose().to_owned()])
            .filter(|value| value != &format!("synthetic-{CLICKHOUSE}"))
            .collect();
        let text = values.join(" ");
        let policy = secrets.compile_policy(&[]);
        let tagged: Vec<&str> = policy
            .scan(text.as_bytes())
            .into_iter()
            .filter(|m| &*m.rule == scry_sanitizer::HOST_SECRET)
            .map(|m| &text[m.span])
            .collect();
        assert_eq!(
            tagged,
            values.iter().map(String::as_str).collect::<Vec<_>>()
        );
        let ignored = SecretFingerprint::of(token.expose().as_bytes());
        let suppressed: Vec<&str> = secrets
            .compile_policy(&[ignored])
            .scan_values(token.expose().as_bytes())
            .suppressed
            .into_iter()
            .map(|m| &token.expose()[m.span])
            .collect();
        assert_eq!(suppressed, [token.expose()]);
    }

    #[test]
    fn the_collector_token_is_derived_from_clickhouses_password() {
        let secrets = synthetic();
        // Computed independently, `printf 'scry collector token\0synthetic-password' | sha256sum`;
        // `tests/e2e.rs` repeats the derivation, so a change here changes it there too.
        assert_eq!(
            secrets.collector_token().expose(),
            "74d507d8217ffc0d22a02ddfe43b3082cc21f9333f6909fca3a4f3433bf76590"
        );
    }

    #[test]
    fn a_missing_password_is_named() {
        for missing in KEYS {
            let text =
                KEYS.iter()
                    .filter(|key| **key != missing)
                    .fold(String::new(), |mut text, key| {
                        writeln!(text, "{key}=synthetic").expect("writing to a String");
                        text
                    });
            let error = Secrets::parse(&text).expect_err("a key is missing");
            assert_eq!(error.to_string(), format!("{missing} is missing"));
        }
    }
}
