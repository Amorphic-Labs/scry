//! Reads site slugs from stdin, one a line, and prints those that belong to none of the worktrees
//! of the repository in the current directory (`just worktree-prune`).

use std::io::{self, BufRead as _};
use std::path::Path;

use scry_store::WorktreeSlug;
use scry_store::test_util::{is_dead_site, list_worktrees};

#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the sites are the output, and a skipped line is said why"
)]
fn main() -> io::Result<()> {
    // Without the list every site would read as dead, so its failure stops the prune.
    let worktrees = list_worktrees(Path::new(".")).map_err(io::Error::other)?;
    for line in io::stdin().lock().lines() {
        let line = line?;
        let Ok(site) = line.parse::<WorktreeSlug>() else {
            eprintln!("skips `{line}`: not a site slug, so no site of scry's");
            continue;
        };
        if is_dead_site(&site, &worktrees) {
            println!("{line}");
        }
    }
    Ok(())
}
