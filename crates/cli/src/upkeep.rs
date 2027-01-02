//! What `scry up` does to the files no store keeps, once scry runs: it deletes what a restore
//! replaced.

use std::convert::Infallible;
use std::time::Duration;

use crate::restore;
use crate::secrets::Secrets;
use crate::site::Site;

/// How often it looks, and how long after the start it first does.
const EVERY: Duration = Duration::from_mins(1);

/// Looks every [`EVERY`] until dropped. A failure is logged, and the next look tries again. A
/// worktree's stores are the dev stores, which take no restore.
pub(crate) async fn run(site: &Site, secrets: &Secrets) -> Infallible {
    if site.worktree().is_some() {
        std::future::pending::<()>().await;
    }
    loop {
        tokio::time::sleep(EVERY).await;
        if let Err(error) = restore::drop_replaced(site, secrets).await {
            tracing::warn!(
                error = %format_args!("{error:#}"),
                "cannot delete what the restore replaced; trying again"
            );
        }
    }
}
