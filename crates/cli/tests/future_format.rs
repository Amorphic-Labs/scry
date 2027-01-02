//! A downgrade must stop before even taking the start locks or clearing the stop mark.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[path = "support/install.rs"]
mod install;
#[path = "support/process.rs"]
#[expect(dead_code, reason = "these tests wait for and kill no process")]
mod process;

use install::Install;

fn contents(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for entry in fs::read_dir(dir).expect("lists the folder") {
        let path = entry.expect("reads the entry").path();
        let bytes = if path.is_dir() {
            files.extend(contents(&path));
            Vec::new()
        } else {
            fs::read(&path).expect("reads the file")
        };
        files.insert(path, bytes);
    }
    files
}

fn refuses(args: &[&str], relative: &str, bytes: &[u8]) {
    let install = Install::new("#!/bin/sh\ntouch \"$HOME/docker-ran\"\nexit 1\n");
    install.write_config("agent.hook_port = 54321\n");
    let state = install.state_dir();
    let spool = state.join("spool/54321");
    fs::create_dir_all(&spool).expect("creates the spool");
    fs::write(state.join("down"), "").expect("marks the stop");
    fs::write(spool.join("first.dropped"), "").expect("writes a marker");
    let path = state.join(relative);
    fs::write(&path, bytes).expect("writes the newer file");
    let before = contents(&state);
    let output = install
        .scry(args)
        .env("HOME", install.home.path())
        .output()
        .expect("runs the command");
    let stderr = String::from_utf8(output.stderr).expect("UTF-8");
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(output.stdout, b"");
    assert!(!install.home.path().join("docker-ran").exists(), "{stderr}");
    assert_eq!(contents(&state), before, "{stderr}");
    let discard = if args.contains(&"--delete-data") && path.starts_with(&spool) {
        format!(
            "\n       To discard pending records, stop the scry service if installed, \
             run `scry down`, move \"{}\" aside and retry `scry down --delete-data`.",
            spool.display()
        )
    } else {
        String::new()
    };
    assert_eq!(
        stderr,
        format!(
            "error: cannot read \"{}\"\n\
             why:   the file uses format 2. This version of scry supports up to format 1.\n\
             next:  use a version of scry that reads format 2{discard}\n",
            path.display()
        )
    );
}

#[test]
fn up_leaves_a_newer_record_and_every_other_file_alone() {
    for name in ["spool/54321/last.record", "spool/54321/.pending.record"] {
        refuses(&["up"], name, b"{\"format\":2,\"new_origin\":true}\n\xff");
    }
}

#[test]
fn up_leaves_a_newer_deletion_after_a_known_entry_alone() {
    refuses(
        &["up"],
        "deleted-sessions.jsonl",
        br#"{"number":1,"change":"taken_back","session_id":"00000000000000000000000000000001","taken_back_at":"2026-01-01T00:00:00Z"}
{"format":2,"number":2,"change":"new_kind"}
"#,
    );
}

#[test]
fn a_newer_first_deletion_stops_startup_and_teardown_before_writes() {
    for args in [&["up"][..], &["down", "--delete-data", "--yes"]] {
        refuses(args, "deleted-sessions.jsonl.new", br#"{"format":2}"#);
    }
}

#[test]
fn even_a_confirmed_teardown_preserves_a_newer_record() {
    refuses(
        &["down", "--delete-data", "--yes"],
        "spool/54321/last.record",
        b"{\"format\":2}\nbody",
    );
}

#[test]
fn a_newer_deletion_stops_a_backup_and_a_restore_before_writes() {
    for args in [&["backup"][..], &["restore", "20261109030836", "--yes"]] {
        refuses(args, "deleted-sessions.jsonl", br#"{"format":2}"#);
    }
}
