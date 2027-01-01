//! Manual follow-up rate over recent main-session transcripts. Only counts leave the test.

use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;

use chrono::TimeDelta;
use rustix::fs::{CWD, Dir, Mode, OFlags, openat};
use scry_harness_claude_code::ClaudeCode;
use scry_pipeline::{Harness, HookFold, Liveness, StateFacts, TurnFold, session_state};
use scry_schema::{SessionState, TurnStarter};

#[test]
#[ignore = "reads this machine's real transcripts"]
#[expect(clippy::print_stdout, reason = "manual aggregate counts only")]
fn real_transcripts_finished_turns_followed_by_an_automatic_turn() {
    let home = PathBuf::from(std::env::var_os("HOME").expect("home directory"));
    let config =
        std::env::var_os("CLAUDE_CONFIG_DIR").map_or_else(|| home.join(".claude"), PathBuf::from);

    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let folder = flags | OFlags::DIRECTORY;
    let root = openat(CWD, &config, folder, Mode::empty()).expect("config folder");
    let projects = openat(&root, "projects", folder, Mode::empty()).expect("projects folder");
    let days = std::env::var("SCRY_REAL_DAYS")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(1);
    let mut turns = Turns::default();
    #[expect(
        clippy::disallowed_methods,
        reason = "the manual check selects recent files"
    )]
    let now = std::time::SystemTime::now();
    for entry in Dir::read_from(&projects).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        let Ok(project) = openat(&projects, name, folder, Mode::empty()) else {
            continue;
        };
        for log in Dir::read_from(&project).unwrap() {
            let log = log.unwrap();
            if !log.file_name().to_bytes().ends_with(b".jsonl") {
                continue;
            }
            let file = File::from(openat(&project, log.file_name(), flags, Mode::empty()).unwrap());
            let meta = file.metadata().unwrap();
            if meta.is_file()
                && now
                    .duration_since(meta.modified().unwrap())
                    .is_ok_and(|age| age.as_secs() <= u64::from(days) * 86400)
            {
                turns.count(file);
            }
        }
    }
    let Turns { finished, followed } = turns;
    println!(
        "finished {finished}, followed {followed}, share {:.4}",
        f64::from(followed) / f64::from(finished.max(1))
    );
}

#[derive(Default)]
struct Turns {
    finished: u32,
    followed: u32,
}

impl Turns {
    fn count(&mut self, file: File) {
        let harness = ClaudeCode::default();
        let hooks = HookFold::default();
        let mut fold = TurnFold::default();
        let mut last = None;
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            line.clear();
            let mut bounded = reader.by_ref().take(16 * 1024 * 1024);
            bounded
                .read_until(b'\n', &mut line)
                .expect("read transcript");
            if !line.ends_with(b"\n") {
                assert_ne!(bounded.limit(), 0, "transcript line too large");
                break;
            }
            let before = fold.started();
            let end = fold.ending();
            harness.follow(&line, &mut fold);
            if before != fold.started()
                && let Some(previous) = last.take()
                && let Some((at, Some(TurnStarter::Harness))) = fold.started()
                && at >= previous
                && at - previous <= TimeDelta::seconds(60)
            {
                self.followed += 1;
            }
            if fold.ending() != end
                && let Some((at, _)) = fold.ending()
            {
                let facts = StateFacts {
                    file: Some(&fold),
                    file_modified: Some(at),
                    hooks: &hooks,
                    live: Liveness::Unseen,
                    looked_at: None,
                };
                last = if matches!(session_state(&facts, at), SessionState::Finished { .. }) {
                    self.finished += 1;
                    Some(at)
                } else {
                    None
                };
            }
        }
    }
}
