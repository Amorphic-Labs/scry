//! What `scry up` does to the files no store keeps, once scry runs: it deletes what a restore
//! replaced, and takes a deletion on to the copies scry made by itself, its snapshots and the
//! collector's queue file.

use std::convert::Infallible;
use std::time::Duration;

use chrono::{DateTime, TimeDelta, Utc};
use scry_store::server::deleted::NewestPurges;

use crate::backup::{self, BackupName};
use crate::restore;
use crate::secrets::Secrets;
use crate::site::Site;
use crate::up;

/// How often it looks, and how long after the start it first does.
const EVERY: Duration = Duration::from_mins(1);

/// How often it looks while a restore waits for the server's first answer. Until it is seen, a
/// backup is refused and a deletion makes the next start ask about the list again.
const EVERY_IN_RESTORE: Duration = Duration::from_secs(5);

/// How long a snapshot outlives the expiry of sessions it holds, since it is the way back from an
/// upgrade. A session or secret a person deletes takes the older snapshots with it at once.
const SNAPSHOT_OUTLIVES_EXPIRY: TimeDelta = TimeDelta::days(7);

/// How long after a purge ended ClickHouse still holds the parts it rewrote, which a snapshot taken
/// meanwhile links: raw's stay 8 minutes, and the thread that removes them runs every 5 at least.
const OLD_PARTS_GO_WITHIN: TimeDelta = TimeDelta::minutes(15);

/// Looks every [`EVERY`] until dropped. A failure is logged, and the next look tries again. A
/// worktree's stores are the dev stores, whose files are no one install's.
pub(crate) async fn run(site: &Site, secrets: &Secrets) -> Infallible {
    if site.worktree().is_some() {
        std::future::pending::<()>().await;
    }
    // A collector of an earlier start keeps running across a restart, so a purge that ended just
    // before this one counts too.
    let mut compacted_at = now() - TimeDelta::hours(1);
    loop {
        let is_restoring = matches!(restore::is_pending(site), Ok(true));
        tokio::time::sleep(if is_restoring {
            EVERY_IN_RESTORE
        } else {
            EVERY
        })
        .await;
        if let Err(error) = restore::drop_replaced(site, secrets).await {
            tracing::warn!(
                error = %format_args!("{error:#}"),
                "cannot delete what the restore replaced; trying again"
            );
        }
        if let Err(error) = follow_purges(site, secrets, &mut compacted_at).await {
            tracing::warn!(
                error = %format_args!("{error:#}"),
                "cannot take a deletion on to scry's own copies; trying again"
            );
        }
    }
}

/// Deletes each snapshot an ended purge makes stale, and restarts the collector once after a purge
/// a person asked for, which rewrites its queue file without the requests it sent before
/// `compacted_at`.
async fn follow_purges(
    site: &Site,
    secrets: &Secrets,
    compacted_at: &mut DateTime<Utc>,
) -> anyhow::Result<()> {
    let config = up::postgres_config(site, secrets);
    let newest = NewestPurges::read(&config, &site.database()).await?;
    let dir = backup::backups_dir(site);
    if dir.exists() {
        let stale = stale_snapshots(backup::backup_names(&dir)?, newest, now());
        if !stale.is_empty() {
            for name in &stale {
                crate::files::remove_dir_if_exists(&dir.join(name.to_string()))?;
            }
            backup::free_deleted_snapshots(site).await?;
            tracing::info!(
                snapshot_count = stale.len(),
                "deleted the snapshots from before an upgrade that held what was deleted since"
            );
        }
    }
    if newest.asked.is_some_and(|asked| asked > *compacted_at) {
        let restarting = now();
        site.collector()
            .run(&["--profile", "collector", "restart", "collector"], secrets)
            .await?;
        *compacted_at = restarting;
    }
    Ok(())
}

/// The snapshots among `names` taken before the bytes of the newest purge a person asked for had
/// gone, and those older than [`SNAPSHOT_OUTLIVES_EXPIRY`] at `now` taken before the newest one of
/// expiry. A backup a person took is theirs, so it isn't among them.
fn stale_snapshots(
    names: Vec<BackupName>,
    newest: NewestPurges,
    now: DateTime<Utc>,
) -> Vec<BackupName> {
    let NewestPurges { asked, expired } = newest;
    names
        .into_iter()
        .filter(|name| name.is_pre_migration())
        .filter(|name| {
            let taken_at = name.time.and_utc();
            let is_past_expiry = taken_at < now - SNAPSHOT_OUTLIVES_EXPIRY
                && expired.is_some_and(|ended| taken_at < ended);
            is_past_expiry || asked.is_some_and(|ended| taken_at < ended + OLD_PARTS_GO_WITHIN)
        })
        .collect()
}

#[expect(
    clippy::disallowed_methods,
    reason = "a snapshot's age and the collector's restart are by this machine's clock"
)]
fn now() -> DateTime<Utc> {
    Utc::now()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deletion_takes_the_snapshots_from_before_it_and_expiry_only_the_old_ones() {
        let at = |text: &str| -> DateTime<Utc> { text.parse().expect("a valid time") };
        let names = [
            "20261101000000-pre-migration",
            "20261101000000",
            "20261120000000-pre-migration",
        ]
        .map(|name| name.parse::<BackupName>().expect(name));
        let stale = |asked: Option<&str>, expired: Option<&str>| {
            let newest = NewestPurges {
                asked: asked.map(at),
                expired: expired.map(at),
            };
            stale_snapshots(names.to_vec(), newest, at("2026-11-21T00:00:00Z"))
        };
        assert_eq!(stale(None, None), []);
        assert_eq!(stale(Some("2026-10-31T00:00:00Z"), None), []);
        assert_eq!(stale(Some("2026-11-02T00:00:00Z"), None), [names[0]]);
        assert_eq!(
            stale(Some("2026-10-31T23:50:00Z"), None),
            [names[0]],
            "ClickHouse hadn't removed the parts from before the purge yet"
        );
        assert_eq!(
            stale(Some("2026-11-20T00:00:01Z"), None),
            [names[0], names[2]]
        );
        // A day-old snapshot is still the way back from an upgrade.
        assert_eq!(stale(None, Some("2026-11-20T12:00:00Z")), [names[0]]);
    }
}
