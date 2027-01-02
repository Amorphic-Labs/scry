//! The harness module contract.

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use crate::{HookFact, LiveReader, TurnFold};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use scry_schema::HookId;
use scry_schema::{ExtId, HarnessKind, HarnessVersion, NativeId, Owner, SessionId, StreamName};
use serde::{Deserialize, Deserializer};
use tokio::process::Command;
use tokio::time::timeout;

use crate::{FileContext, Linker, Normalizer, RawRecord, RawSignal, Source, envelope};

/// Everything about one harness: a bundle of its declared surfaces, custom sources,
/// normalizers and linking rules, and what it knows about its own install.
///
/// Most of a new harness is a [`HarnessDef`], `ids` and its normalizers; the agent reads the
/// declared JSONL, OTLP and hook surfaces itself.
///
/// A harness module MUST NOT change the harness's own configuration: `telemetry_plan` only
/// says what to change. Async methods go through `async_trait`: `async fn` in a trait isn't
/// dyn-compatible.
#[async_trait]
pub trait Harness: Send + Sync {
    /// The harness's declared surfaces, binaries and versions.
    fn def(&self) -> &HarnessDef;

    /// Updates a file's context from one line read on `surface`, before the line is sent;
    /// the agent stamps the context on the line and every later one.
    fn file_context(&self, surface: &JsonlTail, line: &[u8], ctx: &mut FileContext);

    /// Completes a provisional line's context from the next line, if one is already in the
    /// file. At the end of a live file the current line must stand on its own.
    fn following_line(&self, _ctx: &FileContext) -> Option<fn(&mut FileContext, &[u8])> {
        None
    }

    /// The session named by a transcript or rollout path.
    fn file_session(&self, _path: &Path) -> Option<NativeId> {
        None
    }
    /// Folds one line in file order, ignoring malformed lines.
    fn follow(&self, _line: &[u8], _fold: &mut TurnFold) {}
    /// The session and evidence named by a capture hook.
    fn hook_fact(
        &self,
        _payload: &[u8],
        _hook_id: &HookId,
        _at: DateTime<Utc>,
    ) -> Option<(NativeId, HookFact)> {
        None
    }
    /// Read-only sources of live session snapshots.
    fn live_readers(&self, _roots: &Roots) -> Vec<Box<dyn LiveReader>> {
        Vec::new()
    }

    /// The native ids a raw record carries.
    fn ids(&self, raw: &RawRecord) -> NativeIds;

    /// The harness's custom surfaces (quota polls, local databases, event-stream taps), one
    /// [`Source`] each, which the agent runs as tasks of their own, reading under `roots`.
    fn sources(&self, roots: &Roots) -> Vec<Box<dyn Source>>;

    /// Records that contribute to the session's call list, including inherited ones.
    fn call_streams(&self) -> &'static [crate::CallStream] {
        &[]
    }

    /// Readers used for storage and replay. Conversation and tool consumers
    /// use their own rows without also mapping the same calls into copies.
    fn storage_normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        crate::calls::with_calls(self.normalizers(), &self.def().kind, self.call_streams())
    }

    /// The holder when this record contributes call evidence. A copied
    /// response can be indexed under the session that requested it.
    fn call_holder(&self, record: &RawRecord) -> Option<SessionId> {
        let stream = self
            .call_streams()
            .iter()
            .find(|s| s.stream == record.stream.as_str())?;
        (stream.read)(&record.readable())
            .ok()?
            .first()
            .map(|line| line.session)
    }

    /// The harness's normalizers.
    fn normalizers(&self) -> Vec<Box<dyn Normalizer>>;

    /// The harness's linking rules.
    fn linkers(&self) -> Vec<Box<dyn Linker>>;

    /// What is installed on `host`: the binary, its version and which recommended settings
    /// are on. Reads only; never fails, reporting what it couldn't find as absent.
    async fn detect(&self, host: &HostContext) -> Detection;

    /// The settings scry recommends for `detection`, as exact lines to add, naming `host`'s scry
    /// binary and agent ports. Shown to the person, never applied.
    fn telemetry_plan(&self, host: &HostContext, detection: &Detection) -> TelemetryPlan;
}

/// A connector: optional context data, owned by its id.
///
/// A bundle of sources, normalizers and linkers, with no surfaces the agent reads itself. Its
/// streams and `event_id` keys use its id as owner, as a harness's use its kind.
pub trait Connector: Send + Sync {
    /// The connector's id (`t3code`).
    fn id(&self) -> &ExtId;

    /// Its sources, which the agent runs as tasks of their own, reading under `roots`.
    fn sources(&self, roots: &Roots) -> Vec<Box<dyn Source>>;

    /// Its normalizers.
    fn normalizers(&self) -> Vec<Box<dyn Normalizer>>;

    /// Its linking rules; the linker loop queues units only from rows it wrote.
    fn linkers(&self) -> Vec<Box<dyn Linker>>;
}

/// A harness's declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessDef {
    /// The harness.
    pub kind: HarnessKind,
    /// Where its data can be read.
    pub surfaces: Box<[SurfaceSpec]>,
    /// The binary names detection looks for on `PATH` (`claude`).
    pub binaries: Box<[Box<str>]>,
    /// The parse rules' version ranges, with the versions scry was tested with.
    pub versions: VersionRanges,
}

/// A harness's version ranges: contiguous, so each version falls in exactly one.
///
/// Versions compare in release order, part by dot-separated part, numerically where both parts
/// are numbers, so `2.1.10` follows `2.1.9`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionRanges {
    /// The oldest range first, then each later one in release order of its first version.
    ranges: Box<[VersionRange]>,
}

impl VersionRanges {
    /// One range that covers every version, with these `unreliable` columns.
    pub fn single(unreliable: Box<[Box<str>]>) -> Self {
        Self {
            ranges: Box::new([VersionRange {
                first: None,
                newest_tested: None,
                unreliable,
            }]),
        }
    }

    /// The range of every version before the first of `later`, with `oldest_unreliable`
    /// columns, then one range from each of `later`'s versions, in any order.
    ///
    /// # Errors
    ///
    /// When two of `later` start at the same version in release order.
    pub fn new(
        oldest_unreliable: Box<[Box<str>]>,
        mut later: Vec<(HarnessVersion, Box<[Box<str>]>)>,
    ) -> Result<Self, DuplicateRangeStartError> {
        later.sort_by(|(a, _), (b, _)| release_order(a, b));
        if let Some(pair) = later
            .windows(2)
            .find(|pair| release_order(&pair[0].0, &pair[1].0).is_eq())
        {
            return Err(DuplicateRangeStartError {
                version: pair[1].0.clone(),
            });
        }
        let oldest = VersionRange {
            first: None,
            newest_tested: None,
            unreliable: oldest_unreliable,
        };
        let later = later.into_iter().map(|(first, unreliable)| VersionRange {
            first: Some(first),
            newest_tested: None,
            unreliable,
        });
        Ok(Self {
            ranges: std::iter::once(oldest).chain(later).collect(),
        })
    }

    /// These ranges with `tested`, the versions scry was tested with; each range
    /// keeps the newest that falls in it.
    #[must_use]
    pub fn tested(mut self, tested: impl IntoIterator<Item = HarnessVersion>) -> Self {
        for version in tested {
            let range = &mut self.ranges[self.position_for(&version)];
            if range.is_untested(&version) {
                range.newest_tested = Some(version);
            }
        }
        self
    }

    /// The one range `version` falls in.
    pub fn range_for(&self, version: &HarnessVersion) -> &VersionRange {
        &self.ranges[self.position_for(version)]
    }

    /// Whether `version` is newer than every version tested on its range, or its range has none
    /// tested: its records are mapped by that range's rules all the same, and counted as
    /// `untested_version`.
    pub fn is_untested(&self, version: &HarnessVersion) -> bool {
        self.range_for(version).is_untested(version)
    }

    /// The index of the one range `version` falls in.
    fn position_for(&self, version: &HarnessVersion) -> usize {
        // Ranges after the oldest are sorted, so the last one starting at or before `version`.
        self.ranges
            .iter()
            .rposition(|range| {
                range
                    .first
                    .as_ref()
                    .is_none_or(|first| release_order(first, version).is_le())
            })
            .expect("the oldest range starts below every version")
    }
}

/// One range of harness versions that share parse and normalize rules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionRange {
    /// The range's first version; `None` for the oldest range, which covers every version
    /// before the next one starts. The range ends where the next one starts.
    pub first: Option<HarnessVersion>,
    /// The newest version of this range scry was tested with; `None` when there is none.
    pub newest_tested: Option<HarnessVersion>,
    /// The columns known to be unreliable on this range, stored as null and counted in
    /// coverage, never filled with a wrong value.
    pub unreliable: Box<[Box<str>]>,
}

impl VersionRange {
    /// Whether `version`, which falls in this range, is newer than its newest tested version, or
    /// the range has none tested.
    fn is_untested(&self, version: &HarnessVersion) -> bool {
        self.newest_tested
            .as_ref()
            .is_none_or(|newest| release_order(version, newest).is_gt())
    }
}

/// Two version ranges start at the same version.
#[derive(Debug, thiserror::Error)]
#[error("two version ranges start at {version}")]
pub struct DuplicateRangeStartError {
    /// The version both start at.
    pub version: HarnessVersion,
}

/// One dot-separated part of a version, which orders numbers before text.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum ReleasePart<'a> {
    Number(u64),
    Text(&'a str),
}

/// `a` against `b` in release order: part by part, a version that is a prefix of another first.
fn release_order(a: &HarnessVersion, b: &HarnessVersion) -> Ordering {
    release_parts(a).cmp(&release_parts(b))
}

/// `version`'s dot-separated parts.
fn release_parts(version: &HarnessVersion) -> Vec<ReleasePart<'_>> {
    version
        .as_str()
        .split('.')
        .map(|part| {
            part.parse()
                .map_or(ReleasePart::Text(part), ReleasePart::Number)
        })
        .collect()
}

/// One place a harness's data can be read that the agent reads itself. A harness reads any
/// other surface through its [`Harness::sources`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceSpec {
    /// JSON lines appended to files under a root.
    JsonlTail(JsonlTail),
    /// OTLP the harness exports to the agent.
    Otlp(OtlpSurface),
    /// Hook payloads `scry hook <kind>` posts to the agent's hook receiver.
    Hook(HookSurface),
}

/// Hook payloads the agent's hook receiver takes for one harness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HookSurface {
    /// The stream its records go on.
    pub stream: StreamName,
}

/// JSON lines appended to files under a root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonlTail {
    /// The stream its records go on.
    pub stream: StreamName,
    /// The folder the files live under.
    pub root: RootSpec,
    /// A glob relative to the root (`projects/*/*.jsonl`): `/`-separated components, each of
    /// which may hold `*`.
    pub pattern: Box<str>,
}

impl JsonlTail {
    /// Whether the file at `relative`, a path under the root, is one of the surface's: it has as
    /// many components as the pattern and each matches the pattern's at its depth, where `*`
    /// matches any run of bytes within one component. The file's name also matches with `.zst`
    /// after it, a compressed copy, as Codex compresses a rollout untouched for a week.
    pub fn matches(&self, relative: &Path) -> bool {
        relative.components().count() == self.file_depth() + 1 && self.matches_leading(relative)
    }

    /// Whether the folder at `relative`, a path under the root, can hold the surface's files:
    /// it has fewer components than the pattern and each matches the pattern's at its depth.
    pub fn can_hold(&self, relative: &Path) -> bool {
        relative.components().count() <= self.file_depth() && self.matches_leading(relative)
    }

    /// How many folders below the root the surface's files are, the root's own files at 0.
    pub fn file_depth(&self) -> usize {
        self.pattern.split('/').count() - 1
    }

    /// Whether `name`, of an entry `depth` folders below the root, matches the pattern's
    /// component there, a file's name with `.zst` after it too. A listing that descends only
    /// into matching folders needs no other check.
    pub fn matches_at(&self, depth: usize, name: &OsStr) -> bool {
        let Some(pattern) = self.pattern.split('/').nth(depth) else {
            return false;
        };
        let pattern = pattern.as_bytes();
        let name = Path::new(name);
        matches_wildcard(pattern, name.as_os_str().as_encoded_bytes())
            || (depth == self.file_depth()
                && is_compressed(name)
                && name
                    .file_stem()
                    .is_some_and(|plain| matches_wildcard(pattern, plain.as_encoded_bytes())))
    }

    /// Whether each of `relative`'s components matches the pattern's at its depth.
    fn matches_leading(&self, relative: &Path) -> bool {
        relative
            .components()
            .enumerate()
            .all(|(depth, component)| match component {
                Component::Normal(name) => self.matches_at(depth, name),
                _ => false,
            })
    }
}

/// Whether the tailed file at `path` holds zstd-compressed JSON lines, by its `.zst` extension.
/// The agent decodes such a file, and its cursor counts decompressed bytes.
pub fn is_compressed(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "zst")
}

/// Whether `name` matches `pattern`, where `*` matches any run of bytes.
fn matches_wildcard(pattern: &[u8], name: &[u8]) -> bool {
    match pattern.split_first() {
        None => name.is_empty(),
        Some((b'*', rest)) => (0..=name.len()).any(|skip| matches_wildcard(rest, &name[skip..])),
        Some((byte, rest)) => name
            .split_first()
            .is_some_and(|(first, name)| first == byte && matches_wildcard(rest, name)),
    }
}

/// OTLP the harness exports to the agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OtlpSurface {
    /// The stream its records go on.
    pub stream: StreamName,
    /// The `service.name` values that identify the harness.
    pub service_names: Box<[Box<str>]>,
}

/// A folder that an environment variable overrides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootSpec {
    /// The variable that names the folder when set (`CLAUDE_CONFIG_DIR`).
    pub env: Box<str>,
    /// The folder otherwise, relative to the home folder.
    pub default: PathBuf,
}

/// Where every harness, connector and custom source finds the folders it reads on this site.
/// Only the binary reads the environment, so it passes the lookup in.
#[derive(Clone, Debug)]
pub struct Roots {
    home: PathBuf,
    env: fn(&str) -> Option<OsString>,
    worktree: Option<PathBuf>,
}

impl Roots {
    /// Roots under `home`, overridden by the variables `env` reads. `worktree` is a worktree
    /// site's `.context/roots/` folder, which replaces every default, so a worktree never
    /// reads the user's real files unless a variable says to.
    pub fn new(
        home: PathBuf,
        env: fn(&str) -> Option<OsString>,
        worktree: Option<PathBuf>,
    ) -> Self {
        Self {
            home,
            env,
            worktree,
        }
    }

    /// The folder `spec` names for `owner` (a harness kind or connector id): its variable's
    /// value when set, else `<worktree>/<owner>` on a worktree site, else `spec.default` under
    /// the home folder.
    pub fn resolve(&self, owner: &ExtId, spec: &RootSpec) -> PathBuf {
        if let Some(path) = (self.env)(&spec.env) {
            return PathBuf::from(path);
        }
        match &self.worktree {
            Some(worktree) => worktree.join(owner.as_str()),
            None => self.home.join(&spec.default),
        }
    }
}

/// Deserializes a duration written as whole seconds, for `deserialize_with`.
///
/// # Errors
///
/// When the value isn't a whole number of seconds.
pub fn seconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    u64::deserialize(deserializer).map(Duration::from_secs)
}

/// Deserializes a duration written as whole milliseconds, for `deserialize_with`.
///
/// # Errors
///
/// When the value isn't a whole number of milliseconds.
pub fn milliseconds<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
    u64::deserialize(deserializer).map(Duration::from_millis)
}

/// Deserializes a token count, for `deserialize_with`: a whole number, which some writers give a
/// fraction of zero (`1000.0`).
///
/// A number that counts nothing, below zero or with a fraction, reads as [`u64::MAX`], which no
/// model's call can hold, so the one check of a count's size leaves it out too.
///
/// # Errors
///
/// When the value isn't a number or null.
pub fn token_count<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<u64>, D::Error> {
    // Every whole number up to here is one an `f64` holds exactly.
    const EXACT: f64 = 9_007_199_254_740_992.0;
    let count = Option::<serde_json::Number>::deserialize(deserializer)?;
    Ok(count.map(|count| {
        count.as_u64().unwrap_or_else(|| {
            let count = count.as_f64().unwrap_or(-1.0);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "checked to be a whole number that u64 holds"
            )]
            if (0.0..EXACT).contains(&count) && count.fract() == 0.0 {
                count as u64
            } else {
                u64::MAX
            }
        })
    }))
}

/// What detection and the telemetry plan may read about the host and this site's scry.
#[derive(Clone, Debug)]
pub struct HostContext {
    /// Where the harness's folders are.
    pub roots: Roots,
    /// The folders of `PATH`, in order.
    pub search_path: Box<[PathBuf]>,
    /// The running scry binary's absolute path, which each hook command names.
    pub scry_binary: PathBuf,
    /// The agent's OTLP/HTTP receiver port on 127.0.0.1, which the exporters name.
    pub otlp_http_port: u16,
    /// The agent's hook receiver port on 127.0.0.1, which `scry hook --port` names.
    pub hook_port: u16,
}

impl HostContext {
    /// The first executable file named one of `names` in `search_path`'s folders, trying each
    /// folder's names in their order before the next folder.
    pub async fn find_binary(&self, names: &[Box<str>]) -> Option<PathBuf> {
        for folder in &self.search_path {
            for name in names {
                let candidate = folder.join(&**name);
                let is_executable = tokio::fs::metadata(&candidate).await.is_ok_and(|metadata| {
                    metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
                });
                if is_executable {
                    return Some(candidate);
                }
            }
        }
        None
    }
}

/// How long a harness's `--version` may take.
const VERSION_TIMEOUT: Duration = Duration::from_secs(5);

/// What `binary --version` prints; `None` when it doesn't run, fails, takes over 5 s or prints
/// something other than UTF-8.
pub async fn version_output(binary: &Path) -> Option<String> {
    let output = Command::new(binary)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = timeout(VERSION_TIMEOUT, output).await.ok()?.ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

/// What a harness's detection found on the host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Detection {
    /// Whether the harness is installed there.
    pub install: Install,
    /// Each recommended setting and whether it is on.
    pub settings: Box<[SettingCheck]>,
}

/// Whether a harness is installed on the host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Install {
    /// No binary of the harness is on `PATH`.
    #[default]
    Absent,
    /// A binary is on `PATH`.
    Found {
        /// The binary.
        binary: PathBuf,
        /// The version it reports; `None` when it didn't run or its output didn't parse.
        version: Option<HarnessVersion>,
    },
}

/// One recommended setting and whether the harness's configuration has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingCheck {
    /// The setting, as the harness names it (`CLAUDE_CODE_ENABLE_TELEMETRY`, `otel.exporter`).
    pub key: Box<str>,
    /// Whether it is set to the recommended value.
    pub is_on: bool,
}

/// The settings scry recommends, as edits a person makes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TelemetryPlan {
    /// Each of the harness's configuration files to change (`~/.claude/settings.json`,
    /// `~/.codex/config.toml`) to the exact text to add, in the file's own format.
    pub edits: BTreeMap<PathBuf, Box<str>>,
}

/// The native ids one record carries; each is set only when the record has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeIds {
    /// The session.
    pub session: Option<NativeId>,
    /// The parent session.
    pub parent_session: Option<NativeId>,
    /// The turn.
    pub turn: Option<NativeId>,
    /// The message.
    pub message: Option<NativeId>,
    /// The model call.
    pub call: Option<NativeId>,
    /// The tool call.
    pub tool_call: Option<NativeId>,
}

/// The session `harness`'s ids place `record` in, read as its normalizers read it
/// ([`RawRecord::readable`]), with the id they derive; `None` when they name none.
pub fn record_session(harness: &dyn Harness, record: &RawRecord) -> Option<SessionId> {
    let native = harness.ids(&record.readable()).session?;
    Some(SessionId::derive(
        Owner::Harness(&harness.def().kind),
        &[&native],
    ))
}

/// The session deleting `record` belongs to: the one its ids name, else the one its file is named
/// after, since a line can hold a session's text and name none, as Claude Code's `summary` does.
pub fn record_text_session(harness: &dyn Harness, record: &RawRecord) -> Option<SessionId> {
    record_session(harness, record).or_else(|| {
        let RawSignal::Log(log) = &record.signal else {
            return None;
        };
        let file = Path::new(log.attributes.get(envelope::FILE)?);
        let native: NativeId = file.file_stem()?.to_str()?.parse().ok()?;
        Some(SessionId::derive(
            Owner::Harness(&harness.def().kind),
            &[&native],
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> HarnessVersion {
        text.parse().expect("a valid version")
    }

    fn columns(names: &[&str]) -> Box<[Box<str>]> {
        names.iter().map(|&name| name.into()).collect()
    }

    #[test]
    fn versions_compare_in_release_order() {
        let cases = [
            ("2.1.9", "2.1.10", Ordering::Less),
            ("2.1.312", "2.1.312", Ordering::Equal),
            ("2.1", "2.1.0", Ordering::Less),
            ("0.165.0", "0.99.9", Ordering::Greater),
            ("2.1.0", "2.1.beta", Ordering::Less),
            ("2.1.alpha", "2.1.beta", Ordering::Less),
            ("10", "9", Ordering::Greater),
        ];
        for (a, b, expected) in cases {
            assert_eq!(release_order(&version(a), &version(b)), expected, "{a} {b}");
        }
    }

    #[test]
    fn each_version_falls_in_the_last_range_starting_at_or_before_it() {
        let ranges = VersionRanges::new(
            columns(&["oldest"]),
            vec![
                (version("2.1.10"), columns(&["ten"])),
                (version("2.1.9"), columns(&["nine"])),
            ],
        )
        .expect("distinct starts");
        let cases = [
            ("0.1", "oldest"),
            ("2.1.8", "oldest"),
            ("2.1.9", "nine"),
            ("2.1.9.5", "nine"),
            ("2.1.10", "ten"),
            ("3", "ten"),
        ];
        for (at, expected) in cases {
            assert_eq!(
                &*ranges.range_for(&version(at)).unreliable,
                &*columns(&[expected]),
                "{at}"
            );
        }
        let single = VersionRanges::single(columns(&["all"]));
        assert_eq!(
            single.range_for(&version("1.0")).first,
            None,
            "one range covers every version"
        );
    }

    #[test]
    fn a_version_is_untested_past_the_newest_tested_on_its_range() {
        let ranges = VersionRanges::new(columns(&[]), vec![(version("2.0"), columns(&[]))])
            .expect("distinct starts")
            .tested([version("2.1.9"), version("2.1.312"), version("1.5")]);
        let cases = [
            ("1.0", false),
            ("1.5", false),
            ("1.9", true),
            ("2.0", false),
            ("2.1.312", false),
            ("2.1.313", true),
            ("3", true),
        ];
        for (at, expected) in cases {
            assert_eq!(ranges.is_untested(&version(at)), expected, "{at}");
        }
        let untested = VersionRanges::single(columns(&[]));
        assert!(
            untested.is_untested(&version("1.0")),
            "a range with none tested"
        );
    }

    #[test]
    fn two_ranges_cannot_start_at_one_version() {
        let error = VersionRanges::new(
            columns(&[]),
            vec![
                (version("2.1.0"), columns(&[])),
                (version("1.0"), columns(&[])),
                (version("2.1.00"), columns(&[])),
            ],
        )
        .expect_err("2.1.0 and 2.1.00 are one version");
        assert!(
            ["2.1.0", "2.1.00"].contains(&error.version.as_str()),
            "{error}"
        );
    }

    fn surface(pattern: &str) -> JsonlTail {
        JsonlTail {
            stream: "test.transcript".parse().expect("a valid stream"),
            root: RootSpec {
                env: "SCRY_TEST_ROOT".into(),
                default: PathBuf::from("transcripts"),
            },
            pattern: pattern.into(),
        }
    }

    #[test]
    fn wildcards_match_within_one_component() {
        assert!(matches_wildcard(b"*.jsonl", b"s-1.jsonl"));
        assert!(matches_wildcard(b"*", b""));
        assert!(matches_wildcard(b"a*b*c", b"aXbYc"));
        assert!(!matches_wildcard(b"*.jsonl", b"s-1.json"));
        assert!(!matches_wildcard(b"s-1", b"s-12"));
    }

    #[test]
    fn a_file_matches_at_the_pattern_depth_and_a_folder_above_it() {
        let rollouts = surface("sessions/*/rollout-*.jsonl");
        let cases = [
            ("sessions/2026/rollout-a.jsonl", true, false),
            ("sessions/2026/rollout-a.jsonl.zst", true, false),
            ("sessions/2026", false, true),
            ("sessions", false, true),
            ("", false, true),
            ("sessions/2026/rollout-a.json", false, false),
            ("sessions/2026/rollout-a.jsonl.gz", false, false),
            ("sessions/2026/rollout-a.zst", false, false),
            ("sessions.zst", false, false),
            ("archive/2026", false, false),
            ("sessions/2026/rollout-a.jsonl/x", false, false),
            ("/sessions/2026/rollout-a.jsonl", false, false),
            ("../sessions/2026", false, false),
        ];
        for (path, is_file, is_folder) in cases {
            let path = Path::new(path);
            assert_eq!(rollouts.matches(path), is_file, "{path:?} as a file");
            assert_eq!(rollouts.can_hold(path), is_folder, "{path:?} as a folder");
        }
    }

    #[test]
    fn only_a_zst_extension_marks_a_compressed_file() {
        assert!(is_compressed(Path::new("a/rollout-1.jsonl.zst")));
        assert!(!is_compressed(Path::new("a/rollout-1.jsonl")));
        assert!(!is_compressed(Path::new("a/zst")));
        assert!(!is_compressed(Path::new("a/rollout-1.zstd")));
    }

    #[tokio::test]
    async fn only_a_binary_that_succeeds_has_version_output() {
        let folder = tempfile::tempdir().expect("tempdir");
        let binary = folder.path().join("harness");
        for (exit_code, expected) in [(0, Some("1.2.3\n".to_owned())), (1, None)] {
            let script = format!("#!/bin/sh\necho 1.2.3\nexit {exit_code}\n");
            std::fs::write(&binary, script).expect("writes");
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755))
                .expect("makes it executable");
            assert_eq!(version_output(&binary).await, expected, "exit {exit_code}");
        }
    }
}
