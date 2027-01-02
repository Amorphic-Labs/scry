//! Check scry's count against a separate reading of the same session files.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::ops::AddAssign;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, ensure};
use scry_agent::HistoryFiles;
use scry_known_totals::{CountedCall, CountedFiles, Harness, HistoryFile, Tokens};
use scry_pipeline::{
    CallStream, DeletedSessions, JsonlTail, Listed, Roots, SurfaceSpec, is_compressed,
};
use scry_schema::{EventId, HarnessKind, LlmCallId, NativeId, Owner, SessionId};
use scry_server::{VerificationCall, VerificationPage};
use serde::Serialize;

use crate::report::{agent_name, grouped};
use crate::terminal::{Failure, Next, Printable};
use crate::{Secrets, Site, loopback, report, up};

const SERVER: &str = "scry server";

/// The server counts a line seconds after its agent wrote it, so a file untouched for this long
/// holds nothing it may still be catching up with.
const SETTLED_AFTER: Duration = Duration::from_mins(10);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
struct Counts {
    calls: u64,
    tokens: u64,
    input: u64,
    cache_read: u64,
    cache_write_5m: u64,
    cache_write_1h: u64,
    output: u64,
    reasoning: u64,
    /// The part of the tokens that only an agent's running total holds, in no call.
    unlisted: u64,
}

impl From<Tokens> for Counts {
    fn from(tokens: Tokens) -> Self {
        Self {
            tokens: tokens.prompt() + tokens.output,
            input: tokens.input_uncached,
            cache_read: tokens.cache_read,
            cache_write_5m: tokens.cache_write_5m,
            cache_write_1h: tokens.cache_write_1h,
            output: tokens.output,
            ..Self::default()
        }
    }
}

impl From<&CountedCall> for Counts {
    fn from(call: &CountedCall) -> Self {
        Self {
            calls: 1,
            reasoning: call.reasoning,
            ..call.tokens.into()
        }
    }
}

impl From<&VerificationCall> for Counts {
    fn from(line: &VerificationCall) -> Self {
        let [input, cache_read, short, cache_write_1h, output, other] = line.tokens;
        let tokens = line.tokens.iter().sum();
        Self {
            calls: line.calls,
            tokens,
            input,
            cache_read,
            // The separate reader groups unspecified writes with short-lived ones.
            cache_write_5m: short + other,
            cache_write_1h,
            output,
            reasoning: line.reasoning,
            unlisted: if line.unlisted { tokens } else { 0 },
        }
    }
}

impl AddAssign for Counts {
    fn add_assign(&mut self, other: Self) {
        self.calls += other.calls;
        self.tokens += other.tokens;
        self.input += other.input;
        self.cache_read += other.cache_read;
        self.cache_write_5m += other.cache_write_5m;
        self.cache_write_1h += other.cache_write_1h;
        self.output += other.output;
        self.reasoning += other.reasoning;
        self.unlisted += other.unlisted;
    }
}

#[derive(Debug, Serialize)]
struct Difference {
    file: String,
    line: usize,
    event: EventId,
    scry: Counts,
    separate: Counts,
}

/// Claude Code's own total of one session, beside both counts of the calls it covers.
#[derive(Debug, Serialize)]
struct Reading {
    file: String,
    line: usize,
    start_ms: i64,
    scry: u64,
    separate: u64,
    claude: u64,
}

#[derive(Debug, Default, Serialize)]
struct Comparison {
    /// Which of scry's counts this checks.
    source: &'static str,
    folders: BTreeMap<String, String>,
    scry: Counts,
    separate: Counts,
    differences: Vec<Difference>,
    claude: Vec<Reading>,
    /// What scry counts and no file holds now, such as a call of a session file since removed.
    without_file: Counts,
    /// Files an agent may still be writing.
    files_left_out: Vec<String>,
    unread_paths: Vec<String>,
    excludes_sessions: bool,
}

/// One kind of session file both readers know.
struct Source {
    reader: Arc<dyn scry_pipeline::Harness>,
    harness: Harness,
    surface: JsonlTail,
    stream: CallStream,
}

fn sources() -> Vec<Source> {
    let mut sources = Vec::new();
    for reader in up::harnesses(&crate::AgentConfig::default()) {
        let kind = reader.def().kind.as_str();
        let Some(harness) = Harness::ALL.into_iter().find(|h| h.as_str() == kind) else {
            continue;
        };
        for spec in &reader.def().surfaces {
            let SurfaceSpec::JsonlTail(surface) = spec else {
                continue;
            };
            let mut streams = reader.call_streams().iter();
            if let Some(stream) = streams.find(|s| s.stream == surface.stream.as_str()) {
                sources.push(Source {
                    reader: Arc::clone(&reader),
                    harness,
                    surface: surface.clone(),
                    stream: *stream,
                });
            }
        }
    }
    sources
}

#[derive(Debug, PartialEq, Eq)]
struct File {
    harness: Harness,
    session: Option<SessionId>,
    identity: (u64, u64),
    changed: (i64, i64),
    len: u64,
    modified: SystemTime,
}

type Files = BTreeMap<PathBuf, File>;

impl Source {
    fn kind(&self) -> &HarnessKind {
        &self.reader.def().kind
    }

    fn root(&self, roots: &Roots) -> PathBuf {
        roots.resolve(&self.kind().into(), &self.surface.root)
    }

    /// The files of this kind, without those of a deleted session.
    fn files(
        &self,
        roots: &Roots,
        deleted: &Listed,
        unread: &mut BTreeSet<PathBuf>,
    ) -> Vec<scry_agent::HistoryFile> {
        let root = self.root(roots);
        let Ok(found) = HistoryFiles::read(&root, &self.surface) else {
            unread.insert(root);
            return Vec::new();
        };
        unread.extend(found.unread.into_iter().map(|(path, _)| path));
        let mut files = found.listed;
        files.retain(|file| {
            self.reader.file_session(&file.path).is_none_or(|native| {
                let id = SessionId::derive(Owner::Harness(self.kind()), &[&native]);
                deleted.get(id).is_none()
            })
        });
        files
    }
}

fn list(
    sources: &[Source],
    roots: &Roots,
    deleted: &Listed,
    unread: &mut BTreeSet<PathBuf>,
) -> Files {
    let mut files = Files::new();
    for source in sources {
        for file in source.files(roots, deleted, unread) {
            // One removed since the listing is no longer there to check.
            if let Ok(meta) = fs::metadata(&file.path) {
                let session = source
                    .reader
                    .file_session(&file.path)
                    .map(|name| SessionId::derive(Owner::Harness(source.kind()), &[&name]));
                files.insert(
                    file.path,
                    File {
                        harness: source.harness,
                        session,
                        identity: (meta.dev(), meta.ino()),
                        changed: (meta.ctime(), meta.ctime_nsec()),
                        len: meta.len(),
                        modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                    },
                );
            }
        }
    }
    files
}

/// Where scry's own reader finds the calls of `missing`, which the separate one didn't. By now
/// both counts are complete, so this names a place and changes no figure.
async fn locate(
    sources: &[Source],
    roots: &Roots,
    deleted: &Listed,
    missing: &ScryCalls,
) -> BTreeMap<EventId, (PathBuf, usize)> {
    let mut places = BTreeMap::new();
    if missing.is_empty() {
        return places;
    }
    for source in sources {
        for file in source.files(roots, deleted, &mut BTreeSet::new()) {
            let visit = |line: scry_agent::HistoryLine<'_>| {
                let Some(body) = line.body else { return };
                let raw = source
                    .surface
                    .record(&file.path, body, line.offset, line.context);
                for call in (source.stream.read)(&raw).into_iter().flatten() {
                    if let scry_count::Held::Model(model) = call.holds
                        && missing.contains_key(&model.id.event())
                        && let Ok(number) = usize::try_from(line.number)
                    {
                        places
                            .entry(model.id.event())
                            .or_insert_with(|| (file.path.clone(), number));
                    }
                }
            };
            // A file that fails on the way still placed the calls before.
            let _ = file
                .read(source.reader.as_ref(), &source.surface, None, visit)
                .await;
        }
    }
    places
}

fn kind(harness: Harness) -> HarnessKind {
    match harness {
        Harness::ClaudeCode => HarnessKind::ClaudeCode,
        Harness::Codex => HarnessKind::Codex,
    }
}

fn session(kind: &HarnessKind, name: &str) -> anyhow::Result<SessionId> {
    Ok(SessionId::derive(
        Owner::Harness(kind),
        &[&name.parse().context("invalid session id")?],
    ))
}

// Match the native id only after both programs have separately chosen the winning reply.
fn event(kind: &HarnessKind, call: &CountedCall) -> anyhow::Result<EventId> {
    let owner = Owner::Harness(kind);
    let id = match call.running {
        Some([input, read, write, output, reasoning]) => {
            let name = format!(
                "token_count:{input}/{read}/{write}/{output}/{reasoning}/{}",
                call.id
            );
            LlmCallId::derive(owner, &[&call.session.parse::<NativeId>()?, &name.parse()?])
        }
        None => LlmCallId::derive(owner, &[&call.id.parse()?]),
    };
    Ok(id.into())
}

fn read(path: &Path) -> io::Result<HistoryFile> {
    let bytes = if is_compressed(path) {
        zstd::decode_all(fs::File::open(path)?)?
    } else {
        fs::read(path)?
    };
    Ok(HistoryFile {
        path: path.to_owned(),
        bytes,
    })
}

struct Found {
    session: SessionId,
    path: PathBuf,
    line: usize,
    counts: Counts,
}

/// What the separate reader makes of the files.
#[derive(Default)]
struct Evidence {
    calls: BTreeMap<EventId, Found>,
    /// What each session's running totals hold beyond the calls, with the file of the last one.
    unlisted: BTreeMap<SessionId, (PathBuf, Counts)>,
    sessions: BTreeSet<SessionId>,
    claude: BTreeMap<SessionId, (PathBuf, Reading)>,
    unread: BTreeSet<PathBuf>,
}

impl Evidence {
    fn read(files: &Files, deleted: &Listed) -> anyhow::Result<Self> {
        let mut found = Self::default();
        for harness in Harness::ALL {
            let kind = kind(harness);
            let paths = files.iter().filter(|(_, file)| file.harness == harness);
            let unread = &mut found.unread;
            let inputs = paths.filter_map(|(path, _)| {
                read(path)
                    .inspect_err(|_| {
                        unread.insert(path.clone());
                    })
                    .ok()
            });
            let counted = CountedFiles::excluding(harness, inputs, &|name| {
                !deleted.is_empty()
                    && session(&kind, name).is_ok_and(|id| deleted.get(id).is_some())
            });
            for (name, total) in counted.claude {
                let reading = Reading {
                    file: shown(&total.path),
                    line: total.line,
                    start_ms: total.start_ms,
                    scry: 0,
                    separate: 0,
                    claude: total.tokens.prompt() + total.tokens.output,
                };
                found
                    .claude
                    .insert(session(&kind, &name)?, (total.path, reading));
            }
            for call in counted.calls {
                // Two calls under one hash add up here, so a clash can't hide either.
                let counts = Counts::from(&call);
                let entry = found.calls.entry(event(&kind, &call)?);
                let listed = entry.or_insert(Found {
                    session: session(&kind, &call.session)?,
                    path: call.path,
                    line: call.line,
                    counts: Counts::default(),
                });
                listed.counts += counts;
            }
            for name in counted.sessions {
                found.sessions.insert(session(&kind, &name)?);
            }
            for rise in counted.unlisted {
                let entry = found.unlisted.entry(session(&kind, &rise.session)?);
                let (path, counts) = entry.or_default();
                *path = rise.path;
                let rise = Counts::from(rise.tokens);
                *counts += Counts {
                    unlisted: rise.tokens,
                    ..rise
                };
            }
        }
        Ok(found)
    }
}

fn shown(path: &Path) -> String {
    Printable(&path.to_string_lossy()).to_string()
}

/// scry's own count of one call, however many lines make it up.
#[derive(Default)]
struct ScryCall {
    /// The session it counts for.
    session: Option<SessionId>,
    counts: Counts,
}

type ScryCalls = BTreeMap<EventId, ScryCall>;

/// scry's own count.
#[derive(Default)]
struct Scry {
    calls: ScryCalls,
    /// What each session's running totals hold beyond the calls.
    unlisted: BTreeMap<SessionId, Counts>,
}

impl Scry {
    fn include(&mut self, line: &VerificationCall) {
        if line.unlisted {
            *self.unlisted.entry(line.session).or_default() += line.into();
            return;
        }
        let call = self.calls.entry(line.event).or_default();
        call.session = Some(line.session);
        call.counts += line.into();
    }
}

/// The running server's count, or `None` when no server runs here.
async fn server_count(site: &Site) -> anyhow::Result<Option<Scry>> {
    const PATH: &str = "/api/v0/admin/verify";
    if !site.secrets_path().try_exists()? {
        return Ok(None);
    }
    let key = Secrets::read(&site.secrets_path())?.sign_in_key();
    let mut path = PATH.to_owned();
    let mut scry = Scry::default();
    let mut after = None;
    loop {
        let port = site.config().server.admin_port;
        let wait = Duration::from_secs(60);
        let next = Next::run(
            "restart scry if you just updated it, or check the files with ",
            "scry verify --files",
            "",
        );
        let response = loopback::fetch(port, &path, &key, wait, "count", next.clone()).await;
        if let Err(error) = &response
            && after.is_none()
            && error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::ConnectionRefused)
        {
            return Ok(None);
        }
        let page: VerificationPage = response
            .and_then(|body| Ok(serde_json::from_str(&body)?))
            .context(Failure::new("cannot read the running server's count", next))?;
        ensure!(
            !page.importing,
            Failure::new(
                "scry is still reading your session files",
                Next::run(
                    "run `scry verify` again when it is done, or check the files now with ",
                    "scry verify --files",
                    ""
                )
            )
        );
        for line in &page.lines {
            scry.include(line);
        }
        let Some(next) = page.next else {
            return Ok(Some(scry));
        };
        ensure!(
            Some(next) > after,
            Failure::new(
                "the server repeated a page",
                Next::run("check the files with ", "scry verify --files", "")
            )
        );
        after = Some(next);
        path = format!("{PATH}?table={}&after={next}", page.table);
    }
}

/// The count to check, and whether the running server gave it.
async fn scry_count(
    site: &Site,
    roots: &Roots,
    files_only: bool,
    unread: &mut BTreeSet<PathBuf>,
) -> anyhow::Result<(Scry, bool)> {
    if !files_only && let Some(scry) = server_count(site).await? {
        return Ok((scry, true));
    }
    let excluded = [HarnessKind::Antigravity, HarnessKind::GrokBuild];
    let history = report::History::read(roots, site, &excluded, |_, _| {}).await?;
    unread.extend(history.unread.into_keys());
    let mut scry = Scry::default();
    for session in history.table.sessions() {
        for call in history.table.calls(session) {
            scry.include(&call.into());
        }
    }
    Ok((scry, false))
}

/// The files whose calls the two counts can't be held to.
struct LeftOut {
    unsettled: BTreeSet<PathBuf>,
    expired: BTreeSet<PathBuf>,
    unread: BTreeSet<PathBuf>,
}

impl LeftOut {
    /// Those that changed between `before` and `after`, which one reader may have seen sooner than
    /// the other. Against a running server, also those written after `recent`, which it may not
    /// have counted, and before `cutoff`, which it never read.
    fn new(
        before: &Files,
        after: &Files,
        mut unread: BTreeSet<PathBuf>,
        recent: Option<SystemTime>,
        cutoff: Option<SystemTime>,
    ) -> Self {
        let (mut unsettled, mut expired) = (BTreeSet::new(), BTreeSet::new());
        for path in before.keys().chain(after.keys()) {
            let file = after.get(path);
            let is_before = |time| file.is_some_and(|f| Some(f.modified) < time);
            if file != before.get(path) || recent.is_some() && !is_before(recent) {
                unsettled.insert(path.clone());
            } else if is_before(cutoff) {
                expired.insert(path.clone());
            }
        }
        unread.retain(|path| !unsettled.contains(path));
        Self {
            unsettled,
            expired,
            unread,
        }
    }

    fn has(&self, path: &Path) -> bool {
        [&self.unsettled, &self.expired, &self.unread]
            .iter()
            .any(|paths| paths.contains(path))
    }

    /// Whether `path` or one of its subagents' files is left out. A session's running total covers
    /// their calls too, and Claude Code keeps them in a folder with the session's name.
    fn has_session(&self, path: &Path) -> bool {
        let mut subagents = path.with_extension("");
        if is_compressed(path) {
            subagents.set_extension("");
        }
        let start = (
            std::ops::Bound::Included(subagents.as_path()),
            std::ops::Bound::Unbounded,
        );
        [&self.unsettled, &self.expired, &self.unread]
            .iter()
            .any(|paths| {
                paths.contains(path)
                    || paths
                        .range::<Path, _>(start)
                        .next()
                        .is_some_and(|p| p.starts_with(&subagents))
            })
    }

    // The server can have a reading before any call appears in the file.
    fn partial_sessions(
        &self,
        files: &Files,
        claude: &BTreeMap<SessionId, (PathBuf, Reading)>,
    ) -> BTreeSet<SessionId> {
        let named = files
            .iter()
            .filter_map(|(path, file)| Some((file.session?, path)));
        let totals = claude.iter().map(|(&id, (path, _))| (id, path));
        named
            .chain(totals)
            .filter_map(|(id, path)| self.has_session(path).then_some(id))
            .collect()
    }
}

fn deletions(site: &Site) -> anyhow::Result<Listed> {
    Ok(DeletedSessions::load(site.deleted_sessions_path())?
        .listed()
        .clone())
}

async fn compare(site: &Site, files_only: bool, now: SystemTime) -> anyhow::Result<Comparison> {
    let roots = up::roots(site)?;
    let deleted = deletions(site)?;
    let sources = sources();
    let mut unread = BTreeSet::new();
    let before = list(&sources, &roots, &deleted, &mut unread);
    let (before, found) = tokio::task::spawn_blocking({
        let deleted = deleted.clone();
        move || Evidence::read(&before, &deleted).map(|found| (before, found))
    })
    .await??;
    unread.extend(found.unread);

    let (mut scry, has_server) = scry_count(site, &roots, files_only, &mut unread).await?;

    let after = list(&sources, &roots, &deleted, &mut unread);
    ensure!(
        deleted == deletions(site)?,
        Failure::new(
            "a session was deleted during the check",
            Next::run("run ", "scry verify", " again")
        )
    );
    let expiry = site.config().server.delete_sessions_after_days;
    let left_out = LeftOut::new(
        &before,
        &after,
        unread,
        has_server.then(|| now - SETTLED_AFTER),
        expiry.filter(|_| has_server).map(|days| days.cutoff(now)),
    );

    let mut claude = found.claude;
    let mut partial = left_out.partial_sessions(&before, &claude);
    let folders = sources
        .iter()
        .map(|s| (s.kind().to_string(), shown(&s.root(&roots))));
    let mut result = Comparison {
        source: if has_server { SERVER } else { "scry report" },
        folders: folders.collect(),
        ..Comparison::default()
    };
    for (event, call) in found.calls {
        let counted = scry.calls.remove(&event).unwrap_or_default().counts;
        if left_out.has(&call.path) {
            partial.insert(call.session);
            continue;
        }
        if let Some((_, total)) = claude.get_mut(&call.session) {
            total.scry += counted.tokens;
            total.separate += call.counts.tokens;
        }
        result.add(event, (&call.path, call.line), counted, call.counts);
    }
    for (session, (path, separate)) in found.unlisted {
        let counted = scry.unlisted.remove(&session).unwrap_or_default();
        if partial.contains(&session) || left_out.has_session(&path) {
            partial.insert(session);
            continue;
        }
        if let Some((_, total)) = claude.get_mut(&session) {
            total.scry += counted.tokens;
            total.separate += separate.tokens;
        }
        result.scry += counted;
        result.separate += separate;
    }
    // What is left only scry counts. Nobody can check a deleted session's.
    scry.calls
        .retain(|_, call| call.session.is_none_or(|id| deleted.get(id).is_none()));
    scry.unlisted
        .retain(|id, _| deleted.get(*id).is_none() && !partial.contains(id));
    for (session, counts) in scry.unlisted {
        if found.sessions.contains(&session) {
            if let Some((_, total)) = claude.get_mut(&session) {
                total.scry += counts.tokens;
            }
            result.scry += counts;
        } else {
            result.without_file += counts;
        }
    }
    let places = locate(&sources, &roots, &deleted, &scry.calls).await;
    for (event, call) in scry.calls {
        match places.get(&event) {
            None => result.without_file += call.counts,
            Some((path, _)) if left_out.has(path) => {}
            Some((path, line)) => {
                result.add(event, (path, *line), call.counts, Counts::default());
            }
        }
    }
    result
        .differences
        .sort_by(|a, b| (&a.file, a.line).cmp(&(&b.file, b.line)));
    claude.retain(|id, _| !partial.contains(id));
    result.claude = claude.into_values().map(|(_, reading)| reading).collect();
    result.excludes_sessions = !deleted.is_empty() || !left_out.expired.is_empty();
    result.files_left_out = left_out.unsettled.iter().map(|path| shown(path)).collect();
    result.unread_paths = left_out.unread.iter().map(|path| shown(path)).collect();
    Ok(result)
}

impl Comparison {
    fn add(
        &mut self,
        event: EventId,
        (path, line): (&Path, usize),
        scry: Counts,
        separate: Counts,
    ) {
        self.scry += scry;
        self.separate += separate;
        if scry != separate {
            self.differences.push(Difference {
                file: shown(path),
                line,
                event,
                scry,
                separate,
            });
        }
    }

    /// What a person reads, in the words of `scry report`. Only the list of differences can make
    /// it long, and the answer stands under it.
    fn text(&self) -> String {
        let folders = self.folders.iter();
        let folders = folders.map(|(kind, root)| {
            format!(
                "{} in {}",
                agent_name(kind),
                report::folder(Path::new(root))
            )
        });
        let mut lines = vec![format!(
            "{}, all time",
            folders.collect::<Vec<_>>().join(" and ")
        )];
        let has_calls = self.scry.calls != 0 || self.separate.calls != 0;
        if has_calls || self.has_unlisted() {
            lines.extend(self.table());
            if self.claude.is_empty() {
                lines.push("No Claude Code session has a total of its own to compare.".into());
            }
            if self.has_unlisted() {
                lines.push("Unassigned tokens appear only in running totals.".into());
            }
            if self.claude.iter().any(|r| r.claude < r.separate) {
                lines.push("Older Claude Code versions may omit interrupted replies.".into());
            }
        }

        // What neither agreement nor a difference covers.
        if !self.files_left_out.is_empty() {
            let when = if self.source == SERVER {
                "in the last 10 minutes"
            } else {
                "during the check"
            };
            let files = some(self.files_left_out.len(), "file");
            lines.push(format!("Left out {files} written {when}."));
        }
        if !self.unread_paths.is_empty() {
            let paths = some(self.unread_paths.len(), "path");
            lines.push(format!(
                "Could not read {paths}. Run scry report --uncounted."
            ));
        }
        if self.excludes_sessions {
            lines.push("The check excludes deleted and expired sessions.".into());
        }
        if self.without_file != Counts::default() {
            let Counts { calls, tokens, .. } = self.without_file;
            lines.push(format!(
                "scry also has {} ({}) that no file holds now.",
                some(calls, "call"),
                some(tokens, "token")
            ));
        }

        lines.extend(self.differences.iter().map(Difference::text));
        if self.differences.is_empty() && self.scry.unlisted != self.separate.unlisted {
            let calls = if has_calls {
                "All calls match."
            } else {
                "No calls to check."
            };
            lines.push(format!("{calls} Unassigned tokens differ (exit 0)."));
        } else if !has_calls {
            lines.push("Found no calls to check in these folders.".into());
        } else if self.differences.is_empty() {
            lines.push("scry agrees with a separate count of the same files.".into());
        } else {
            lines.extend([
                format!(
                    "scry and a separate count of the files differ on {}.",
                    some(self.differences.len(), "call")
                ),
                "Report it: https://github.com/Amorphic-Labs/scry/issues".into(),
                "scry fixture <session> saves the session without its text.".into(),
            ]);
        }
        lines.push(String::new());
        lines.join("\n")
    }

    fn has_unlisted(&self) -> bool {
        self.scry.unlisted != 0 || self.separate.unlisted != 0
    }

    fn table(&self) -> Vec<String> {
        let mut rows = vec![
            ["", self.source, "Separate count", "Claude Code"].map(str::to_owned),
            [
                "Calls".into(),
                grouped(self.scry.calls),
                grouped(self.separate.calls),
                "-".into(),
            ],
            [
                "Tokens".into(),
                grouped(self.scry.tokens),
                grouped(self.separate.tokens),
                "-".into(),
            ],
        ];
        if self.has_unlisted() {
            rows.push([
                "  unassigned".into(),
                grouped(self.scry.unlisted),
                grouped(self.separate.unlisted),
                "-".into(),
            ]);
        }
        if !self.claude.is_empty() {
            let sum = |get: fn(&Reading) -> u64| {
                grouped(self.claude.iter().map(get).map(u128::from).sum::<u128>())
            };
            rows.push([
                format!("  in {}", some(self.claude.len(), "session")),
                sum(|r| r.scry),
                sum(|r| r.separate),
                sum(|r| r.claude),
            ]);
        }
        let widths: [usize; 4] = std::array::from_fn(|i| {
            let cells = rows.iter().map(|row| row[i].len());
            cells.max().unwrap_or_default()
        });
        let columns = if self.claude.is_empty() { 3 } else { 4 };
        rows.iter()
            .map(|row| {
                let mut line = format!("{:<1$}", row[0], widths[0]);
                for (cell, width) in row.iter().zip(widths).take(columns).skip(1) {
                    line.extend([format!("  {cell:>width$}")]);
                }
                line
            })
            .collect()
    }
}

/// A count and its unit, `1 call` or `1,234 calls`.
fn some(number: impl ToString + Copy, unit: &str) -> String {
    let number = grouped(number);
    let plural = if number == "1" { "" } else { "s" };
    format!("{number} {unit}{plural}")
}

impl Difference {
    fn text(&self) -> String {
        let (scry, separate) = (self.scry, self.separate);
        let one_call = scry.calls == separate.calls;
        let count = |counts: Counts| {
            let tokens = some(counts.tokens, "token");
            if one_call {
                tokens
            } else {
                format!("{} with {tokens}", some(counts.calls, "call"))
            }
        };
        let mut buckets = vec![
            ("input", scry.input, separate.input),
            ("cache read", scry.cache_read, separate.cache_read),
            (
                "5m cache write",
                scry.cache_write_5m,
                separate.cache_write_5m,
            ),
            (
                "1h cache write",
                scry.cache_write_1h,
                separate.cache_write_1h,
            ),
            ("output", scry.output, separate.output),
            ("reasoning", scry.reasoning, separate.reasoning),
        ];
        buckets.retain(|(_, a, b)| one_call && a != b);
        let buckets: Vec<_> = buckets
            .iter()
            .map(|(name, a, b)| format!("{name} {} and {}", grouped(*a), grouped(*b)))
            .collect();
        let buckets = if buckets.is_empty() {
            String::new()
        } else {
            format!(" ({})", buckets.join(", "))
        };
        format!(
            "{}:{}: scry counts {}, the separate count {}{buckets}",
            self.file,
            self.line,
            count(scry),
            count(separate)
        )
    }
}

/// A difference fails even when another difference cancels it in the total.
pub(crate) async fn run(site: &Site, files: bool, json: bool) -> anyhow::Result<ExitCode> {
    #[expect(
        clippy::disallowed_methods,
        reason = "a file's age is judged at the start of the check"
    )]
    let now = SystemTime::now();
    let comparison = compare(site, files, now).await?;
    if json {
        let body = serde_json::to_string(&comparison)?;
        crate::print(format_args!("{}\n", crate::terminal::PrintableJson(&body)))?;
    } else {
        crate::print(comparison.text())?;
    }
    Ok(if comparison.differences.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(3)
    })
}
