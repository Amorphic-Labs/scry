//! The fake harnesses, normalizers, linkers, row builders and live feed reads the unit tests and
//! the store-backed tests share.

use std::collections::BTreeMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::{DateTime, Utc};
use scry_pipeline::{
    Connector, Detection, FileContext, FlagCheck, Harness, HarnessDef, HookSurface, HostContext,
    Install, JsonlTail, KindDeclaration, LinkInput, Linker, MapOutcome, MappedRows, NativeIds,
    Normalizer, OtlpSurface, RawInput, RawLog, RawRecord, RawSignal, Related, RootSpec, Roots,
    RowContext, RuleName, SettingCheck, SetupFlag, SkipRule, SkippedRecord, Source, SourceCtx,
    SourceDescriptor, SourceError, StreamInventory, SurfaceSpec, TelemetryPlan, VersionRanges,
    async_trait,
};
use scry_sanitizer::{SecretMatch, TaggedField};
use scry_schema::{
    CoreRow, CoreTable, EventId, ExtId, HarnessKind, HarnessVersion, Link, LinkerId, LlmCallRow,
    MessageRole, MessageRow, ModelId, NativeId, NormalizerId, Owner, QuotaSampleRow, QuotaSource,
    RawRef, RawTable, RecordKind, Relation, RowHeader, SessionEndRow, SessionEventRow, SessionId,
    SessionRow, StepHeader, StepStatus, StreamName, TenantId, TokenBuckets, TurnId, UnitKind,
};
use scry_store::server::replay::IndexedStream;
use tokio::sync::broadcast;

use crate::live::{LiveEvent, SessionChange};

/// Maps a log body `<n>` to the end of session `n`, `<n>+<bytes>` to the same with a reason of
/// `bytes` letters, `<n>@far` to an end later than ClickHouse can store, `copy:<n>` to the
/// same as `<n>` marked a known copy under a rule, `skip` to nothing by a rule and anything else
/// to unmapped, counting the records it sees. A body of `?` has no kind it can read, so it counts
/// as malformed, and a body of `skip` also shows the `redacted_prompts` setup flag.
pub(crate) struct SessionEnds {
    pub(crate) id: NormalizerId,
    /// The contract version this synthetic normalizer reports.
    pub(crate) version: u32,
    pub(crate) inputs: Vec<RawInput>,
    pub(crate) seen: AtomicUsize,
}

impl SessionEnds {
    /// A normalizer of `stream` in the logs table, which reads and counts every record of it
    /// as one kind, `line`.
    pub(crate) fn new(id: NormalizerId, stream: StreamName) -> Self {
        Self {
            inputs: vec![Self::input(id.clone(), RawTable::Logs, stream)],
            id,
            version: 1,
            seen: AtomicUsize::new(0),
        }
    }

    /// An input of `stream` in `table` whose one kind, `line`, normalizer `id` reads and counts,
    /// flagged by [`SKIP_BODY`]; a record whose body is `?` has no kind.
    pub(crate) fn input(id: NormalizerId, table: RawTable, stream: StreamName) -> RawInput {
        let line: RecordKind = "line".parse().expect("a valid kind");
        let inventory = StreamInventory::new(
            table,
            stream,
            |record| match &record.signal {
                RawSignal::Log(log) if log.body == "?" => None,
                _ => Some("line".parse().expect("a valid kind")),
            },
            id.clone(),
            [(line.clone(), KindDeclaration::read(id, [], Box::new([])))],
        )
        .with_flags([(line, SKIP_BODY)]);
        RawInput {
            inventory: Arc::new(inventory),
        }
    }
}

/// The fixture's setup flag of a record whose body is `skip`.
const SKIP_BODY: FlagCheck = FlagCheck {
    flag: SetupFlag::RedactedPrompts,
    is_flagged: |record| matches!(&record.signal, RawSignal::Log(log) if log.body == "skip"),
};

/// The fixture's rule for a record whose body is `skip`, which carries nothing to write.
const SKIP: SkipRule = SkipRule {
    name: RuleName::new("skip"),
    source: "the test fixture's own rule",
    record: SkippedRecord::NothingToWrite,
};

/// The fixture's rule for a record whose body is `copy:<n>`, a copy of the first such record.
const COPY: SkipRule = SkipRule {
    name: RuleName::new("copy"),
    source: "the test fixture's own rule",
    record: SkippedRecord::Copy,
};

impl Normalizer for SessionEnds {
    fn id(&self) -> &NormalizerId {
        &self.id
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn inputs(&self) -> &[RawInput] {
        &self.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        self.seen.fetch_add(1, Ordering::Relaxed);
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Unmapped;
        };
        if log.body == "skip" {
            return MapOutcome::Skipped(SKIP);
        }
        let (body, copy_rule) = match log.body.strip_prefix("copy:") {
            Some(body) => (body, Some(COPY)),
            None => (log.body.as_str(), None),
        };
        let (body, end_time) = match body.strip_suffix("@far") {
            Some(body) => (body, DateTime::<Utc>::MAX_UTC),
            None => (body, log.timestamp),
        };
        let (n, reason_bytes) = body.split_once('+').unwrap_or((body, "0"));
        let (Ok(n), Ok(reason_bytes)) = (n.parse::<u128>(), reason_bytes.parse::<usize>()) else {
            return MapOutcome::Unmapped;
        };
        let header = record.header(
            EventId::from_bytes(n.to_be_bytes()),
            log.timestamp,
            BTreeMap::new(),
        );
        let rows = MappedRows::from(CoreRow::SessionEnd(Box::new(SessionEndRow {
            header,
            // Each row ends a session of its own, under the row's id.
            session_id: SessionId::from_bytes(n.to_be_bytes()),
            end_time,
            status: StepStatus::Ok,
            reason: (reason_bytes > 0).then(|| "x".repeat(reason_bytes).into()),
        })));
        MapOutcome::Mapped(match copy_rule {
            Some(rule) => rows.copy_of(rule),
            None => rows,
        })
    }
}

/// A session linker, version 1, that reads session and session-end rows plus its `related`
/// rows and links nothing; its batches' `unit_version` shows how many rows it read.
pub(crate) struct SessionLinker {
    pub(crate) id: LinkerId,
    pub(crate) related: Related,
}

impl Linker for SessionLinker {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn unit(&self) -> UnitKind {
        UnitKind::Session
    }

    fn reads(&self) -> &[CoreTable] {
        &[CoreTable::Session, CoreTable::SessionEnd]
    }

    fn related(&self) -> Related {
        self.related
    }

    fn link(&self, _input: &LinkInput<'_>) -> Vec<Link> {
        Vec::new()
    }
}

/// A linker, version 1, of `unit`s over `reads`; it links nothing, so its batches show only when
/// it linked each unit.
pub(crate) struct EmptyBatchLinker {
    pub(crate) id: LinkerId,
    pub(crate) unit: UnitKind,
    pub(crate) reads: &'static [CoreTable],
}

impl EmptyBatchLinker {
    /// A session linker over [`EventsHarness`]'s title events.
    pub(crate) const fn sessions(id: LinkerId) -> Self {
        Self {
            id,
            unit: UnitKind::Session,
            reads: &[CoreTable::SessionEvent],
        }
    }

    /// A turn linker over [`EventsHarness`]'s title events and Codex span rows.
    pub(crate) const fn turns(id: LinkerId) -> Self {
        Self {
            id,
            unit: UnitKind::Turn,
            reads: &[CoreTable::SessionEvent, CoreTable::CodexLlmCallSpan],
        }
    }
}

impl Linker for EmptyBatchLinker {
    fn id(&self) -> &LinkerId {
        &self.id
    }

    fn version(&self) -> u32 {
        1
    }

    fn unit(&self) -> UnitKind {
        self.unit
    }

    fn reads(&self) -> &[CoreTable] {
        self.reads
    }

    fn related(&self) -> Related {
        Related::Nothing
    }

    fn link(&self, _input: &LinkInput<'_>) -> Vec<Link> {
        Vec::new()
    }
}

/// The tenant, harness and time of the rows a test builds; each row is on the harness's
/// `transcript` stream.
pub(crate) struct RowOrigin {
    pub(crate) tenant_id: TenantId,
    pub(crate) harness: HarnessKind,
    pub(crate) ts: DateTime<Utc>,
}

impl RowOrigin {
    /// The header of the row `event_id`.
    pub(crate) fn header(&self, event_id: EventId) -> RowHeader {
        RowHeader {
            tenant_id: self.tenant_id,
            event_id,
            ts: self.ts,
            host: None,
            stream: format!("{}.transcript", self.harness)
                .parse()
                .expect("valid stream"),
            harness_version: None,
            normalizer_version: 1,
            raw_ref: RawRef {
                table: RawTable::Logs,
                block: 1,
                offset: 0,
            },
            attributes: BTreeMap::new(),
        }
    }

    /// The row of session `id`, delegated to by `parent` when it has one.
    pub(crate) fn session(&self, id: SessionId, parent: Option<SessionId>) -> CoreRow {
        CoreRow::Session(Box::new(SessionRow {
            header: self.header(id.into()),
            native_id: "s-1".parse().expect("valid id"),
            harness: self.harness.clone(),
            entrypoint: None,
            cwd: None,
            git_branch: None,
            codex_git_commit: None,
            git_repository_url: None,
            parent_session_id: parent,
            root_session_id: None,
            relation: parent.map(|_| Relation::Delegate),
            spawned_by: None,
            agent_type: None,
        }))
    }

    /// The model call `event_id` of session `session`, started at the origin's time with no end,
    /// on `served_model` when its record names one, with `tokens`.
    pub(crate) fn llm_call(
        &self,
        event_id: EventId,
        session: SessionId,
        served_model: Option<ModelId>,
        tokens: TokenBuckets,
    ) -> CoreRow {
        CoreRow::LlmCall(Box::new(LlmCallRow {
            header: self.header(event_id),
            step: StepHeader {
                session_id: session,
                root_session_id: None,
                turn_id: None,
                parent_event_id: None,
                start_time: self.ts,
                end_time: None,
                status: StepStatus::Ok,
                trace_id: None,
                span_id: None,
            },
            request_id: "req-1".parse().expect("valid id"),
            claude_code_api_request_id: None,
            claude_code_agent_id: None,
            claude_code_agent_name: None,
            source_offset: None,
            requested_model: None,
            served_model,
            reasoning_effort: None,
            tokens,
            output_reasoning: None,
            service_tier: None,
            claude_code_inference_geo: None,
            speed: None,
            requested_speed: None,
        }))
    }

    /// The end of session `id`, at the origin's time, under an `event_id` of its own, as a
    /// harness keys each end report apart from its session.
    pub(crate) fn session_end(&self, id: SessionId) -> CoreRow {
        let session: NativeId = id.to_string().parse().expect("hex is a native id");
        let event_id = EventId::derive_in(
            CoreTable::SessionEnd,
            Owner::Harness(&self.harness),
            &[&session],
        );
        CoreRow::SessionEnd(Box::new(SessionEndRow {
            header: self.header(event_id),
            session_id: id,
            end_time: self.ts,
            status: StepStatus::Ok,
            reason: None,
        }))
    }
}

/// A harness of one log stream, `test-replay.events`, for replay tests. Its normalizer, at
/// `version`, maps a body `<session>:<event>:<value>` to a title event of session `<session>`
/// whose `event_id` comes from (`<session>`, `<event>`) and whose title is `v<version>:<value>`,
/// so a rewritten row shows the version that wrote it; a value `<text>+<bytes>` pads the title
/// with `bytes` letters, and an `<event>` `<turn>.<n>` names the turn [`Self::turn`] derives
/// from (`<session>`, `<turn>`). An `<event>` `end` maps instead to the end of session
/// `<session>`, whose `event_id` comes from (`<session>`, `end`) and whose reason is the title
/// followed by the harness's end note ([`Self::with_end_note`]); an `<event>` `m<offset>` maps to
/// a user message of session `<session>` at that byte offset in its file, whose `event_id` comes
/// from (`<session>`, `<event>`). Its ids name `<session>`. A body
/// `-:<event>:<value>` names no session: it maps to a quota sample with no session whose
/// account is `v<version>:<value>`. From version 2 a value starting `gone` maps to nothing, as a
/// fix that stops writing a row does. Its one linker is [`EmptyBatchLinker::sessions`].
pub(crate) struct EventsHarness {
    def: HarnessDef,
    version: u32,
    end_note: &'static str,
    /// The version of its second normalizer ([`Self::with_notes`]), if it has one.
    notes: Option<u32>,
}

impl EventsHarness {
    /// The harness, its normalizer at `version`.
    pub(crate) fn new(version: u32) -> Self {
        Self {
            def: HarnessDef {
                kind: Self::kind(),
                surfaces: Box::new([]),
                binaries: Box::new([]),
                versions: VersionRanges::single(Box::new([])),
            },
            version,
            end_note: "",
            notes: None,
        }
    }

    /// The harness with a second normalizer of its stream, `test-replay.notes`, at `version`. A
    /// record whose `<event>` starts `note` is then of kind `note`, every other one of kind
    /// `line`. From version 2 the notes normalizer reads and counts `note` records, mapping them
    /// as the events normalizer maps its own; before that no normalizer declares the kind, so
    /// the events normalizer, which owns the stream, counts them as unmapped. A bump of the
    /// notes normalizer alone moves the kind's counting, as Claude Code's `tools.transcript` 6
    /// did for two transcript kinds.
    pub(crate) const fn with_notes(mut self, version: u32) -> Self {
        self.notes = Some(version);
        self
    }

    /// The harness with `note` after the title in its ends' reasons, so a test can tell apart the
    /// ends of two runs at one version.
    pub(crate) fn with_end_note(mut self, note: &'static str) -> Self {
        self.end_note = note;
        self
    }

    /// The harness's kind.
    pub(crate) fn kind() -> HarnessKind {
        "test-replay".parse().expect("a valid harness kind")
    }

    /// The harness's one stream.
    pub(crate) fn stream() -> StreamName {
        "test-replay.events".parse().expect("a valid stream")
    }

    /// The harness's one stream, read from the logs table.
    pub(crate) fn indexed_stream() -> IndexedStream {
        IndexedStream {
            harness: Self::kind(),
            table: RawTable::Logs,
            stream: Self::stream(),
        }
    }

    /// The id its normalizer derives for native session `native`.
    pub(crate) fn session(native: &str) -> SessionId {
        let native: NativeId = native.parse().expect("a valid id");
        SessionId::derive(Owner::Harness(&Self::kind()), &[&native])
    }

    /// The id its normalizer derives for turn `turn` of native session `session`.
    pub(crate) fn turn(session: &str, turn: &str) -> TurnId {
        let session: NativeId = session.parse().expect("a valid id");
        let turn: NativeId = turn.parse().expect("a valid id");
        TurnId::derive(Owner::Harness(&Self::kind()), &[&session, &turn])
    }
}

/// A body's `<session>`, `None` for `-`, its `<event>` and its `<value>`.
fn event_parts(body: &str) -> Option<(Option<NativeId>, NativeId, &str)> {
    let mut parts = body.splitn(3, ':');
    let session = match parts.next()? {
        "-" => None,
        session => Some(session.parse().ok()?),
    };
    let event = parts.next()?.parse().ok()?;
    Some((session, event, parts.next()?))
}

#[async_trait]
impl Harness for EventsHarness {
    fn def(&self) -> &HarnessDef {
        &self.def
    }

    fn file_context(&self, _surface: &JsonlTail, _line: &[u8], _ctx: &mut FileContext) {}

    fn ids(&self, raw: &RawRecord) -> NativeIds {
        let RawSignal::Log(log) = &raw.signal else {
            return NativeIds::default();
        };
        NativeIds {
            session: event_parts(&log.body).and_then(|(session, _, _)| session),
            ..NativeIds::default()
        }
    }

    fn sources(&self, _roots: &Roots) -> Vec<Box<dyn Source>> {
        Vec::new()
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        let id: NormalizerId = "test-replay.events".parse().expect("a valid id");
        let normalizer = |id, input, version| -> Box<dyn Normalizer> {
            Box::new(SessionEvents {
                inputs: vec![input],
                id,
                kind: self.def.kind.clone(),
                version,
                end_note: self.end_note,
                title_kind: "title",
                session: None,
            })
        };
        let Some(notes_version) = self.notes else {
            let input = SessionEnds::input(id.clone(), RawTable::Logs, Self::stream());
            return vec![normalizer(id, input, self.version)];
        };
        let notes: NormalizerId = "test-replay.notes".parse().expect("a valid id");
        let line: RecordKind = "line".parse().expect("a valid kind");
        let note: RecordKind = "note".parse().expect("a valid kind");
        let mut kinds = vec![(line, KindDeclaration::read(id.clone(), [], Box::new([])))];
        if notes_version >= 2 {
            kinds.push((note, KindDeclaration::read(notes.clone(), [], Box::new([]))));
        }
        let inventory = Arc::new(StreamInventory::new(
            RawTable::Logs,
            Self::stream(),
            note_or_line,
            id.clone(),
            kinds,
        ));
        let input = || RawInput {
            inventory: Arc::clone(&inventory),
        };
        vec![
            normalizer(id, input(), self.version),
            normalizer(notes, input(), notes_version),
        ]
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        vec![Box::new(EmptyBatchLinker::sessions(
            "test-replay.events".parse().expect("a valid id"),
        ))]
    }

    async fn detect(&self, _host: &HostContext) -> Detection {
        Detection::default()
    }

    fn telemetry_plan(&self, _host: &HostContext, _detection: &Detection) -> TelemetryPlan {
        TelemetryPlan::default()
    }
}

/// A connector whose one normalizer, at `version`, maps its stream's bodies as
/// [`EventsHarness`]'s does: a record of a session to a row of that session, as T3 Code's rows
/// name sessions, though a replay places no connector record in a session.
pub(crate) struct EventsConnector {
    id: ExtId,
    version: u32,
    session: Option<SessionId>,
}

impl EventsConnector {
    /// The connector, its normalizer at `version`.
    pub(crate) fn new(version: u32) -> Self {
        Self {
            id: Self::ext_id(),
            version,
            session: None,
        }
    }

    /// Maps its session-named rows to `session`, as a changed association would.
    pub(crate) fn in_session(mut self, session: SessionId) -> Self {
        self.session = Some(session);
        self
    }

    /// The connector's id.
    pub(crate) fn ext_id() -> ExtId {
        "test-connector".parse().expect("a valid id")
    }

    /// The connector's one stream.
    pub(crate) fn stream() -> StreamName {
        "test-connector.events".parse().expect("a valid stream")
    }
}

impl Connector for EventsConnector {
    fn id(&self) -> &ExtId {
        &self.id
    }

    fn sources(&self, _roots: &Roots) -> Vec<Box<dyn Source>> {
        Vec::new()
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        let id: NormalizerId = "test-connector.events".parse().expect("a valid id");
        vec![Box::new(SessionEvents {
            inputs: vec![SessionEnds::input(
                id.clone(),
                RawTable::Logs,
                Self::stream(),
            )],
            id,
            kind: self.id.as_str().parse().expect("a valid kind"),
            version: self.version,
            end_note: "",
            title_kind: "custom-title",
            session: self.session,
        })]
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        vec![
            Box::new(EmptyBatchLinker::sessions(
                "test-connector.sessions".parse().expect("a valid id"),
            )),
            Box::new(EmptyBatchLinker::turns(
                "test-connector.turns".parse().expect("a valid id"),
            )),
        ]
    }
}

/// The kind of an [`EventsHarness`] record with notes: `note` when its `<event>` starts `note`,
/// else `line`; `None` for a body it can't read.
fn note_or_line(record: &RawRecord) -> Option<RecordKind> {
    let RawSignal::Log(log) = &record.signal else {
        return None;
    };
    let (_, event, _) = event_parts(&log.body)?;
    let kind = if event.as_str().starts_with("note") {
        "note"
    } else {
        "line"
    };
    kind.parse().ok()
}

/// The title of `value` at `version`, `v<version>:<value>`, padded for a `<text>+<bytes>` value.
fn title(version: u32, value: &str) -> String {
    match value.split_once('+') {
        Some((text, bytes)) => {
            let bytes = bytes.parse().unwrap_or(0);
            format!("v{version}:{text}{}", "x".repeat(bytes))
        }
        None => format!("v{version}:{value}"),
    }
}

/// The rule from version 2 on for a record whose value starts `gone`.
const GONE: SkipRule = SkipRule {
    name: RuleName::new("gone"),
    source: "the test fixture's own rule",
    record: SkippedRecord::NothingToWrite,
};

/// [`EventsHarness`]'s normalizer.
struct SessionEvents {
    id: NormalizerId,
    inputs: Vec<RawInput>,
    kind: HarnessKind,
    version: u32,
    end_note: &'static str,
    title_kind: &'static str,
    session: Option<SessionId>,
}

impl Normalizer for SessionEvents {
    fn id(&self) -> &NormalizerId {
        &self.id
    }

    fn version(&self) -> u32 {
        self.version
    }

    fn inputs(&self) -> &[RawInput] {
        &self.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Unmapped;
        };
        let Some((session, event, value)) = event_parts(&log.body) else {
            return MapOutcome::Unmapped;
        };
        if self.version >= 2 && value.starts_with("gone") {
            return MapOutcome::Skipped(GONE);
        }
        let owner = Owner::Harness(&self.kind);
        let Some(session) = session else {
            let header = record.header(
                EventId::derive_in(CoreTable::QuotaSample, owner, &[&event]),
                log.timestamp,
                BTreeMap::new(),
            );
            return MapOutcome::Mapped(MappedRows::from(CoreRow::QuotaSample(Box::new(
                self.quota_sample(header, value, log.timestamp),
            ))));
        };
        let session_id = self
            .session
            .unwrap_or_else(|| EventsHarness::session(session.as_str()));
        if let Some(offset) = event
            .as_str()
            .strip_prefix('m')
            .and_then(|offset| offset.parse().ok())
        {
            let header = record.header(
                EventId::derive_in(CoreTable::Message, owner, &[&session, &event]),
                log.timestamp,
                BTreeMap::new(),
            );
            return MapOutcome::Mapped(MappedRows::from(CoreRow::Message(Box::new(MessageRow {
                header,
                session_id,
                turn_id: None,
                native_id: event,
                parent_event_id: None,
                role: MessageRole::User,
                is_injected: None,
                claude_code_is_sidechain: None,
                claude_code_is_api_error: None,
                claude_code_agent_id: None,
                source_offset: Some(offset),
                llm_call_id: None,
                withheld: None,
            }))));
        }
        if event.as_str() == "end" {
            let header = record.header(
                EventId::derive_in(CoreTable::SessionEnd, owner, &[&session, &event]),
                log.timestamp,
                BTreeMap::new(),
            );
            return MapOutcome::Mapped(MappedRows::from(CoreRow::SessionEnd(Box::new(
                SessionEndRow {
                    header,
                    session_id,
                    end_time: log.timestamp,
                    status: StepStatus::Ok,
                    reason: Some((title(self.version, value) + self.end_note).into()),
                },
            ))));
        }
        let header = record.header(
            EventId::derive_in(CoreTable::SessionEvent, owner, &[&session, &event]),
            log.timestamp,
            BTreeMap::new(),
        );
        let turn_id = event
            .as_str()
            .split_once('.')
            .map(|(turn, _)| EventsHarness::turn(session.as_str(), turn));
        MapOutcome::Mapped(MappedRows::from(CoreRow::SessionEvent(Box::new(
            SessionEventRow {
                header,
                session_id,
                turn_id,
                kind: self.title_kind.parse().expect("a valid kind"),
                title: Some(title(self.version, value).into()),
            },
        ))))
    }
}

impl SessionEvents {
    /// The quota sample a body that names no session maps to: account `v<version>:<value>`.
    fn quota_sample(
        &self,
        header: RowHeader,
        value: &str,
        fetched_at: DateTime<Utc>,
    ) -> QuotaSampleRow {
        QuotaSampleRow {
            header,
            harness: self.kind.clone(),
            session_id: None,
            account: Some(format!("v{}:{value}", self.version).into()),
            window: "five_hour".parse().expect("a valid window"),
            window_minutes: None,
            used_basis_points: None,
            resets_at: None,
            fetched_at,
            source: QuotaSource::UsageRequest,
            claude_code_extra_usage_used_cents: None,
            claude_code_extra_usage_is_enabled: None,
            claude_code_extra_usage_disabled_reason: None,
            claude_code_extra_usage_is_spend_limit_reached: None,
            claude_code_extra_usage_is_user_disabled: None,
            claude_code_extra_usage_monthly_limit_cents: None,
            claude_code_extra_usage_currency: None,
            codex_is_ordinary_usage_allowed: None,
            codex_has_credits: None,
            codex_plan_type: None,
        }
    }
}

/// The `scry.secret.*` attribute, as a (key, value) pair, that tags a match of `rule` over
/// `span` of `field`, as the agent tags a record's first match.
pub(crate) fn secret_tag(
    rule: &str,
    span: Range<usize>,
    field: TaggedField<'_>,
) -> (String, String) {
    SecretMatch {
        rule: rule.into(),
        span,
    }
    .to_attribute(field, 0)
}

/// A `synthetic.transcript` log record of tenant `tenant` (its UUID's number) at `offset` in
/// raw block 1, read at `timestamp`, with `body` and `attributes`.
pub(crate) fn transcript_record(
    offset: u64,
    tenant: u128,
    timestamp: DateTime<Utc>,
    body: &str,
    attributes: &[(&str, &str)],
) -> RawRecord {
    RawRecord {
        block: 1,
        offset,
        tenant_id: TenantId::from_uuid(uuid::Uuid::from_u128(tenant)),
        stream: "synthetic.transcript".parse().expect("valid stream"),
        resource: BTreeMap::new(),
        host: None,
        harness_version: None,
        signal: RawSignal::Log(RawLog {
            timestamp,
            event_name: String::new(),
            body: body.to_owned(),
            attributes: attributes
                .iter()
                .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
                .collect(),
            trace_id: None,
            span_id: None,
        }),
    }
}

/// A harness installed at `version`, or at a version it couldn't read, tested up to 2.0.0,
/// with telemetry on and hooks off; its plan turns each setting that is off on. It reads a
/// transcript twice, over OTLP and JSONL, and polls a quota.
pub(crate) struct Installed {
    def: HarnessDef,
    version: Option<HarnessVersion>,
}

impl Installed {
    pub(crate) fn new(at: Option<&str>) -> Self {
        Self {
            def: HarnessDef {
                kind: "test-installed".parse().expect("a valid kind"),
                surfaces: Box::new([
                    SurfaceSpec::Otlp(OtlpSurface {
                        stream: Self::stream("test-installed.transcript"),
                        service_names: Box::new([]),
                    }),
                    SurfaceSpec::JsonlTail(JsonlTail {
                        stream: Self::stream("test-installed.transcript"),
                        root: RootSpec {
                            env: "SCRY_TEST_DIR".into(),
                            default: PathBuf::from(".test"),
                        },
                        pattern: "*.jsonl".into(),
                    }),
                    SurfaceSpec::Hook(HookSurface {
                        stream: Self::stream("test-installed.hooks"),
                    }),
                ]),
                binaries: Box::new(["test-installed".into()]),
                versions: VersionRanges::single(Box::new([])).tested([Self::version("2.0.0")]),
            },
            version: at.map(Self::version),
        }
    }

    fn stream(name: &str) -> StreamName {
        name.parse().expect("a valid stream")
    }

    fn version(text: &str) -> HarnessVersion {
        text.parse().expect("a valid version")
    }
}

#[async_trait]
impl Harness for Installed {
    fn def(&self) -> &HarnessDef {
        &self.def
    }

    fn file_context(&self, _surface: &JsonlTail, _line: &[u8], _ctx: &mut FileContext) {}

    fn ids(&self, _raw: &RawRecord) -> NativeIds {
        NativeIds::default()
    }

    fn sources(&self, _roots: &Roots) -> Vec<Box<dyn Source>> {
        vec![Box::new(QuotaPoll(SourceDescriptor {
            streams: Box::new([Self::stream("test-installed.quota")]),
        }))]
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        Vec::new()
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        Vec::new()
    }

    async fn detect(&self, _host: &HostContext) -> Detection {
        Detection {
            install: Install::Found {
                binary: PathBuf::from("/opt/test/bin/test-installed"),
                version: self.version.clone(),
            },
            settings: Box::new([
                SettingCheck {
                    key: "telemetry".into(),
                    is_on: true,
                },
                SettingCheck {
                    key: "hooks".into(),
                    is_on: false,
                },
            ]),
        }
    }

    fn telemetry_plan(&self, _host: &HostContext, detection: &Detection) -> TelemetryPlan {
        let lines: Vec<String> = detection
            .settings
            .iter()
            .filter(|check| !check.is_on)
            .map(|check| format!("{} = true", check.key))
            .collect();
        TelemetryPlan {
            edits: [(
                PathBuf::from("/opt/test/config.toml"),
                lines.join("\n").into(),
            )]
            .into(),
        }
    }
}

/// A custom source that emits on its descriptor's streams.
struct QuotaPoll(SourceDescriptor);

#[async_trait]
impl Source for QuotaPoll {
    fn descriptor(&self) -> &SourceDescriptor {
        &self.0
    }

    async fn run(&self, _ctx: SourceCtx) -> Result<(), SourceError> {
        Ok(())
    }
}

/// The session changes `events` holds now, in the order sent, leaving it empty. A normalize
/// pass's progress beside them is skipped; an alert or a resync fails the test.
pub(crate) fn session_changes(events: &mut broadcast::Receiver<LiveEvent>) -> Vec<SessionChange> {
    std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            LiveEvent::SessionChanged(change) => Some(change),
            LiveEvent::NormalizerProgress(_) | LiveEvent::StateChanged { .. } | LiveEvent::Tick => {
                None
            }
            LiveEvent::Alert { .. } | LiveEvent::Resync => {
                panic!("only session changes and progress: {event:?}")
            }
        })
        .collect()
}
