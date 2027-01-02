//! `scry uncounted`: what no total counts, with each record's file, line and reason, as the running
//! server's `GET /api/v0/uncounted` lists it. It changes nothing.

use std::fmt;
use std::fs::File;
use std::io::{BufReader, Read as _};
use std::path::Path;
use std::time::Duration;

use anyhow::Context as _;
use scry_server::{
    SignInKey, UncountedList, UncountedReason, UncountedRecord, UnreadPath, UnreadPathReason,
};

use crate::harnesses::Format;
use crate::loopback::fetch;
use crate::print;
use crate::terminal::{Next, Printable, PrintableJson};

/// Every record scry keeps, the newest first, at most as many as one page of the API holds.
const PATH: &str = "/api/v0/uncounted?from=1970-01-01T00:00:00Z&to=2262-01-01T00:00:00Z&limit=1000";

/// How long the server may take to answer.
const TIMEOUT: Duration = Duration::from_secs(60);

/// Prints what the server on `port` counts in no total. Fails when the server doesn't answer, naming
/// how to start it.
pub(crate) async fn uncounted(port: u16, key: &SignInKey, format: Format) -> anyhow::Result<()> {
    let list = read_all(port, key).await?;
    match format {
        Format::Json => {
            let json = serde_json::to_string(&list)?;
            print(format_args!("{}\n", PrintableJson(&json)))
        }
        Format::Text => print(listing(&list)),
    }
}

async fn read_all(port: u16, key: &SignInKey) -> anyhow::Result<UncountedList> {
    let mut list = page(port, key, PATH).await?;
    while let Some(token) = list.next_page_token.take() {
        let older = page(port, key, &format!("{PATH}&page_token={token}")).await?;
        list.records.extend(older.records);
        list.next_page_token = older.next_page_token;
    }
    Ok(list)
}

async fn page(port: u16, key: &SignInKey, path: &str) -> anyhow::Result<UncountedList> {
    let work = "list of what isn't counted";
    let next = Next::run("", "scry uncounted --help", " shows how to run it");
    let body = fetch(port, path, key, TIMEOUT, work, next).await?;
    serde_json::from_str(&body).context("the server's list doesn't parse")
}

/// What `scry uncounted` prints for `list`: a line of totals, then a line for each path and record.
fn listing(list: &UncountedList) -> impl fmt::Display + '_ {
    fmt::from_fn(move |f| {
        let UncountedList {
            own_reply_count: _,
            next_page_token: _,
            reply_count,
            record_count,
            records,
            paths,
        } = list;
        if *record_count == 0 && paths.is_empty() {
            return writeln!(f, "Everything scry has read is counted.");
        }
        writeln!(
            f,
            "{record_count} records aren't counted, {reply_count} of which may be replies."
        )?;
        for UnreadPath {
            path,
            harness,
            reason,
        } in paths
        {
            writeln!(
                f,
                "{}: {}, {}",
                Printable(path),
                path_reason(*reason),
                Printable(harness)
            )?;
        }
        for record in records {
            write_record(f, record)?;
        }
        let listed = records.len() as u64;
        if *record_count > listed {
            writeln!(f, "{} older records aren't shown.", record_count - listed)?;
        }
        Ok(())
    })
}

fn write_record(f: &mut fmt::Formatter<'_>, record: &UncountedRecord) -> fmt::Result {
    let UncountedRecord {
        id: _,
        at,
        harness,
        session_id,
        record_kind,
        reason,
        may_be_reply: _,
        file,
        line,
        offset,
    } = record;
    match file {
        Some(file) => {
            write!(f, "{}", Printable(file))?;
            let line = line.or_else(|| line_at(Path::new(file), (*offset)?));
            match (line, offset) {
                (Some(line), _) => write!(f, ":{line}")?,
                (None, Some(offset)) => write!(f, " at byte {offset}")?,
                (None, None) => {}
            }
        }
        None => match session_id {
            Some(session) => write!(f, "session {}", Printable(session))?,
            None => f.write_str("no file")?,
        },
    }
    write!(f, ": {}", record_reason(*reason))?;
    if let Some(kind) = record_kind {
        write!(f, " ({})", Printable(kind))?;
    }
    writeln!(
        f,
        ", {}, {}",
        Printable(harness),
        at.format("%Y-%m-%d %H:%M:%S UTC")
    )
}

/// The number of the line of `file` that starts at byte `offset`, for a record from before the agent
/// counted lines; `None` when the file is gone, shorter or compressed, whose offsets count
/// decompressed bytes.
fn line_at(file: &Path, offset: u64) -> Option<u64> {
    if scry_pipeline::is_compressed(file) || !file.is_file() {
        return None;
    }
    let before = BufReader::new(File::open(file).ok()?).take(offset);
    let (mut bytes, mut newlines) = (0, 0);
    for byte in before.bytes() {
        bytes += 1;
        newlines += u64::from(byte.ok()? == b'\n');
    }
    (bytes == offset).then_some(newlines + 1)
}

pub(crate) const fn record_reason(reason: UncountedReason) -> &'static str {
    match reason {
        UncountedReason::Damaged => "damaged",
        UncountedReason::ImplausibleTokens => "token counts its model can't have",
        UncountedReason::UnknownKind => "a kind of line this version doesn't know",
        UncountedReason::TooLarge => "too large to read",
    }
}

pub(crate) const fn path_reason(reason: UnreadPathReason) -> &'static str {
    match reason {
        UnreadPathReason::Unreadable => "can't be opened",
        UnreadPathReason::LinkOutside => "a link out of the agent's folder",
        UnreadPathReason::NameNotUtf8 => "a name that isn't UTF-8",
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::TcpListener;

    use super::*;

    #[tokio::test]
    async fn the_command_follows_the_page_token_and_lists_each_record_once() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("binds");
        let port = listener.local_addr().expect("bound").port();
        let server = tokio::spawn(async move {
            for (id, suffix, next) in [("a", "", Some("10.a")), ("b", "&page_token=10.a", None)] {
                let (mut stream, _) = listener.accept().await.expect("accepts");
                let mut request = [0; 1024];
                let n = stream.read(&mut request).await.expect("reads");
                assert!(request[..n].starts_with(format!("GET {PATH}{suffix} ").as_bytes()));
                let body = json!({
                    "reply_count": 1, "own_reply_count": 1, "record_count": 2,
                    "next_page_token": next, "paths": [], "records": [{
                        "id": id, "at": "2026-01-02T03:04:05Z", "harness": "codex",
                        "session_id": null, "record_kind": null, "reason": "damaged",
                        "may_be_reply": true, "file": null, "line": null, "offset": null,
                    }]
                });
                stream
                    .write_all(format!("HTTP/1.0 200 OK\r\n\r\n{body}").as_bytes())
                    .await
                    .expect("answers");
            }
        });
        let list = read_all(port, &SignInKey::new("synthetic-key"))
            .await
            .expect("reads");
        assert_eq!(
            list.records
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(list.reply_count, 1);
        assert_eq!(list.next_page_token, None);
        server.await.expect("served both pages");
    }

    #[test]
    fn paths_and_kinds_cannot_send_commands_or_extra_lines_to_the_terminal() {
        let list = serde_json::from_value(json!({
            "next_page_token": null, "own_reply_count": 0, "reply_count": 0, "record_count": 1,
            "records": [{
                "id": "1", "at": "2026-01-02T03:04:05Z", "harness": "codex",
                "session_id": null, "record_kind": "bad\rkind", "reason": "unknown_kind",
                "may_be_reply": false, "file": "a\nb", "line": 1, "offset": 0,
            }],
            "paths": [{"path": "x\u{1b}[2J", "harness": "codex", "reason": "unreadable"}]
        }))
        .expect("the API's shape");
        let text = listing(&list).to_string();
        assert_eq!(text.lines().count(), 3);
        assert!(text.contains("a\\nb:1"));
        assert!(text.contains("bad\\rkind"));
        assert!(!text.contains('\u{1b}'));
    }

    #[test]
    fn each_record_names_its_file_its_line_and_why_it_isnt_counted() {
        let folder = tempfile::tempdir().expect("tempdir");
        let file = folder.path().join("s-1.jsonl");
        std::fs::write(&file, "{}\n\n{\"cut\n").expect("writes");
        let file = file.to_str().expect("UTF-8");
        let record = |file: Option<&str>, line: Option<u64>, offset: Option<u64>, reason: &str| {
            json!({
                "id": "0", "at": "2026-01-02T03:04:05Z", "harness": "codex", "session_id": "s-1",
                "record_kind": null, "reason": reason, "may_be_reply": true, "file": file,
                "line": line, "offset": offset,
            })
        };
        let list: UncountedList = serde_json::from_value(json!({
            "next_page_token": null, "own_reply_count": 0, "reply_count": 4,
            "record_count": 6,
            "records": [
                record(Some("/work/a.jsonl"), Some(7), Some(90), "implausible_tokens"),
                // A record from before the agent counted lines: the file still tells.
                record(Some(file), None, Some(4), "damaged"),
                record(Some("/gone.jsonl"), None, Some(4), "too_large"),
                record(None, None, None, "damaged"),
            ],
            "paths": [{ "path": "/work/locked", "harness": "codex", "reason": "unreadable" }],
        }))
        .expect("the API's shape");
        assert_eq!(
            listing(&list).to_string(),
            format!(
                "\
6 records aren't counted, 4 of which may be replies.
/work/locked: can't be opened, codex
/work/a.jsonl:7: token counts its model can't have, codex, 2026-01-02 03:04:05 UTC
{file}:3: damaged, codex, 2026-01-02 03:04:05 UTC
/gone.jsonl at byte 4: too large to read, codex, 2026-01-02 03:04:05 UTC
session s-1: damaged, codex, 2026-01-02 03:04:05 UTC
2 older records aren't shown.
"
            )
        );
        let nothing = UncountedList {
            next_page_token: None,
            own_reply_count: 0,
            reply_count: 0,
            record_count: 0,
            records: Vec::new(),
            paths: Vec::new(),
        };
        assert_eq!(
            listing(&nothing).to_string(),
            "Everything scry has read is counted.\n"
        );
    }
}
