//! Drops the leftover databases in the dev stores (`plan_sweep`): those tests made for themselves
//! that killed runs left, and the sites' databases of worktrees git no longer lists for the
//! repository in the current directory, and prints each one it dropped. With `--dry-run` it
//! prints each one it would drop and drops nothing. The integration-test recipes run it before
//! their tests, and `just worktree-prune` runs it too. Where git can't list the worktrees, as in a
//! copy of a checkout without its `.git`, it drops nothing, says why and lets the tests run.

use std::error::Error;
use std::iter;
use std::path::Path;
use std::process::ExitCode;

use scry_store::test_util::plan_sweep;

#[expect(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the dropped databases are the output, and a sweep that drops nothing says why"
)]
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_dry_run = match args.as_slice() {
        [] => false,
        [flag] if flag == "--dry-run" => true,
        _ => {
            eprintln!("usage: sweep_leftover_databases [--dry-run]");
            return ExitCode::FAILURE;
        }
    };

    match plan_sweep(Path::new(".")).await {
        Ok(plan) if is_dry_run => {
            for database in plan.databases() {
                println!("would drop the leftover database {database}");
            }
        }
        Ok(plan) => {
            for database in plan.apply().await {
                println!("dropped the leftover database {database}");
            }
        }
        Err(error) => {
            let causes: Vec<String> =
                iter::successors(Some(&error as &(dyn Error + 'static)), |&cause| {
                    cause.source()
                })
                .map(ToString::to_string)
                .collect();
            eprintln!("drops no leftover databases: {}", causes.join(": "));
        }
    }
    ExitCode::SUCCESS
}
