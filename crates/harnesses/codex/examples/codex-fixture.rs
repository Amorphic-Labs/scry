//! Writes the Codex fixture: `cargo run -p scry-harness-codex --example codex-fixture -- <codex
//! home> <out>` puts the rollouts under the Codex home folder, and the OTLP/JSON requests
//! (`traces.json`, `logs.json`) and the hook payloads (`hooks.jsonl`, one per line) in `<out>`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use scry_harness_codex::Fixture;

#[expect(clippy::print_stderr, reason = "the example's usage line and errors")]
fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1).map(PathBuf::from);
    let (Some(home), Some(out)) = (args.next(), args.next()) else {
        eprintln!("usage: codex-fixture <codex home> <out>");
        return ExitCode::FAILURE;
    };
    match write(home, &out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("cannot write the fixture: {error}");
            ExitCode::FAILURE
        }
    }
}

fn write(home: PathBuf, out: &Path) -> io::Result<()> {
    let fixture = Fixture::new(home);
    fixture.write_rollouts()?;
    fs::create_dir_all(out)?;
    fs::write(out.join("traces.json"), fixture.traces.to_string())?;
    fs::write(out.join("logs.json"), fixture.logs.to_string())?;
    fs::write(out.join("hooks.jsonl"), fixture.hooks.join("\n") + "\n")?;
    Ok(())
}
