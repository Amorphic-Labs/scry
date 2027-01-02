//! Whether the list of deleted sessions still holds every deletion scry knows of, which a start
//! checks before anything reads a session file. Without that, scry can't tell an old session from a
//! deleted one, so it asks.

use std::fs;
use std::io::{self, Write as _};
use std::path::PathBuf;

use anyhow::{Context as _, bail, ensure};
use scry_pipeline::{DeletedSessions, ListReceipt};
use scry_schema::TenantId;
use scry_server::Stores;
use scry_store::InstallId;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::files;
use crate::site::Site;

/// The file in the run folder that holds the [`Question`].
const QUESTION: &str = "unknown-deletions.json";

/// What a start asked about the deletions scry may not know of.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    answer: Answer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    /// None yet, so scry stays closed.
    Open,
    /// A person goes on with the list as it is.
    Confirmed,
}

impl Question {
    fn path(site: &Site) -> PathBuf {
        site.run_dir().join(QUESTION)
    }

    fn read(site: &Site) -> anyhow::Result<Option<Self>> {
        let path = Self::path(site);
        match fs::read(&path) {
            Ok(json) => serde_json::from_slice(&json)
                .map(Some)
                .with_context(|| format!("cannot read {}", path.display())),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
        }
    }

    fn write(&self, site: &Site) -> anyhow::Result<()> {
        put(site, &serde_json::to_vec(self)?)
    }
}

/// Puts `json` in place of the question whole, so a crash leaves the old one or the new.
fn put(site: &Site, json: &[u8]) -> anyhow::Result<()> {
    let path = Question::path(site);
    let temp = path.with_extension("json.new");
    let write = || {
        let mut file = fs::File::create(&temp)?;
        file.write_all(json)?;
        file.sync_all()?;
        fs::rename(&temp, &path)
    };
    write().with_context(|| format!("cannot write {}", path.display()))?;
    files::sync_dir(&site.run_dir())
}

/// Drops the question, as when its stores are gone.
pub(crate) fn forget(site: &Site) -> anyhow::Result<()> {
    files::remove_file_if_exists(&Question::path(site))?;
    files::sync_dir(&site.run_dir())
}

/// Starts the witness of a list that has none, on an install that has started before, so the
/// snapshot before a migration says which list went with it.
pub(crate) fn witness_first(list: &DeletedSessions, install: InstallId) -> anyhow::Result<()> {
    if list.witness().is_none() {
        list.witness_as(draw_id(), *install.as_uuid())?;
    }
    Ok(())
}

/// Fails unless `list` holds every deletion that its witness and Postgres say it held, or that a
/// person goes on without them. What the purges of `tenant` in Postgres still name goes back on the
/// list, and when that is all of it nothing is asked. Then both say what the list holds now.
pub(crate) async fn check_complete(
    site: &Site,
    list: &DeletedSessions,
    stores: &Stores,
    tenant: TenantId,
    install: InstallId,
) -> anyhow::Result<()> {
    let question = Question::read(site)?;
    let witness = list.witness();
    let stored = stores.postgres.read_list_receipt().await?;
    if let Some(newest) = find_lost(list, stored)? {
        let unlisted = scry_server::find_unlisted_deletions(stores, tenant, list).await?;
        let is_confirmed = question.is_some_and(|asked| asked.answer == Answer::Confirmed);
        if !is_confirmed && !newest.is_met_by(&list.listed(), &unlisted) {
            Question {
                answer: Answer::Open,
            }
            .write(site)?;
            let held = list.listed().sessions().count();
            bail!(
                "the list of deleted sessions in {} isn't the one scry last wrote: that one held \
                 {}, this one {held}. scry reads no session file until you put back copies of \
                 deleted-sessions.jsonl and deleted-sessions.sha256 and start it again, or run \
                 `scry purge confirm-list` to go on with this one: sessions you deleted can then \
                 come back",
                site.run_dir().display(),
                sessions(newest.session_count),
            );
        }
        let session_count = unlisted.len();
        list.import(unlisted)?;
        tracing::warn!(
            session_count,
            "the list of deleted sessions lost entries; those the purges name are back on it"
        );
    }
    // Stores of another install mean that the folder moved or its stores were replaced.
    let copy_id = witness
        .filter(|witness| witness.install_id == *install.as_uuid())
        .map_or_else(draw_id, |witness| witness.copy_id);
    list.witness_as(copy_id, *install.as_uuid())?;
    stores.postgres.store_list_receipt(&list.receipt()).await?;
    forget(site)
}

/// The newest of what `list`'s witness and Postgres, which has `stored`, say it held that it doesn't
/// hold now; `None` for a list that lost nothing, as on a first start.
fn find_lost(
    list: &DeletedSessions,
    stored: Option<ListReceipt>,
) -> anyhow::Result<Option<ListReceipt>> {
    let mut newest: Option<ListReceipt> = None;
    for receipt in (list.witness().map(|witness| witness.receipt))
        .into_iter()
        .chain(stored)
    {
        let is_newer = newest
            .as_ref()
            .is_none_or(|newest| receipt.last_number > newest.last_number);
        if is_newer && !list.holds(&receipt)? {
            newest = Some(receipt);
        }
    }
    Ok(newest)
}

/// `scry purge confirm-list`: has the next start go on with the list as it is. Fails when no start
/// asked.
pub(crate) fn confirm(site: &Site) -> anyhow::Result<()> {
    let question = Question::read(site)?;
    ensure!(
        question.is_some_and(|asked| asked.answer == Answer::Open),
        "there is nothing to confirm: no start of scry asked about the list of deleted sessions"
    );
    Question {
        answer: Answer::Confirmed,
    }
    .write(site)
}

/// `count` sessions, in words.
fn sessions(count: usize) -> String {
    format!("{count} session{}", if count == 1 { "" } else { "s" })
}

#[expect(
    clippy::disallowed_methods,
    reason = "a copy of the list is told from every other by an id drawn once"
)]
fn draw_id() -> Uuid {
    Uuid::new_v4()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use chrono::DateTime;
    use scry_pipeline::{DeletedSession, DeletionCause};
    use scry_schema::{HarnessKind, SessionId};
    use tempfile::tempdir;

    use super::*;
    use crate::config::Config;

    const LIST: [&str; 2] = ["deleted-sessions.jsonl", "deleted-sessions.sha256"];
    const WITNESS: &str = "last-deletion.json";

    fn load(dir: &Path) -> DeletedSessions {
        DeletedSessions::load(dir.join(LIST[0])).expect("loads")
    }

    fn delete(list: &DeletedSessions, id: u8) {
        list.add(DeletedSession {
            session_id: SessionId::from_bytes([id; 16]),
            harness: HarnessKind::Codex,
            deleted_at: DateTime::UNIX_EPOCH,
            cause: DeletionCause::Asked,
            keeps_usage: true,
        })
        .expect("lists");
    }

    fn install() -> InstallId {
        InstallId::from_uuid(Uuid::from_u128(1))
    }

    /// What is lost of the list in `dir`, by its number, when Postgres has `stored`.
    fn lost(dir: &Path, stored: Option<&ListReceipt>) -> Option<u64> {
        find_lost(&load(dir), stored.cloned())
            .expect("reads")
            .map(|receipt| receipt.last_number)
    }

    #[test]
    fn a_start_tells_a_lost_list_from_one_that_never_was() {
        let dir = tempdir().expect("a temporary folder");
        let dir = dir.path();
        assert_eq!(lost(dir, None), None, "a first start");

        let list = load(dir);
        delete(&list, 1);
        assert_eq!(
            lost(dir, None),
            None,
            "the first start that keeps a witness"
        );
        witness_first(&list, install()).expect("writes the witness");
        let older = LIST.map(|name| fs::read(dir.join(name)).expect("reads"));
        let stored = list.receipt();
        delete(&list, 2);
        assert_eq!(lost(dir, Some(&stored)), None, "Postgres is behind");
        let stored = list.receipt();
        assert_eq!(lost(dir, Some(&stored)), None);
        assert_eq!(lost(dir, None), None, "the folder moved to new stores");

        let newest = [LIST[0], LIST[1], WITNESS].map(|name| {
            let bytes = fs::read(dir.join(name)).expect("reads");
            (name, bytes)
        });
        let put_back = || {
            for (name, bytes) in &newest {
                fs::write(dir.join(name), bytes).expect("writes");
            }
        };
        let remove = |names: &[&str]| {
            for name in names {
                fs::remove_file(dir.join(name)).expect("removes");
            }
        };

        remove(&LIST);
        assert_eq!(lost(dir, None), Some(2), "only the witness is left");
        remove(&[WITNESS]);
        assert_eq!(lost(dir, Some(&stored)), Some(2), "only Postgres is left");

        put_back();
        remove(&[WITNESS]);
        assert_eq!(lost(dir, Some(&stored)), None, "only the witness is gone");

        put_back();
        for (name, bytes) in LIST.iter().zip(&older) {
            fs::write(dir.join(name), bytes).expect("writes");
        }
        assert_eq!(lost(dir, None), Some(2), "an older pair");
        delete(&load(dir), 3);
        assert_eq!(
            lost(dir, None),
            Some(2),
            "an older pair that went on to the same number"
        );

        put_back();
        remove(&LIST[1..]);
        assert_eq!(lost(dir, Some(&stored)), None, "every entry is there");
        put_back();
        remove(&LIST[..1]);
        assert!(DeletedSessions::load(dir.join(LIST[0])).is_err());
    }

    #[test]
    fn a_confirmation_answers_only_a_question_that_was_asked() {
        let dir = tempdir().expect("a temporary folder");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        files::create_private_dir(&site.run_dir()).expect("creates the run folder");
        let refused = confirm(&site).expect_err("nothing asked");
        assert!(refused.to_string().contains("nothing to confirm"));
        Question {
            answer: Answer::Open,
        }
        .write(&site)
        .expect("asks");
        confirm(&site).expect("confirms");
        let answered = Question::read(&site).expect("reads").expect("is kept");
        assert_eq!(answered.answer, Answer::Confirmed);
        assert!(confirm(&site).is_err(), "it is answered already");
        forget(&site).expect("forgets");
        assert_eq!(Question::read(&site).expect("reads"), None);
    }
}
