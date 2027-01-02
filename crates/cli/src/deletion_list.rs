//! Whether the list of deleted sessions holds every deletion there was, which a start checks before
//! anything reads a session file or answers a request. Without that, scry can't tell an old session
//! from a deleted one, so it asks: after the list lost entries, and after a restore whose sessions
//! may have been deleted since the backup on a list this one knows nothing of.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, bail};
use chrono::{DateTime, Utc};
use scry_pipeline::{DeletedSession, DeletedSessions, ListReceipt, ListWitness};
use scry_schema::{SessionId, TenantId};
use scry_server::Stores;
use scry_store::{ClickHouse, InstallId, Postgres, PostgresConfig};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::backup::{BackupName, Manifest};
use crate::site::Site;
use crate::terminal::{AtPath as _, Failure, Next, PathError};
use crate::{files, restore, up};

#[derive(Debug, thiserror::Error)]
#[error(
    "scry keeps the restored backup's {} hidden: it can't tell which were deleted after {}. The \
     list in {} deletes {deletions}.",
    sessions(*count), taken_at.format("%Y-%m-%d %H:%M UTC"), path.display()
)]
struct HiddenError {
    count: usize,
    taken_at: DateTime<Utc>,
    path: PathBuf,
    deletions: String,
}

#[derive(Debug, thiserror::Error)]
#[error(
    "the list of deleted sessions in {} isn't the one scry last wrote: that one held {}, this \
     one {held}. Put back copies of deleted-sessions.jsonl and deleted-sessions.sha256 and \
     start scry again.",
    path.display(), sessions(*expected)
)]
struct LostError {
    path: PathBuf,
    expected: usize,
    held: usize,
}

/// The file in the run folder that holds the [`Question`]. After a restore the restored database
/// has it as its note too, since the folder can be replaced.
const QUESTION: &str = "unknown-deletions.json";

/// What a start asked about the deletions scry may not know of.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    /// The restore whose stores scry hasn't served yet, if one is what it asks about.
    restored: Option<Restored>,
    answer: Answer,
}

/// What a restore put in the stores.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Restored {
    /// When the backup was taken.
    taken_at: DateTime<Utc>,
    /// The list that went with the backup; `None` when the backup doesn't know.
    deletion_list: Option<ListWitness>,
    /// Whether the backup is a snapshot, which never leaves its install.
    is_snapshot: bool,
    /// What this install's list held when its stores were replaced; `None` when there were none it
    /// had served, so nothing says that the backup is its own.
    replaced: Option<ListReceipt>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Answer {
    /// None yet, so scry stays closed.
    Open,
    /// Scry goes on with the list this is of, as a person said or a start found out.
    Accepted(ListReceipt),
}

impl Restored {
    pub(crate) fn new(
        name: BackupName,
        manifest: Option<&Manifest>,
        replaced: Option<ListReceipt>,
    ) -> Self {
        Self {
            taken_at: name.time.and_utc(),
            deletion_list: manifest.and_then(|manifest| manifest.deletion_list.clone()),
            is_snapshot: name.is_pre_migration(),
            replaced,
        }
    }

    /// Whether `list` names every session deleted since the backup: only this install's own, the
    /// copy the backup names, as scry itself wrote it and not older than at the restore. One put here
    /// by hand may share its beginning and have gone on elsewhere.
    pub(crate) fn is_covered_by(&self, list: &DeletedSessions) -> anyhow::Result<bool> {
        let (Some(ours), Some(replaced)) = (list.witness(), &self.replaced) else {
            return Ok(false);
        };
        if ours.receipt != list.receipt() || !list.holds(replaced)? {
            return Ok(false);
        }
        Ok(match &self.deletion_list {
            // Only old snapshots lack a list identity. Their files live in this volume.
            None => self.is_snapshot,
            Some(theirs) => {
                ours.copy_id == theirs.copy_id
                    && ours.install_id == theirs.install_id
                    && list.holds(&theirs.receipt)?
            }
        })
    }
}

impl Question {
    fn path(site: &Site) -> PathBuf {
        site.run_dir().join(QUESTION)
    }

    fn read(site: &Site) -> anyhow::Result<Option<Self>> {
        let json = stored(site)?;
        if json.is_empty() {
            return Ok(None);
        }
        serde_json::from_slice(&json)
            .map(Some)
            .at("cannot read", &Self::path(site))
    }

    fn write(&self, site: &Site) -> anyhow::Result<()> {
        put(&Self::path(site), &serde_json::to_vec(self)?)
    }

    fn accepts(&self, list: &DeletedSessions) -> bool {
        self.answer == Answer::Accepted(list.receipt())
    }
}

/// Saves the question or its undo copy whole, so a crash leaves the old one or the new.
pub(crate) fn put(path: &Path, json: &[u8]) -> anyhow::Result<()> {
    let temp = path.with_extension("json.new");
    let write = || {
        let mut file = fs::File::create(&temp)?;
        file.write_all(json)?;
        file.sync_all()?;
        fs::rename(&temp, path)
    };
    write().at("cannot write", path)?;
    files::sync_dir(path.parent().expect("a file in the run folder"))
}

/// Drops the question, as when its stores are gone.
pub(crate) fn forget(site: &Site) -> anyhow::Result<()> {
    files::remove_file_if_exists(&Question::path(site))?;
    files::sync_dir(&site.run_dir())
}

/// The question as it is stored, for [`put_back`]; empty when there is none.
pub(crate) fn stored(site: &Site) -> anyhow::Result<Vec<u8>> {
    let path = Question::path(site);
    match fs::read(&path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Ok(json) if json.is_empty() => bail!(Failure::of(
            PathError {
                what: "empty question in",
                path
            },
            Next::look_at_scry()
        )),
        read => read.at("cannot read", &path),
    }
}

/// Puts back the question [`stored`] returned, with the stores it is about.
pub(crate) fn put_back(site: &Site, stored: &[u8]) -> anyhow::Result<()> {
    if stored.is_empty() {
        return forget(site);
    }
    put(&Question::path(site), stored)
}

/// Has the next starts ask about the sessions of `restored` until scry serves them.
pub(crate) fn ask_after(site: &Site, restored: Restored) -> anyhow::Result<()> {
    Question {
        restored: Some(restored),
        answer: Answer::Open,
    }
    .write(site)
}

/// What the list held when the stores a restore is about to replace were last this install's own. A
/// restore that scry hasn't served can have made them itself.
pub(crate) fn find_replaced(
    site: &Site,
    list: &DeletedSessions,
) -> anyhow::Result<Option<ListReceipt>> {
    Ok(
        match Question::read(site)?.and_then(|asked| asked.restored) {
            Some(pending) => pending.replaced,
            None => Some(list.receipt()),
        },
    )
}

/// The question on the database, which a restore put there.
async fn read_noted(site: &Site, config: &PostgresConfig) -> anyhow::Result<Option<Question>> {
    Postgres::read_note(config, &site.database())
        .await?
        .map(|noted| serde_json::from_str(&noted).context("cannot read the restore's note"))
        .transpose()
}

/// Whether a restore asked and scry hasn't served its stores yet.
pub(crate) fn is_restore_pending(site: &Site) -> anyhow::Result<bool> {
    Ok(Question::read(site)?.is_some_and(|asked| asked.restored.is_some()))
}

/// The list to name in a backup of the stores as they are: this folder's, unless a restore put
/// sessions in them whose deletions it may not know.
pub(crate) fn describe(site: &Site, list: &DeletedSessions) -> anyhow::Result<Option<ListWitness>> {
    let is_unsure = is_restore_pending(site)?;
    Ok(list.witness().filter(|_| !is_unsure))
}

/// The question, taken over from the restored database when this folder isn't the one that restored
/// it, which keeps backups and older versions out as the restore did.
async fn read_either(site: &Site, config: &PostgresConfig) -> anyhow::Result<Option<Question>> {
    let asked = Question::read(site)?;
    let Some(noted) = read_noted(site, config).await? else {
        return Ok(asked);
    };
    let asked = match asked {
        Some(asked) if asked.restored == noted.restored => asked,
        _ => {
            noted.write(site)?;
            noted
        }
    };
    // A crash between the two writes left the question alone.
    if !up::is_checking_deletions(site)? {
        fs::write(
            site.run_dir().join(up::RESTORE_MARK),
            up::CHECKING_DELETIONS,
        )?;
    }
    Ok(Some(asked))
}

/// Fails while the stores hold a restored backup's sessions and neither `list` says which were
/// deleted since, nor a person goes on with `list` after reading what it deletes.
pub(crate) async fn check_restored(
    site: &Site,
    config: &PostgresConfig,
    list: &DeletedSessions,
    clickhouse: &ClickHouse,
) -> anyhow::Result<()> {
    let Some(asked) = read_either(site, config).await? else {
        return Ok(());
    };
    let is_accepted = asked.accepts(list);
    let Some(restored) = asked.restored else {
        return Ok(());
    };
    if is_accepted || restored.is_covered_by(list)? {
        // A crash before check_complete records this list must leave the question open.
        return Ok(());
    }
    let taken_at = restored.taken_at;
    // An answer about another list would leave nothing to confirm.
    if asked.answer != Answer::Open {
        ask_after(site, restored)?;
    }
    let stored = clickhouse.read_sessions_of_all().await?;
    let after = if restore::kept_snapshot(site).is_some() {
        ", which shows the rest, even any deleted elsewhere, and start scry again. `scry \
         down`, then `scry restore --undo` puts back what was here before"
    } else {
        ", which shows the rest, even any deleted elsewhere, and start scry again"
    };
    bail!(Failure::of(
        HiddenError {
            count: stored.len(),
            taken_at,
            path: site.run_dir(),
            deletions: describe_deletions(list, &stored)
        },
        Next::run(
            "if the backup's machine has a newer list, copy its deleted-sessions.jsonl and \
             deleted-sessions.sha256 there first. Then run ",
            "scry purge confirm-list",
            after
        )
    ))
}

/// Which of the `stored` sessions `list` deletes, in words.
fn describe_deletions(list: &DeletedSessions, stored: &BTreeSet<SessionId>) -> String {
    let listed = list.listed();
    let deleted = || (listed.sessions()).filter(|deleted| stored.contains(&deleted.session_id));
    last_deleted(deleted()).map_or_else(
        || "none of them".to_owned(),
        |last| format!("{} of them, {last}", deleted().count()),
    )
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
        let is_confirmed = (question.as_ref()).is_some_and(|asked| asked.accepts(list));
        if !is_confirmed && !newest.is_met_by(&list.listed(), &unlisted) {
            Question {
                restored: question.and_then(|asked| asked.restored),
                answer: Answer::Open,
            }
            .write(site)?;
            let held = list.listed().sessions().count();
            bail!(Failure::of(
                LostError {
                    path: site.run_dir(),
                    expected: newest.session_count,
                    held
                },
                Next::run(
                    "without copies, run ",
                    "scry purge confirm-list",
                    " to go on with this one: sessions you deleted can then come back"
                )
            ));
        }
        let session_count = unlisted.len();
        list.import(unlisted)?;
        tracing::warn!(
            session_count,
            "the list of deleted sessions lost entries; those the purges name are back on it"
        );
    }
    // Stores of another install mean that the folder moved or its stores were replaced. Stores that
    // replaced none may hold another machine's backup, whose folder was copied here with them.
    let is_known_host = (question.as_ref())
        .and_then(|asked| asked.restored.as_ref())
        .is_none_or(|restored| restored.replaced.is_some());
    let copy_id = witness
        .filter(|witness| is_known_host && witness.install_id == *install.as_uuid())
        .map_or_else(draw_id, |witness| witness.copy_id);
    list.witness_as(copy_id, *install.as_uuid())?;
    stores.postgres.store_list_receipt(&list.receipt()).await?;
    match question.and_then(|asked| asked.restored) {
        // Until the server answers, a start that fails must still hide what it was to delete.
        Some(restored) => Question {
            restored: Some(restored),
            answer: Answer::Accepted(list.receipt()),
        }
        .write(site),
        None => forget(site),
    }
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

/// What the next start stops for unless a person confirms the list. Right after a restore that is
/// nothing when this install's own list answers it.
fn read_unanswered(site: &Site, list: &DeletedSessions) -> anyhow::Result<Option<Question>> {
    let Some(asked) = Question::read(site)?.filter(|asked| asked.answer == Answer::Open) else {
        return Ok(None);
    };
    let is_covered = match &asked.restored {
        Some(restored) => restored.is_covered_by(list)?,
        None => false,
    };
    Ok((!is_covered).then_some(asked))
}

/// Whether the next start stops unless a person confirms the list.
pub(crate) fn needs_confirmation(site: &Site) -> anyhow::Result<bool> {
    // A list that can't be read is no news of `scry status` while nothing asks.
    Ok(Question::read(site)?.is_some()
        && read_unanswered(site, &site.deleted_sessions()?)?.is_some())
}

/// `scry purge confirm-list`: has the next start go on with the list as it is now, and no other,
/// once `agree` was told what that does. Fails when nothing asks about the list.
pub(crate) fn confirm(
    site: &Site,
    agree: impl FnOnce(&str) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let list = site.deleted_sessions()?;
    let Some(Question { restored, .. }) = read_unanswered(site, &list)? else {
        bail!(Failure::new(
            "there is nothing to confirm: scry isn't asking about the list of deleted sessions",
            Next::look_at_scry()
        ));
    };
    agree(&effect_of(site, &list, restored.as_ref()))?;
    Question {
        restored,
        answer: Answer::Accepted(list.receipt()),
    }
    .write(site)
}

/// What the next start does once a person goes on with `list`. The stores are down, so it can't say
/// how many of the restored sessions that deletes.
fn effect_of(site: &Site, list: &DeletedSessions, restored: Option<&Restored>) -> String {
    let held = last_deleted(list.listed().sessions()).map_or_else(
        || "no session".to_owned(),
        |last| format!("{}, {last}", sessions(list.listed().sessions().count())),
    );
    let effect = match restored {
        None => "scry goes on with it: a deleted session it doesn't name can come back".to_owned(),
        Some(Restored { taken_at, .. }) => format!(
            "The next start deletes those from the restored backup and shows every other session, \
             even one deleted elsewhere after {}",
            taken_at.format("%Y-%m-%d %H:%M UTC")
        ),
    };
    format!(
        "The list of deleted sessions in {} names {held}.\n{effect}.\n",
        site.run_dir().display()
    )
}

/// When the last of `deleted` was deleted, in words; `None` when there is none.
fn last_deleted<'a>(deleted: impl Iterator<Item = &'a DeletedSession>) -> Option<String> {
    let last = deleted.map(|deleted| deleted.deleted_at).max()?;
    Some(format!(
        "the last one deleted on {}",
        last.format("%-d %B %Y")
    ))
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

    use scry_pipeline::DeletionCause;
    use scry_schema::HarnessKind;
    use tempfile::{TempDir, tempdir};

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

    /// A folder whose list names the sessions `ids`, and that is copy `copy_id` of it, if a start
    /// said so.
    fn host(ids: &[u8], copy_id: Option<u128>) -> (TempDir, DeletedSessions) {
        let dir = tempdir().expect("a temporary folder");
        let list = load(dir.path());
        for &id in ids {
            delete(&list, id);
        }
        if let Some(copy_id) = copy_id {
            list.witness_as(Uuid::from_u128(copy_id), *install().as_uuid())
                .expect("writes the witness");
        }
        (dir, list)
    }

    /// A restore of the backup that the host of `list` took.
    fn restored(list: &DeletedSessions, replaced: Option<&DeletedSessions>) -> Restored {
        Restored {
            taken_at: DateTime::UNIX_EPOCH,
            deletion_list: list.witness(),
            is_snapshot: false,
            replaced: replaced.map(DeletedSessions::receipt),
        }
    }

    #[test]
    fn only_the_backups_own_list_or_a_later_one_of_it_says_what_was_deleted_since() {
        let (_dir, backup) = host(&[1, 2], Some(1));
        let covers = |ids: &[u8], copy_id: Option<u128>, replaced_stores: bool| {
            let (_dir, list) = host(ids, copy_id);
            restored(&backup, replaced_stores.then_some(&list))
                .is_covered_by(&list)
                .expect("reads")
        };
        assert!(covers(&[1, 2], Some(1), true), "nothing was deleted since");
        assert!(covers(&[1, 2, 3], Some(1), true), "its own later list");
        assert!(!covers(&[1], Some(1), true), "its list was put back older");
        assert!(!covers(&[1, 3], Some(1), true), "and went on from there");

        assert!(!covers(&[], None, false), "a fresh host");
        assert!(!covers(&[1, 2], None, false), "an equal number");
        assert!(!covers(&[1, 2, 3], None, false), "a longer list, brought");
        assert!(!covers(&[1, 3, 4], None, false), "a longer list of another");
        assert!(
            !covers(&[1, 2, 3], Some(1), false),
            "the whole folder moved"
        );
        assert!(
            !covers(&[1, 2], Some(1), false),
            "it moved as the backup was"
        );

        assert!(!covers(&[1, 2], Some(2), true), "another install");
        assert!(
            !covers(&[1, 2, 3], Some(2), true),
            "another install that took the list over, then deleted one itself"
        );
        let (dir, list) = host(&[1, 2], Some(2));
        drop(list);
        let witness = fs::read(dir.path().join(WITNESS)).expect("reads");
        delete(&load(dir.path()), 3);
        fs::write(dir.path().join(WITNESS), witness).expect("puts it back");
        let brought = restored(&backup, Some(&backup)).is_covered_by(&load(dir.path()));
        assert!(!brought.expect("reads"), "a longer list brought to another");

        let (dir, list) = host(&[1, 2], Some(1));
        drop(list);
        let witness = fs::read(dir.path().join(WITNESS)).expect("reads");
        delete(&load(dir.path()), 3);
        fs::write(dir.path().join(WITNESS), witness).expect("puts it back");
        let brought = restored(&backup, Some(&backup)).is_covered_by(&load(dir.path()));
        assert!(!brought.expect("reads"), "a longer list brought to its own");

        let (_dir, newest) = host(&[1, 2, 3], Some(1));
        let (_dir, older) = host(&[1, 2], Some(1));
        let older = restored(&backup, Some(&newest)).is_covered_by(&older);
        assert!(
            !older.expect("reads"),
            "its folder, put back as the backup was"
        );
    }

    #[test]
    fn a_snapshot_from_another_copy_does_not_override_a_missing_list() {
        let (_backup_dir, backup) = host(&[], Some(1));
        let (_other_dir, other) = host(&[], Some(2));
        let mut snapshot = restored(&backup, Some(&other));
        snapshot.is_snapshot = true;
        assert!(!snapshot.is_covered_by(&other).expect("reads"));
    }

    #[test]
    fn a_question_says_which_restored_sessions_the_list_deletes() {
        let (_dir, list) = host(&[1, 2, 3], None);
        let describe = |stored: &[u8]| {
            let stored = stored.iter().map(|&id| SessionId::from_bytes([id; 16]));
            describe_deletions(&list, &stored.collect())
        };
        assert_eq!(describe(&[4, 5]), "none of them");
        assert_eq!(
            describe(&[1, 3, 5]),
            "2 of them, the last one deleted on 1 January 1970"
        );
    }

    #[test]
    fn a_restore_that_this_installs_own_list_answers_leaves_nothing_to_confirm() {
        let (dir, list) = host(&[1, 2], Some(1));
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        for (replaced, needs) in [(Some(&list), false), (None, true)] {
            ask_after(&site, restored(&list, replaced)).expect("asks");
            assert_eq!(needs_confirmation(&site).expect("reads"), needs);
            assert_eq!(confirm(&site, |_| Ok(())).is_ok(), needs);
        }
    }

    #[test]
    fn a_truncated_question_is_not_permission_to_open_the_stores() {
        let dir = tempdir().expect("a temporary folder");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        fs::write(Question::path(&site), "").expect("truncates");
        assert!(Question::read(&site).is_err());
    }

    #[test]
    fn a_backup_that_names_no_list_is_trusted_only_as_a_snapshot_of_this_install() {
        let (_dir, unknown) = host(&[], None);
        let (_dir, ours) = host(&[1], Some(1));
        let mut restored = restored(&unknown, Some(&ours));
        assert!(!restored.is_covered_by(&ours).expect("reads"));
        restored.is_snapshot = true;
        assert!(restored.is_covered_by(&ours).expect("reads"));
        assert!(!restored.is_covered_by(&unknown).expect("reads"));
    }

    #[test]
    fn a_confirmation_answers_only_a_question_that_was_asked() {
        let dir = tempdir().expect("a temporary folder");
        let site = Site::new(None, Config::default(), dir.path().to_owned());
        files::create_private_dir(&site.run_dir()).expect("creates the run folder");
        let refused = confirm(&site, |_| Ok(())).expect_err("nothing asked");
        assert!(refused.to_string().contains("nothing to confirm"));
        Question {
            restored: None,
            answer: Answer::Open,
        }
        .write(&site)
        .expect("asks");
        confirm(&site, |_| bail!("no")).expect_err("the person declines");
        assert!(needs_confirmation(&site).expect("reads"));
        confirm(&site, |effect| {
            assert!(effect.contains("names no session"), "{effect}");
            Ok(())
        })
        .expect("confirms");
        let answered = Question::read(&site).expect("reads").expect("is kept");
        let list = load(dir.path());
        assert!(answered.accepts(&list));
        delete(&list, 1);
        assert!(
            !answered.accepts(&load(dir.path())),
            "another list, put here since"
        );
        fs::remove_file(dir.path().join(LIST[0])).expect("removes");
        fs::remove_file(dir.path().join(LIST[1])).expect("removes");
        assert!(
            confirm(&site, |_| Ok(())).is_err(),
            "it is answered already"
        );
        forget(&site).expect("forgets");
        assert_eq!(Question::read(&site).expect("reads"), None);
    }
}
