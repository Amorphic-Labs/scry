//! `scry fixture`: a copy of one session's files with every text, path and name replaced, shown
//! before it is saved, so a session scry miscounts can become a test or go into a bug report.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader, IsTerminal as _, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, bail, ensure};
use scry_count::price_catalog;
use scry_pipeline::fixture::{
    CountedCall, Replacements, SessionFile, TOKEN_NAMES, counted_calls, files_of,
};
use scry_pipeline::{Harness, JsonlTail, NativeIds, Roots, SurfaceSpec, is_compressed};
use scry_schema::{Owner, SessionId};
use scry_server::SessionRef;

use crate::loopback::FIND_THE_SESSION;
use crate::site::Site;
use crate::terminal::{AtPath as _, Failure, Next, is_confirmed};
use crate::up;

/// Shows `session`'s files with every text, path and name replaced, and saves them in the new
/// folder `folder` once the person at the terminal says so.
pub(crate) fn fixture(site: &Site, session: &SessionRef, folder: &Path) -> anyhow::Result<()> {
    ensure!(
        !folder.exists(),
        Failure::of(
            FolderExistsError {
                path: folder.to_owned(),
            },
            Next::run("name another folder with ", "--folder <folder>", ""),
        )
    );
    let harnesses = up::harnesses_on(site);
    let copies = show(
        &harnesses,
        &up::roots(site)?,
        &session.to_string(),
        &mut io::stdout().lock(),
    )?;
    let stdin = io::stdin();
    ensure!(
        stdin.is_terminal(),
        Failure::new(
            "nothing saved: only a person at a terminal can say so",
            Next::run(
                "run ",
                "scry fixture",
                " in a terminal, which asks before it saves",
            ),
        )
    );
    save_when_told(&copies, folder, stdin.lock(), io::stderr())
}

#[derive(Debug, thiserror::Error)]
#[error("{} is there already", path.display())]
struct FolderExistsError {
    path: PathBuf,
}

#[derive(Debug, thiserror::Error)]
#[error("no harness has a session {session} in its folder")]
struct NoSessionError {
    session: String,
}

#[derive(Debug, thiserror::Error)]
#[error("more than one session's id starts with `{start}`, such as {}", ids.join(", "))]
struct ManySessionsError {
    start: String,
    ids: Vec<String>,
}

/// A harness's file and the session it belongs to.
struct Listed<'a> {
    surface: &'a JsonlTail,
    root: PathBuf,
    path: PathBuf,
    ids: NativeIds,
}

/// Prints the files of `session`, a harness's own id, the one scry shows or the start of either,
/// with its subagents' files, every text, path and name replaced, and returns them.
///
/// Fails when no harness has the session, or when a start fits several.
fn show<'a>(
    harnesses: &'a [Arc<dyn Harness>],
    roots: &Roots,
    session: &str,
    output: &mut impl Write,
) -> anyhow::Result<Vec<SessionFile<'a>>> {
    let Some((harness, files)) = find(harnesses, roots, session)? else {
        let session = session.to_owned();
        bail!(Failure::of(NoSessionError { session }, FIND_THE_SESSION));
    };
    let priced = price_catalog().models().iter();
    let mut replacements =
        Replacements::new(harness, &files, priced.map(|model| model.id().to_owned()));
    let copies: Vec<SessionFile<'_>> = files.iter().map(|file| replacements.file(file)).collect();
    for copy in &copies {
        writeln!(output, "# {}\n{}", copy.path.display(), copy.text)?;
    }
    writeln!(output, "{}", comparison(harness, &files, &copies))?;
    Ok(copies)
}

/// Saves `copies` under `folder` when `input` answers `yes`, and fails on any other answer.
fn save_when_told(
    copies: &[SessionFile<'_>],
    folder: &Path,
    input: impl BufRead,
    prompt: impl Write,
) -> anyhow::Result<()> {
    let question = format_args!(
        "Times and numbers are the session's own. Read the lines above, then type `yes` to save \
         them in {}: ",
        folder.display()
    );
    ensure!(
        is_confirmed(question, input, prompt)?,
        Failure::new(
            "nothing saved: the answer wasn't `yes`",
            Next::run(
                "to save the files, run ",
                "scry fixture",
                " again and type `yes`",
            ),
        )
    );
    save(copies, folder)
}

fn save(copies: &[SessionFile<'_>], folder: &Path) -> anyhow::Result<()> {
    for copy in copies {
        let path = folder.join(&copy.path);
        let parent = path.parent().context("a file has a folder")?;
        std::fs::create_dir_all(parent).at("cannot create", parent)?;
        std::fs::write(&path, &copy.text).at("cannot write", &path)?;
    }
    Ok(())
}

/// What scry counts in the session's `files`, and whether it counts the same in `copies`.
fn comparison(
    harness: &dyn Harness,
    files: &[SessionFile<'_>],
    copies: &[SessionFile<'_>],
) -> String {
    let normalizers = harness.normalizers();
    let count = |files: &[SessionFile<'_>]| {
        let records: Vec<_> = files
            .iter()
            .flat_map(|file| file.records(harness))
            .collect();
        totals(&counted_calls(&normalizers, &records))
    };
    let (session, copy) = (count(files), count(copies));
    if session == copy {
        format!("scry counts {session} in the session, and the same in this copy.")
    } else {
        format!("scry counts {session} in the session, but {copy} in this copy.")
    }
}

/// `calls`' number and each of their token sums.
fn totals(calls: &[CountedCall]) -> String {
    let sums = TOKEN_NAMES.iter().enumerate().map(|(index, name)| {
        let sum: u64 = calls.iter().filter_map(|call| call.tokens[index]).sum();
        format!("{name} {sum}")
    });
    format!(
        "{} replies ({})",
        calls.len(),
        sums.collect::<Vec<_>>().join(", ")
    )
}

/// The most sessions named when the start of an id fits several.
const NAMED_MAX: usize = 4;

/// The harness that has `session`, with the session's files and those of its subagents. A whole id
/// names its session before the start of another's does.
fn find<'a>(
    harnesses: &'a [Arc<dyn Harness>],
    roots: &Roots,
    session: &str,
) -> anyhow::Result<Option<(&'a dyn Harness, Vec<SessionFile<'a>>)>> {
    // The files of each harness up to the one that has the session.
    let mut searched = Vec::new();
    let mut named = None;
    // By the id scry shows, since several files can hold one session.
    let mut starting = BTreeMap::new();
    for (index, harness) in harnesses.iter().enumerate() {
        let harness = harness.as_ref();
        let listed = list(harness, roots);
        for id in listed.iter().filter_map(|file| file.ids.session.as_ref()) {
            let shown = SessionId::derive(Owner::Harness(&harness.def().kind), &[id]).to_string();
            let ids = [id.as_str(), &shown];
            if ids.contains(&session) {
                named = Some((index, id.clone()));
            } else if ids.iter().any(|id| id.starts_with(session)) {
                starting.insert(shown, (index, id.clone()));
            }
        }
        searched.push((harness, listed));
        if named.is_some() {
            break;
        }
    }
    if named.is_none() && starting.len() > 1 {
        let ids: Vec<String> = starting
            .iter()
            .take(NAMED_MAX)
            .map(|(shown, (_, id))| format!("{id} ({shown})"))
            .collect();
        let start = session.to_owned();
        bail!(Failure::of(
            ManySessionsError { start, ids },
            FIND_THE_SESSION
        ));
    }
    let Some((index, id)) = named.or_else(|| starting.into_values().next()) else {
        return Ok(None);
    };
    let (harness, listed) = searched.swap_remove(index);
    let mut wanted = vec![&id];
    // A subagent's file names its parent, which can be a subagent too.
    let mut checked = 0;
    while let Some(&parent) = wanted.get(checked) {
        checked += 1;
        for NativeIds {
            session,
            parent_session,
            ..
        } in listed.iter().map(|file| &file.ids)
        {
            if let Some(child) = session
                && parent_session.as_ref() == Some(parent)
                && !wanted.contains(&child)
            {
                wanted.push(child);
            }
        }
    }
    let files = listed
        .iter()
        .filter(|file| {
            file.ids
                .session
                .as_ref()
                .is_some_and(|id| wanted.contains(&id))
        })
        .map(|file| {
            Ok(SessionFile {
                surface: file.surface,
                path: file.path.clone(),
                text: read(&file.root.join(&file.path))?,
            })
        })
        .collect::<anyhow::Result<_>>()?;
    Ok(Some((harness, files)))
}

/// Every session file `harness` has under `roots`, each with the ids of its first record that
/// names a session. One that can't be read is passed over with a warning, since it says nothing
/// about the session asked for.
fn list<'a>(harness: &'a dyn Harness, roots: &Roots) -> Vec<Listed<'a>> {
    let owner = (&harness.def().kind).into();
    let mut listed = Vec::new();
    for surface in &harness.def().surfaces {
        let SurfaceSpec::JsonlTail(surface) = surface else {
            continue;
        };
        let root = roots.resolve(&owner, &surface.root);
        let paths = files_of(surface, &root, |folder, error| {
            crate::eprint(format_args!("passing over {}: {error}", folder.display()));
        });
        for path in paths {
            match first_ids(harness, surface, &root, &path) {
                Ok(ids) => listed.push(Listed {
                    surface,
                    root: root.clone(),
                    path,
                    ids,
                }),
                Err(error) => crate::eprint(format_args!("passing over a file: {error:#}")),
            }
        }
    }
    listed
}

fn first_ids(
    harness: &dyn Harness,
    surface: &JsonlTail,
    root: &Path,
    path: &Path,
) -> anyhow::Result<NativeIds> {
    let full = root.join(path);
    for line in BufReader::new(open(&full)?).split(b'\n') {
        let line = line.at("cannot read", &full)?;
        let line = SessionFile {
            surface,
            path: path.to_owned(),
            text: line_text(&line),
        };
        let ids = line
            .records(harness)
            .first()
            .map(|record| harness.ids(record));
        if let Some(ids) = ids.filter(|ids| ids.session.is_some()) {
            return Ok(ids);
        }
    }
    Ok(NativeIds::default())
}

/// The lines of the file at `path`. A compressed file that was cut short gives those before the
/// cut, with a warning.
fn read(path: &Path) -> anyhow::Result<String> {
    let mut bytes = Vec::new();
    if let Err(error) = open(path)?.read_to_end(&mut bytes) {
        let read = bytes.len();
        crate::eprint(format_args!(
            "{} can't be read past byte {read}: {error}",
            path.display()
        ));
    }
    Ok(bytes
        .split_inclusive(|byte| *byte == b'\n')
        .map(line_text)
        .collect())
}

/// `line` as text. One that isn't UTF-8 becomes one that isn't JSON, which is how scry counts it.
fn line_text(line: &[u8]) -> String {
    match str::from_utf8(line) {
        Ok(text) => text.to_owned(),
        Err(_) => format!("{{{}", String::from_utf8_lossy(line)),
    }
}

/// The file at `path` to read, decoded when the harness compressed it.
fn open(path: &Path) -> anyhow::Result<Box<dyn Read>> {
    let file = File::open(path).at("cannot open", path)?;
    Ok(if is_compressed(path) {
        Box::new(zstd::Decoder::new(file)?)
    } else {
        Box::new(file)
    })
}

#[cfg(test)]
mod tests {
    use scry_harness_claude_code::ClaudeCode;
    use scry_harness_claude_code::fixture::{Fixture, SESSION_ID};
    use scry_harness_codex::Codex;
    use scry_schema::NativeId;
    use tempfile::{TempDir, tempdir};

    use super::*;

    /// A home folder holding `files`, each a path and its text.
    fn home(files: &[(&str, &str)]) -> (TempDir, Roots) {
        let home = tempdir().expect("a folder");
        for (path, text) in files {
            let path = home.path().join(path);
            std::fs::create_dir_all(path.parent().expect("a folder")).expect("creates");
            std::fs::write(path, text).expect("writes");
        }
        let roots = Roots::new(home.path().to_owned(), |_| None, None);
        (home, roots)
    }

    fn harnesses() -> [Arc<dyn Harness>; 2] {
        [Arc::new(ClaudeCode::default()), Arc::new(Codex::default())]
    }

    fn shown(roots: &Roots, session: &str) -> String {
        let mut output = Vec::new();
        show(&harnesses(), roots, session, &mut output).expect("the session is there");
        String::from_utf8(output).expect("UTF-8")
    }

    #[test]
    fn a_copy_keeps_nothing_a_person_wrote_and_counts_the_same() {
        let (home, roots) = home(&[]);
        let fixture = Fixture::new();
        fixture.write(&home.path().join(".claude")).expect("writes");

        let shown = shown(&roots, SESSION_ID);
        assert_eq!(
            shown.matches("# projects/").count(),
            2,
            "its subagent's file too"
        );
        assert!(
            shown.ends_with("in the session, and the same in this copy.\n"),
            "{shown}"
        );
        // Each string a line holds that reads as text or a path.
        let mut texts = Vec::new();
        for line in fixture.main.lines.iter().chain(&fixture.subagent.lines) {
            collect_texts(&serde_json::from_str(line).expect("JSON"), &mut texts);
        }
        assert!(texts.len() > 50, "{}", texts.len());
        for text in texts {
            let escaped = serde_json::to_string(&text).expect("JSON");
            assert!(!shown.contains(&escaped), "{text}");
        }
    }

    /// The strings of `value` with a space or a slash in them, which no word of a format has.
    fn collect_texts(value: &serde_json::Value, texts: &mut Vec<String>) {
        match value {
            serde_json::Value::String(text)
                if text.contains([' ', '/']) && !text.starts_with("[Request interrupted") =>
            {
                texts.push(text.clone());
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    collect_texts(item, texts);
                }
            }
            serde_json::Value::Object(entries) => {
                for (key, item) in entries {
                    collect_texts(&key.as_str().into(), texts);
                    collect_texts(item, texts);
                }
            }
            _ => {}
        }
    }

    /// A home folder whose one file is the rollout of thread [`THREAD`] with `lines`.
    fn rollout(lines: &[u8]) -> (TempDir, Roots) {
        let (home, roots) = home(&[(ROLLOUT, "")]);
        std::fs::write(home.path().join(ROLLOUT), lines).expect("writes");
        (home, roots)
    }

    const THREAD: &str = "0199a213-81c0-7800-8aa1-bbab2a035a53";
    const ROLLOUT: &str = ".codex/sessions/2026/11/02/rollout-2026-11-02T17-00-00-0199a213-81c0-7800-8aa1-bbab2a035a53.jsonl";

    #[test]
    fn names_in_keys_tools_models_and_arguments_go() {
        let call = r#"{"type":"response_item","payload":{"type":"function_call","name":"mcp__acme__ship","arguments":"{\"cmd\":\"deploy acme\",\"Acme\":7}","call_id":"c-acme"}}"#;
        let output = r#"{"type":"response_item","payload":{"type":"function_call_output","call_id":"c-acme","output":"{\"usage\":{\"AcmeBank\":{\"input_tokens\":12}},\"diskUsage\":{\"acme\":1}}"}}"#;
        let private = r#"{"type":"turn_context","payload":{"model":"gpt-acme-prod"}}"#;
        let public = r#"{"type":"turn_context","payload":{"model":"gpt-6-luna-2026-10-01"}}"#;
        let torn = r#"{"type":"event_msg","payload":{"message":"acme"#;
        let (_home, roots) =
            rollout(format!("{call}\n{output}\n{private}\n{public}\n{torn}").as_bytes());

        let shown = shown(&roots, THREAD);
        let lines: Vec<&str> = shown.lines().take(6).collect();
        assert_eq!(
            lines,
            [
                "# sessions/2026/11/02/rollout-2026-11-02T17-00-00-0199a213-81c0-7000-8000-00000000000a.jsonl",
                r#"{"payload":{"arguments":"{\"cmd\":\"text-2\",\"text-1\":7}","call_id":"text-3","name":"text-4","type":"function_call"},"type":"response_item"}"#,
                r#"{"payload":{"call_id":"text-3","output":"{\"text-6\":{\"text-5\":1},\"usage\":{\"text-7\":{\"input_tokens\":12}}}","type":"function_call_output"},"type":"response_item"}"#,
                r#"{"payload":{"model":"text-8"},"type":"turn_context"}"#,
                r#"{"payload":{"model":"gpt-6-luna-2026-10-01"},"type":"turn_context"}"#,
                "{text-9",
            ]
        );
        assert!(!shown.to_ascii_lowercase().contains("acme"));
    }

    #[test]
    fn an_unknown_field_keeps_its_name_beside_a_calls_tokens_and_what_it_holds_goes() {
        let record = r#"{"type":"token_usage_record","payload":{"response_id":"r-1","model":"gpt-6-luna","novel_tokens":4,"usage":{"input_tokens":5,"other_tokens":6},"per_project":{"acme":7}}}"#;
        let count = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"billed_tokens":8,"last_token_usage":{"input_tokens":9}}}}"#;
        let (_home, roots) = rollout(format!("{record}\n{count}").as_bytes());
        let shown = shown(&roots, THREAD);
        for kept in [
            r#""novel_tokens":4"#,
            r#""other_tokens":6"#,
            r#""billed_tokens":8"#,
            r#""per_project":{"text-"#,
        ] {
            assert!(shown.contains(kept), "{kept}: {shown}");
        }
    }

    #[test]
    fn a_damaged_file_stops_neither_another_session_nor_its_own() {
        let whole = r#"{"type":"event_msg","payload":{"type":"task_started","turn_id":"t-1"}}"#;
        let mut lines = format!("{whole}\n{{\"type\":\"").into_bytes();
        lines.extend(b"\xe9\"}\n");
        lines.extend(whole.as_bytes());
        let (home, roots) = rollout(&lines);
        // Two more sessions' compressed rollouts: one is no archive, the other was cut short.
        let compressed = |digit: &str| {
            let thread = THREAD.replace("0199a213", &format!("0199a21{digit}"));
            let path = home.path().join(ROLLOUT.replace(THREAD, &thread) + ".zst");
            (thread, path)
        };
        std::fs::write(compressed("4").1, "no archive").expect("writes");
        let (cut_thread, cut_path) = compressed("5");
        let long: String = (0..10_000)
            .map(|turn| whole.replace("t-1", &format!("t-{}", turn * 7_919 % 10_007)) + "\n")
            .collect();
        let mut cut = zstd::encode_all(long.as_bytes(), 0).expect("compresses");
        cut.truncate(cut.len() / 2);
        std::fs::write(cut_path, cut).expect("writes");

        let shown = shown(&roots, THREAD);
        let lines: Vec<&str> = shown.lines().take(4).collect();
        let [_, first, damaged, last] = lines[..] else {
            panic!("{shown}");
        };
        assert_eq!(first, last);
        assert!(damaged.starts_with("{text-"), "{damaged}");
        let cut_short = self::shown(&roots, &cut_thread).lines().count();
        assert!((3..10_000).contains(&cut_short), "{cut_short}");
    }

    proptest::proptest! {
        #[test]
        fn any_file_is_copied_line_for_line(text in "(?s).*", value in "(?s).*", name in "[^/]+") {
            for harness in harnesses() {
                let surface = harness.def().surfaces.iter().find_map(|surface| match surface {
                    SurfaceSpec::JsonlTail(surface) => Some(surface),
                    SurfaceSpec::Otlp(_) | SurfaceSpec::Hook(_) => None,
                });
                let surface = surface.expect("a tailed surface");
                let line = serde_json::json!({ "type": value, "usage": { value.clone(): value } });
                let file = SessionFile {
                    surface,
                    path: PathBuf::from(format!("projects/{name}/{name}.jsonl")),
                    text: format!("{line}\n{text}"),
                };
                let files = [file];
                let copy = Replacements::new(&*harness, &files, []).file(&files[0]);
                proptest::prop_assert_eq!(copy.text.lines().count(), files[0].text.lines().count());
            }
        }
    }

    #[test]
    fn the_copy_is_saved_only_after_a_yes() {
        let (home, _roots) = home(&[]);
        let harness = ClaudeCode::default();
        let SurfaceSpec::JsonlTail(surface) = &harness.def().surfaces[0] else {
            panic!("the first surface is the transcripts'");
        };
        let copies = [SessionFile {
            surface,
            path: PathBuf::from("projects/text-1/text-2.jsonl"),
            text: "{}\n".to_owned(),
        }];
        let folder = home.path().join("copy");
        for answer in ["", "no\n", "y\n"] {
            save_when_told(&copies, &folder, answer.as_bytes(), Vec::new())
                .expect_err("only `yes` saves");
            assert!(!folder.exists(), "{answer:?}");
        }
        save_when_told(&copies, &folder, &b"yes\n"[..], Vec::new()).expect("saves");
        let saved = std::fs::read_to_string(folder.join("projects/text-1/text-2.jsonl"));
        assert_eq!(saved.expect("the copy is there"), "{}\n");
    }

    #[test]
    fn a_session_is_found_by_the_id_scry_shows() {
        let native: NativeId = "s-1".parse().expect("an id");
        let owner = ClaudeCode::default().def().kind.clone();
        let id = SessionId::derive(Owner::Harness(&owner), &[&native]).to_string();
        let (_home, roots) = home(&[(
            ".claude/projects/demo/s-1.jsonl",
            r#"{"type":"mode","sessionId":"s-1"}"#,
        )]);
        assert!(shown(&roots, &id).starts_with("# projects/"));
        assert!(show(&harnesses(), &roots, "s-2", &mut Vec::new()).is_err());
    }

    #[test]
    fn a_session_is_found_by_the_start_of_its_id_when_it_fits_no_other() {
        let line = |id: &str| format!(r#"{{"type":"mode","sessionId":"{id}"}}"#);
        let (_home, roots) = home(&[
            (".claude/projects/demo/own-1.jsonl", &line("own-1")),
            (".claude/projects/demo/own-12.jsonl", &line("own-12")),
            (".claude/projects/demo/solo-2.jsonl", &line("solo-2")),
        ]);
        assert_eq!(shown(&roots, "so"), shown(&roots, "solo-2"));
        // The whole id of one session is the start of another's.
        shown(&roots, "own-1");
        shown(&roots, "own-12");
        let error = show(&harnesses(), &roots, "own-", &mut Vec::new())
            .map(drop)
            .expect_err("two fit")
            .to_string();
        for id in ["own-1 (", "own-12 ("] {
            assert!(error.contains(id), "{error}");
        }
    }
}
