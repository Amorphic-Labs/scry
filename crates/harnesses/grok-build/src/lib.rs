//! Grok Build: the CLI's persisted ACP conversation, external OTLP log events
//! and the local SDK's run ledger. Only OTLP reports individual model requests.

mod calls;
mod otel;
mod rows;
mod sdk;
#[cfg(test)]
mod tests;
mod updates;

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

use chrono::{DateTime, TimeDelta, Utc};
use scry_pipeline::{
    Detection, Field, FileContext, Harness, HarnessDef, HostContext, Install, JsonlTail,
    KindDeclaration, Linker, MapOutcome, MappedRows, NativeIds, Normalizer, OtlpSurface, RawInput,
    RawLog, RawRecord, RawSignal, RootSpec, Roots, RowContext, RuleName, SkipRule, SkippedRecord,
    Source, StreamInventory, SurfaceSpec, TelemetryPlan, VersionRanges, async_trait,
    version_output,
};
use scry_schema::{
    CoreRow, Entrypoint, HarnessKind, HarnessVersion, HostPath, NativeId, NormalizerId, Owner,
    RawTable, RecordKind, SessionId, SessionRow, StreamName, TurnId,
};

const OWNER: Owner<'static> = Owner::Harness(&HarnessKind::GrokBuild);
const UPDATES: &str = "grok-build.updates";
const OTEL: &str = "grok-build.otel";
const SDK: &str = "grok-build.sdk";

fn session_id(session: &NativeId) -> SessionId {
    SessionId::derive(OWNER, &[session])
}

fn turn_id(session: &NativeId, turn: &NativeId) -> TurnId {
    TurnId::derive(OWNER, &[session, turn])
}

fn start_time(end: DateTime<Utc>, duration_ms: Option<u64>) -> Result<DateTime<Utc>, MapOutcome> {
    let millis =
        i64::try_from(duration_ms.unwrap_or_default()).map_err(|_| MapOutcome::Malformed)?;
    TimeDelta::try_milliseconds(millis)
        .and_then(|duration| end.checked_sub_signed(duration))
        .filter(|start| start.timestamp_nanos_opt().is_some())
        .ok_or(MapOutcome::Malformed)
}

fn session_row(
    record: &RowContext<'_>,
    session: NativeId,
    at: DateTime<Utc>,
    entrypoint: Option<Entrypoint>,
    cwd: Option<HostPath>,
) -> CoreRow {
    CoreRow::Session(Box::new(SessionRow {
        header: record.header(session_id(&session).into(), at, BTreeMap::new()),
        native_id: session,
        harness: HarnessKind::GrokBuild,
        entrypoint,
        cwd,
        git_branch: None,
        codex_git_commit: None,
        git_repository_url: None,
        parent_session_id: None,
        root_session_id: None,
        relation: None,
        spawned_by: None,
        agent_type: None,
    }))
}

static DEF: LazyLock<HarnessDef> = LazyLock::new(|| {
    let stream = |name: &str| {
        name.parse::<StreamName>()
            .expect("declared Grok Build stream")
    };
    HarnessDef {
        kind: HarnessKind::GrokBuild,
        surfaces: Box::new([
            SurfaceSpec::JsonlTail(JsonlTail {
                stream: stream(UPDATES),
                root: RootSpec {
                    env: "GROK_HOME".into(),
                    default: ".grok".into(),
                },
                pattern: "sessions/*/*/updates.jsonl".into(),
            }),
            SurfaceSpec::Otlp(OtlpSurface {
                stream: stream(OTEL),
                service_names: Box::new(["grok-cli".into()]),
            }),
        ]),
        binaries: Box::new(["grok".into()]),
        versions: VersionRanges::single(Box::new([])),
    }
});

/// The native `grok` CLI and the local Grok Build SDK.
#[derive(Debug)]
pub struct GrokBuild;

#[async_trait]
impl Harness for GrokBuild {
    fn def(&self) -> &HarnessDef {
        &DEF
    }

    fn file_context(&self, _: &JsonlTail, line: &[u8], ctx: &mut FileContext) {
        updates::stamp(line, ctx);
    }

    fn ids(&self, raw: &RawRecord) -> NativeIds {
        let RawSignal::Log(log) = &raw.signal else {
            return NativeIds::default();
        };
        match raw.stream.as_str() {
            UPDATES => updates::ids(raw, log),
            OTEL => otel::ids(log),
            SDK => sdk::ids(log),
            _ => NativeIds::default(),
        }
    }

    fn sources(&self, roots: &Roots) -> Vec<Box<dyn Source>> {
        vec![sdk::source(roots)]
    }

    fn call_streams(&self) -> &'static [scry_pipeline::CallStream] {
        calls::STREAMS
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        vec![
            Box::new(updates::reader()),
            Box::new(otel::reader()),
            Box::new(sdk::reader()),
        ]
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        Vec::new()
    }

    async fn detect(&self, host: &HostContext) -> Detection {
        let Some(binary) = host.find_binary(&DEF.binaries).await else {
            return Detection::default();
        };
        let version = version_output(&binary)
            .await
            .and_then(|printed| parse_version(&printed));
        Detection {
            install: Install::Found { binary, version },
            settings: Box::default(),
        }
    }

    fn telemetry_plan(&self, _: &HostContext, _: &Detection) -> TelemetryPlan {
        TelemetryPlan::default()
    }
}

/// The first dotted number `grok --version` prints; `None` when it printed none.
fn parse_version(printed: &str) -> Option<HarnessVersion> {
    printed
        .split_whitespace()
        .find(|part| part.contains('.') && part.split('.').all(|n| n.parse::<u32>().is_ok()))?
        .parse()
        .ok()
}

type LogRows = Result<Vec<CoreRow>, MapOutcome>;

struct Reader {
    id: NormalizerId,
    inputs: [RawInput; 1],
    map_log: fn(RowContext<'_>, &RawLog) -> LogRows,
}

impl Reader {
    fn new(
        stream: &str,
        kind: fn(&RawRecord) -> Option<RecordKind>,
        read: impl IntoIterator<Item = (&'static str, Box<[Field]>)>,
        skipped: &[&str],
        map_log: fn(RowContext<'_>, &RawLog) -> LogRows,
    ) -> Self {
        let id: NormalizerId = stream.parse().expect("declared reader");
        let kinds = read.into_iter().map(|(name, fields)| {
            (name.parse().expect("declared kind"), KindDeclaration::read(id.clone(), [], fields))
        }).chain(skipped.iter().map(|name| {
            (name.parse().expect("declared kind"), KindDeclaration::Skip(SkipRule {
                name: RuleName::new("bookkeeping"),
                source: "xai-org/grok-build 2bdd1d6a: external/schema.rs and extensions/notification.rs",
                record: SkippedRecord::SkippedKind,
            }))
        }));
        let inventory = StreamInventory::new(
            RawTable::Logs,
            stream.parse().expect("declared stream"),
            kind,
            id.clone(),
            kinds,
        );
        Self {
            id,
            inputs: [RawInput {
                inventory: Arc::new(inventory),
            }],
            map_log,
        }
    }
}

impl Normalizer for Reader {
    fn id(&self) -> &NormalizerId {
        &self.id
    }
    fn version(&self) -> u32 {
        1
    }
    fn inputs(&self) -> &[RawInput] {
        &self.inputs
    }
    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        let RawSignal::Log(log) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        match (self.map_log)(record, log) {
            Ok(rows) => {
                MapOutcome::Mapped(MappedRows::new(rows).expect("a handled event writes rows"))
            }
            Err(outcome) => outcome,
        }
    }
}
