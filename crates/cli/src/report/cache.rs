//! A file's observations survive between reports. Ownership, prices and time zones never do.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::Context as _;
use chrono::{DateTime, Utc};
use scry_agent::{
    AgentConfig, HistoryFile, HistoryFiles, HistoryLine, HistoryPosition, HistoryRead,
};
use scry_count::{CallLine, CallList, CallTable, Held, LineOrigin, PriceBook, count};
use scry_pipeline::{
    CallStream, DeletedSessions, Harness, JsonlTail, Listed, MapOutcome, Normalizer, RawRecord,
    Roots, RowContext, SurfaceSpec, UnreadPathReason, billing_id,
};
use scry_schema::{
    CoreRow, EventId, HarnessKind, NativeId, Owner, SessionId, UncountedReason, UsageSource,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::task::JoinSet;

use crate::terminal::{AtPath as _, Failure, Next};
use crate::{files, up};

/// Only metadata used to label an owning session.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Place {
    pub native: Option<NativeId>,
    pub project: Option<String>,
    pub subagent: bool,
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    launcher: Option<EventId>,
    // Recovered from the saved evidence, so changing time zone needs no rescan.
    #[serde(skip)]
    pub started: Option<DateTime<Utc>>,
}

// A file usually repeats one session id thousands of times. Store it once and
// keep the same nanoseconds as the counter, without parsing a date per line.
// The file's own id repeats as often, so only the offset stays with the line.
#[derive(Debug, Serialize, Deserialize)]
struct Reading(
    #[serde(with = "chrono::serde::ts_nanoseconds")] DateTime<Utc>,
    Option<u64>,
    Held,
);

/// One session's readings in a file. A call's [`scry_count::ModelCallLine::position`] is taken apart
/// to be saved and put together again to be counted.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Readings {
    file: Option<EventId>,
    lines: Vec<Reading>,
}

impl Readings {
    fn push(&mut self, at: DateTime<Utc>, mut holds: Held) {
        let position = match &mut holds {
            Held::Model(call) => call.position.take(),
            _ => None,
        };
        self.file = self.file.or(position.map(|(file, _)| file));
        let offset = position.map(|(_, offset)| offset);
        self.lines.push(Reading(at, offset, holds));
    }

    fn calls(self, session: SessionId) -> impl Iterator<Item = CallLine> {
        self.lines
            .into_iter()
            .map(move |Reading(at, offset, mut holds)| {
                if let Held::Model(call) = &mut holds {
                    call.position = self.file.zip(offset);
                }
                CallLine { session, at, holds }
            })
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Skipped {
    pub line: u64,
    pub reason: UncountedReason,
    pub at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Evidence {
    lines: BTreeMap<SessionId, Readings>,
    skipped: Vec<Skipped>,
    places: BTreeMap<SessionId, Place>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    requested: BTreeMap<EventId, String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Saved {
    version: u32,
    reader: u32,
    position: HistoryPosition,
    evidence: Evidence,
}

const VERSION: u32 = 4;

fn safe_name(name: &str) -> bool {
    static POLICY: OnceLock<scry_sanitizer::Policy> = OnceLock::new();
    name.len() <= 255
        && POLICY
            .get_or_init(scry_sanitizer::Policy::local)
            .scan(name.as_bytes())
            .is_empty()
}

pub(super) fn label(name: &str) -> bool {
    billing_id(name) && safe_name(name)
}

impl Saved {
    fn load(path: &Path, reader: u32) -> Option<Self> {
        let metadata = fs::symlink_metadata(path).ok()?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
            return None;
        }
        // Even a syntactically valid digit change can alter a bill.
        let bytes = fs::read(path).ok()?;
        let (checksum, body) = bytes.split_at_checked(32)?;
        if checksum != &Sha256::digest(body)[..] {
            return None;
        }
        let saved: Self = serde_json::from_slice(body).ok()?;
        (saved.version == VERSION && saved.reader == reader).then_some(saved)
    }

    fn save(&self, path: &Path) -> anyhow::Result<()> {
        // A malformed id or version can contain prose. Count this file in memory only.
        let context = &self.position.context;
        if !context.harness_version().is_none_or(|v| label(v.as_str()))
            || !context.iter().all(|(_, text)| safe_context(text))
            || !self
                .evidence
                .lines
                .values()
                .flat_map(|readings| &readings.lines)
                .all(safe_labels)
        {
            return files::remove_file_if_exists(path);
        }
        let body = serde_json::to_vec(self)?;
        let next = path.with_extension("new");
        files::remove_file_if_exists(&next)?;
        let mut file = File::options()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&next)?;
        file.write_all(&Sha256::digest(&body))?;
        file.write_all(&body)?;
        fs::rename(next, path)?;
        Ok(())
    }
}

fn safe_context(text: &str) -> bool {
    if text.is_empty() || label(text) {
        return true;
    }
    // A Codex running total carries its time and model, if known, after five
    // slash-separated counts.
    let mut fields = text.split(' ');
    let counts = fields.next().unwrap_or_default();
    counts.split('/').count() == 5
        && counts.split('/').all(|n| n.parse::<u64>().is_ok())
        && fields
            .next()
            .is_some_and(|at| at.parse::<chrono::DateTime<chrono::Utc>>().is_ok())
        && fields
            .next()
            .is_some_and(|model| model.is_empty() || label(model))
        && fields.next().is_none()
}

fn safe_labels(line: &Reading) -> bool {
    let Held::Model(call) = &line.2 else {
        return true;
    };
    call.model.as_ref().is_none_or(|id| label(id.as_str()))
        && call
            .service_tier
            .as_ref()
            .is_none_or(|id| label(id.as_str()))
        && call.region.as_ref().is_none_or(|id| label(id.as_str()))
        && call
            .parts
            .iter()
            .all(|(model, _)| model.as_ref().is_none_or(|id| label(id.as_str())))
}

impl Evidence {
    fn visit(
        &mut self,
        file: &HistoryFile,
        harness: &dyn Harness,
        surface: &JsonlTail,
        stream: CallStream,
        line: &HistoryLine<'_>,
    ) {
        let raw = surface.record(
            &file.path,
            line.body.unwrap_or_default(),
            line.offset,
            line.context,
        );
        let skipped = |reason| Skipped {
            line: line.number,
            reason,
            at: raw.uncounted_time(),
        };
        let Some(body) = line.body else {
            self.skipped.push(skipped(UncountedReason::TooLarge));
            return;
        };
        if harness.def().kind == HarnessKind::ClaudeCode
            && (body.contains("\"subagent_type\"")
                || body.contains("\"toolUseResult\"")
                    && (body.contains("\"agentId\"") || body.contains("\"resumedAgentId\"")))
        {
            self.spawned(harness, &raw);
        }
        match (stream.read)(&raw) {
            Err(reason) => self.skipped.push(skipped(reason)),
            Ok(lines) => {
                for call in lines {
                    let place = self.places.entry(call.session).or_default();
                    if place.native.is_none() {
                        let holder = |id: &NativeId| {
                            label(id.as_str())
                                && !id.as_str().contains('/')
                                && SessionId::derive(Owner::Harness(&harness.def().kind), &[id])
                                    == call.session
                        };
                        // A copied reply can name its requester. In that case the
                        // harness may still identify the holder by the file name.
                        place.native = harness
                            .file_session(&file.path)
                            .filter(holder)
                            .or_else(|| harness.ids(&raw).session.filter(holder));
                    }
                    if let Held::LaunchedBy(id) = call.holds {
                        place.launcher = Some(id);
                    }
                    // The first record can be a queue entry with no working folder.
                    if place.project.is_none()
                        && (body.contains("\"cwd\"")
                            || body.contains("\"agentId\"")
                            || body.contains("\"session_meta\""))
                    {
                        place.merge(Place::read(body));
                    }
                    self.lines
                        .entry(call.session)
                        .or_default()
                        .push(call.at, call.holds);
                }
            }
        }
    }

    // Claude Code records the child's type in its parent's tool result. The
    // conversation reader also recognises resumes and typed Agent/Task requests.
    fn spawned(&mut self, harness: &dyn Harness, raw: &RawRecord) {
        static TOOLS: OnceLock<Box<dyn Normalizer>> = OnceLock::new();
        let tools = TOOLS.get_or_init(|| {
            harness
                .normalizers()
                .into_iter()
                .find(|n| n.id().as_str() == "claude-code.tools.transcript")
                .expect("Claude Code's transcript tool reader")
        });
        let MapOutcome::Mapped(rows) = tools.map(RowContext::new(raw, tools.version())) else {
            return;
        };
        for row in rows.as_slice() {
            match row {
                CoreRow::ToolCall(call) => {
                    if let Some(role) = &call.requested_agent_type
                        && label(role.as_str())
                    {
                        self.requested
                            .insert(call.header.event_id, role.to_string());
                    }
                }
                CoreRow::ToolCallEnd(end) => {
                    if let Some(id) = end.spawned_session_id {
                        let place = self.places.entry(id).or_default();
                        place.subagent = true;
                        place.launcher = Some(end.header.event_id);
                        place.role = end
                            .spawned_agent_type
                            .as_ref()
                            .filter(|r| label(r.as_str()))
                            .map(ToString::to_string);
                    }
                }
                _ => {}
            }
        }
    }

    async fn read(
        file: &HistoryFile,
        harness: &dyn Harness,
        surface: &JsonlTail,
        stream: CallStream,
        cache: &Path,
        deleted: &Listed,
    ) -> anyhow::Result<Option<Self>> {
        let previous = Saved::load(cache, stream.version);
        let mut added = Self::default();
        let position = previous.as_ref().map(|saved| &saved.position);
        let read = file
            .read(harness, surface, position, |line| {
                added.visit(file, harness, surface, stream, &line);
            })
            .await;
        let (position, mut evidence) = match read {
            Err(_) => return Ok(None),
            Ok(HistoryRead::Unchanged) => {
                let mut saved = previous.expect("only an existing list can be unchanged");
                saved.evidence.forget(deleted, cache)?;
                return Ok(Some(saved.evidence));
            }
            Ok(HistoryRead::Replaced(position)) => (position, added),
            Ok(HistoryRead::Appended(position)) => {
                let mut all = previous.expect("only an existing list can grow").evidence;
                for (id, added) in added.lines {
                    let readings = all.lines.entry(id).or_default();
                    readings.file = readings.file.or(added.file);
                    readings.lines.extend(added.lines);
                }
                all.skipped.extend(added.skipped);
                all.requested.extend(added.requested);
                for (id, place) in added.places {
                    all.places.entry(id).or_default().merge(place);
                }
                (position, all)
            }
        };
        if evidence.forget(deleted, cache)? {
            return Ok(Some(evidence));
        }
        let saved = Saved {
            version: VERSION,
            reader: stream.version,
            position,
            evidence,
        };
        saved.save(cache).at("cannot save", cache)?;
        Ok(Some(saved.evidence))
    }

    // Never save a mixed file's cursor or launch metadata after removing a
    // holder. A later take-back must read its original records again.
    fn forget(&mut self, deleted: &Listed, cache: &Path) -> anyhow::Result<bool> {
        if deleted.is_empty() || !self.places.keys().any(|id| deleted.get(*id).is_some()) {
            return Ok(false);
        }
        files::remove_file_if_exists(cache)?;
        self.lines.retain(|id, _| deleted.get(*id).is_none());
        self.places.retain(|id, _| deleted.get(*id).is_none());
        self.requested.clear();
        Ok(true)
    }
}

impl Place {
    fn merge(&mut self, other: Self) {
        if self.native.is_none() {
            self.native = other.native;
        }
        if self.role.is_none() {
            self.role = other.role;
        }
        if self.project.is_none() {
            self.project = other.project;
        }
        self.subagent |= other.subagent;
        self.launcher = self.launcher.or(other.launcher);
    }

    fn read(body: &str) -> Self {
        #[derive(Deserialize)]
        struct Metadata {
            cwd: Option<String>,
            #[serde(rename = "agentId")]
            agent: Option<String>,
            #[serde(rename = "isSidechain")]
            sidechain: Option<bool>,
            #[serde(rename = "agentType")]
            agent_type: Option<String>,
            payload: Option<Payload>,
        }
        #[derive(Deserialize, Default)]
        struct Payload {
            cwd: Option<String>,
            git: Option<Git>,
            source: Option<serde_json::Value>,
            parent_thread_id: Option<String>,
            #[serde(alias = "agent_type")]
            agent_role: Option<String>,
        }
        #[derive(Deserialize)]
        struct Git {
            repository_url: Option<String>,
        }
        let Ok(meta) = serde_json::from_str::<Metadata>(body) else {
            return Self::default();
        };
        let payload = meta.payload.unwrap_or_default();
        let repository = payload.git.and_then(|g| g.repository_url).and_then(|url| {
            let address = url.split(['?', '#']).next()?.trim_end_matches('/');
            let (prefix, name) = address.rsplit_once('/')?;
            if prefix.ends_with('/') || name.contains(['@', ':']) {
                return None;
            }
            let name = name.strip_suffix(".git").unwrap_or(name);
            label(name).then(|| name.to_ascii_lowercase())
        });
        let project = repository.or_else(|| {
            let cwd = meta.cwd.or(payload.cwd)?;
            let name = Path::new(&cwd).file_name()?.to_str()?;
            // A path component can be prose, a credential or terminal input.
            (name
                .chars()
                .all(|ch| ch.is_alphanumeric() || "._-+".contains(ch))
                && safe_name(name))
            .then(|| name.to_owned())
        });
        let source = payload
            .source
            .as_ref()
            .and_then(|source| source.get("subagent"));
        let role = payload
            .agent_role
            .or_else(|| {
                source?
                    .pointer("/thread_spawn/agent_role")?
                    .as_str()
                    .map(str::to_owned)
            })
            .or(meta.agent_type)
            .filter(|s| label(s));
        let subagent = meta.agent.is_some() && meta.sidechain != Some(false)
            || payload.parent_thread_id.is_some()
            || source.is_some();
        Self {
            project,
            subagent,
            role,
            ..Self::default()
        }
    }
}

/// The counted files and the gaps a report must disclose.
#[derive(Debug, Default)]
pub(crate) struct History {
    pub table: CallTable,
    pub has_files: bool,
    pub has_deletions: bool,
    requested: BTreeMap<EventId, String>,
    pub(super) places: BTreeMap<SessionId, (HarnessKind, Place)>,
    pub unread: BTreeMap<PathBuf, UnreadPathReason>,
    pub(super) skipped: BTreeMap<PathBuf, Vec<Skipped>>,
    pub without_tokens: BTreeSet<HarnessKind>,
}

fn prepare_folder(folder: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        !folder.is_symlink(),
        Failure::new(
            "the report folder must not be a link",
            Next::run("move the link aside, then run ", "scry report", " again")
        )
    );
    files::create_private_dir(folder)
}

impl History {
    pub(crate) async fn read(
        roots: &Roots,
        site: &crate::Site,
        exclude: &[HarnessKind],
        announce: fn(&str, &Path),
    ) -> anyhow::Result<Self> {
        let journal = site.deleted_sessions_path();
        let folder = DeletedSessions::report_dir(&journal);
        files::create_private_dir(&site.run_dir())?;
        let lock = File::open(site.run_dir())?;
        lock.lock().context("cannot lock the report folder")?;
        // A journal this version can't read stops the report before it creates anything in there.
        let deleted = DeletedSessions::load(journal)?.listed().clone();
        prepare_folder(&folder)?;
        let mut history = Self {
            has_deletions: !deleted.is_empty(),
            ..Self::default()
        };
        let mut lists = Vec::new();
        let mut active = BTreeSet::new();
        for harness in up::harnesses(&AgentConfig::default()) {
            let kind = &harness.def().kind;
            if exclude.contains(kind) {
                continue;
            }
            let mut announced = BTreeSet::new();
            for spec in &harness.def().surfaces {
                let SurfaceSpec::JsonlTail(surface) = spec else {
                    continue;
                };
                let Some(&stream) = harness
                    .call_streams()
                    .iter()
                    .find(|s| s.stream == surface.stream.as_str())
                else {
                    continue;
                };
                let root = roots.resolve(&kind.into(), &surface.root);
                if announced.insert(root.clone()) {
                    announce(kind.as_str(), &root);
                }
                let Ok(files) = HistoryFiles::read(&root, surface) else {
                    history.unread.insert(root, UnreadPathReason::Unreadable);
                    continue;
                };
                history.unread.extend(files.unread);
                // Decode two lists concurrently, keeping at most two files' read
                // buffers. Finish both writes under the lock even if one fails.
                history.has_files |= !files.listed.is_empty();
                let mut files = files.listed.into_iter().peekable();
                while files.peek().is_some() {
                    let mut pair = JoinSet::new();
                    for file in files.by_ref().take(2) {
                        if !deleted.is_empty()
                            && let Some(native) = harness.file_session(&file.path)
                            && deleted
                                .get(SessionId::derive(Owner::Harness(kind), &[&native]))
                                .is_some()
                        {
                            continue;
                        }
                        let deleted = deleted.clone();
                        let harness = Arc::clone(&harness);
                        let surface = surface.clone();
                        let key = Sha256::new()
                            .chain_update(stream.stream)
                            .chain_update([0])
                            .chain_update(file.path.as_os_str().as_encoded_bytes())
                            .finalize();
                        let cache = folder.join(files::hex(&key)).with_extension("calls");
                        pair.spawn(async move {
                            let read = Evidence::read(
                                &file,
                                harness.as_ref(),
                                &surface,
                                stream,
                                &cache,
                                &deleted,
                            )
                            .await;
                            (file.path, cache, read)
                        });
                    }
                    let mut done = pair.join_all().await;
                    done.sort_by(|a, b| a.0.cmp(&b.0));
                    for (path, cache, read) in done {
                        let Some(evidence) = read? else {
                            history.unread.insert(path, UnreadPathReason::Unreadable);
                            continue;
                        };
                        active.insert(cache);
                        history.include(kind, path, evidence, &mut lists)?;
                    }
                }
            }
        }
        // Only a full scan knows which files disappeared.
        if exclude.is_empty() {
            DeletedSessions::retain_report_lists(&folder, |path| active.contains(path))?;
        }
        drop(lock);
        history.resolve_roles();
        history.table = count(&lists, PriceBook::built_in());
        Ok(history)
    }

    fn resolve_roles(&mut self) {
        for (_, place) in self.places.values_mut() {
            if place.role.is_none()
                && let Some(id) = place.launcher
            {
                place.role = self.requested.get(&id).cloned();
            }
        }
    }

    fn include(
        &mut self,
        kind: &HarnessKind,
        path: PathBuf,
        evidence: Evidence,
        lists: &mut Vec<Arc<CallList>>,
    ) -> anyhow::Result<()> {
        if !evidence.skipped.is_empty() {
            self.skipped.insert(path, evidence.skipped);
        }
        self.requested.extend(evidence.requested);
        if kind == &HarnessKind::GrokBuild {
            self.without_tokens.insert(kind.clone());
        }
        for (id, place) in evidence.places {
            let (_, previous) = self
                .places
                .entry(id)
                .or_insert_with(|| (kind.clone(), Place::default()));
            previous.merge(place);
        }
        for (session, readings) in evidence.lines {
            let place = &mut self.places.get_mut(&session).expect("a place per holder").1;
            // Copied history can be much older than the session that copied it.
            // A running total starts at zero when its program does, which can be a day before
            // the first prompt.
            for Reading(at, _, holds) in &readings.lines {
                if matches!(holds, Held::Own | Held::CopiesEnd)
                    || matches!(holds, Held::Model(call) if call.origin == LineOrigin::Own
                        && call.source != UsageSource::Unlisted)
                {
                    place.started = Some(place.started.map_or(*at, |start| start.min(*at)));
                }
            }
            let mut list = CallList::new(session);
            list.join(readings.calls(session))?;
            lists.push(Arc::new(list));
        }
        Ok(())
    }
}
