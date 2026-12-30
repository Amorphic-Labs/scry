//! Drops both databases of each site named as an argument, `scry_wt_<slug>` and its `_test`, from
//! the dev stores, with their readers and feature roles, after any running sweep of leftover test
//! databases (`just worktree-prune`).

use scry_store::WorktreeSlug;
use scry_store::test_util::drop_site_databases;

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let sites: Vec<WorktreeSlug> = std::env::args()
        .skip(1)
        .map(|site| site.parse().expect("dead_sites prints only site slugs"))
        .collect();
    drop_site_databases(&sites).await;
}
