//! The full JSONL transcript owns Antigravity's content, usage and steps. The CLI's
//! local metadata adds planner timing, response models, titles and workspaces.

mod calls;
mod metadata;
mod normalize;
#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::LazyLock;

use scry_pipeline::{
    Detection, FileContext, Harness, HarnessDef, HostContext, Install, JsonlTail, Linker,
    NativeIds, Normalizer, RawLog, RawRecord, RawSignal, RootSpec, Roots, Source, SurfaceSpec,
    TelemetryPlan, VersionRanges, async_trait, envelope, version_output,
};
use scry_schema::{AttributeKey, Entrypoint, HarnessKind, HarnessVersion, NativeId, StreamName};

use normalize::{Body, Step};

const STREAM: &str = "antigravity.transcript";
const BINARY: &str = "agy";
const TESTED_VERSION: &str = "1.6.1";

static ROOT: LazyLock<RootSpec> = LazyLock::new(|| RootSpec {
    env: "SCRY_GEMINI_HOME".into(),
    default: ".gemini".into(),
});

static DEF: LazyLock<HarnessDef> = LazyLock::new(|| {
    let stream: StreamName = STREAM.parse().expect("valid transcript stream");
    let surfaces = ["antigravity-cli", "antigravity"].map(|folder| {
        SurfaceSpec::JsonlTail(JsonlTail {
            stream: stream.clone(),
            root: ROOT.clone(),
            pattern: format!("{folder}/brain/*/.system_generated/logs/transcript_full.jsonl")
                .into(),
        })
    });
    HarnessDef {
        kind: HarnessKind::Antigravity,
        surfaces: surfaces.into(),
        binaries: Box::new([BINARY.into()]),
        versions: VersionRanges::single(Box::new([]))
            .tested([TESTED_VERSION.parse().expect("valid tested version")]),
    }
});

/// Google's Antigravity, with no settings or live services required for capture.
#[derive(Debug)]
pub struct Antigravity;

#[async_trait]
impl Harness for Antigravity {
    fn def(&self) -> &HarnessDef {
        &DEF
    }

    fn file_context(&self, _: &JsonlTail, line: &[u8], ctx: &mut FileContext) {
        update_context(line, ctx);
    }

    fn ids(&self, raw: &RawRecord) -> NativeIds {
        let RawSignal::Log(log) = &raw.signal else {
            return NativeIds::default();
        };
        if raw.stream.as_str() == metadata::STREAM {
            return metadata::ids(&log.body);
        }
        if raw.stream.as_str() != STREAM {
            return NativeIds::default();
        }
        let mut ids = NativeIds {
            session: Conversation::from_log(log).map(|conversation| conversation.session),
            turn: turn(raw),
            ..NativeIds::default()
        };
        if let Some(step) = Step::parse(log.body.as_bytes()) {
            let id = step_id(step.index);
            match step.body {
                Body::UserInput { .. } => {
                    ids.turn = Some(id.clone());
                    ids.message = Some(id);
                }
                Body::PlannerResponse(planner) => {
                    if planner.has_message() {
                        ids.message = Some(id.clone());
                    }
                    ids.call = Some(id);
                }
                Body::Generic { .. } => {
                    ids.tool_call = tool_result_id(raw, step.index);
                    ids.message = ids.tool_call.as_ref().map(|_| id);
                }
                Body::SystemMessage { .. } => ids.message = Some(id),
                Body::Other => {}
            }
        }
        ids
    }

    fn sources(&self, roots: &Roots) -> Vec<Box<dyn Source>> {
        let root = roots.resolve(&(&DEF.kind).into(), &ROOT);
        vec![Box::new(metadata::Database::new(
            root.join("antigravity-cli"),
        ))]
    }

    fn call_streams(&self) -> &'static [scry_pipeline::CallStream] {
        calls::STREAMS
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        vec![
            Box::new(normalize::Transcript::default()),
            Box::new(metadata::Measurements::default()),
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

/// The version `agy --version` prints alone (`1.6.1`); `None` for anything else.
fn parse_version(printed: &str) -> Option<HarnessVersion> {
    let version = printed.trim();
    version
        .split('.')
        .all(|part| part.parse::<u32>().is_ok())
        .then(|| version.parse().ok())?
}

#[derive(Debug)]
struct Conversation {
    session: NativeId,
    entrypoint: Entrypoint,
}

impl Conversation {
    // The conversation directory is the only session id. Never fall back to a basename:
    // every conversation uses the same one.
    fn from_log(log: &RawLog) -> Option<Self> {
        let mut path = Path::new(log.attributes.get(envelope::FILE)?).iter().rev();
        if !matches!(
            path.next()?.to_str()?,
            "transcript_full.jsonl" | "transcript_full.jsonl.zst"
        ) || path.next()? != "logs"
            || path.next()? != ".system_generated"
        {
            return None;
        }
        let session = path.next()?.to_str()?.parse().ok()?;
        if path.next()? != "brain" {
            return None;
        }
        let entrypoint = match path.next()?.to_str()? {
            "antigravity-cli" => "agy",
            "antigravity" => "antigravity",
            _ => return None,
        };
        Some(Self {
            session,
            entrypoint: entrypoint.parse().expect("a declared entrypoint"),
        })
    }
}

scry_pipeline::read_kinds! {
    enum Kind {
        UserInput => "USER_INPUT",
        SystemMessage => "SYSTEM_MESSAGE",
        PlannerResponse => "PLANNER_RESPONSE",
        Generic => "GENERIC",
    }
}

static SESSION_START: LazyLock<AttributeKey> = LazyLock::new(|| {
    "antigravity.session_start"
        .parse()
        .expect("valid context key")
});
static TURN: LazyLock<AttributeKey> =
    LazyLock::new(|| "antigravity.turn".parse().expect("valid context key"));
static BATCH: LazyLock<AttributeKey> =
    LazyLock::new(|| "antigravity.tool_batch".parse().expect("valid context key"));

// agy 1.5.30 places N GENERIC results in the N steps immediately after the planner.
// Keep only timestamps and indices in the durable cursor. A gap breaks the batch.
fn update_context(line: &[u8], ctx: &mut FileContext) {
    let Some(step) = Step::parse(line) else {
        ctx.remove(&BATCH);
        // Only a prompt can start another turn. An unreadable type could hide one.
        let kind = normalize::step_kind(line).and_then(|name| Kind::parse(name.as_str()));
        if matches!(kind, Some(Kind::UserInput) | None) {
            ctx.remove(&TURN);
        }
        return;
    };
    // File order is known here. Separate collector workers can deliver batches
    // out of order, so every session candidate needs the same start timestamp.
    if ctx.get(&SESSION_START).is_none()
        && matches!(
            step.body,
            Body::UserInput { .. } | Body::PlannerResponse(_) | Body::SystemMessage { .. }
        )
    {
        ctx.set(SESSION_START.clone(), step.created_at.to_rfc3339());
    }
    let index = step.index;
    if matches!(step.body, Body::Generic { .. })
        && let Some(batch) = ctx.get(&BATCH).and_then(Batch::parse)
        && let Some(advanced) = batch.advance(index)
    {
        advanced.stamp(ctx);
        return;
    }
    ctx.remove(&BATCH);
    match step.body {
        Body::UserInput { .. } => ctx.set(TURN.clone(), index.to_string()),
        Body::PlannerResponse(planner) => {
            if let Some(batch) = Batch::new(index, planner.tool_count()) {
                batch.stamp(ctx);
            }
        }
        Body::Generic { .. } | Body::SystemMessage { .. } | Body::Other => {}
    }
}

#[derive(Debug)]
struct Batch {
    planner: u64,
    current: u64,
    last: u64,
}

impl Batch {
    fn new(planner: u64, count: usize) -> Option<Self> {
        let last = planner.checked_add(u64::try_from(count).ok()?)?;
        (last > planner).then_some(Self {
            planner,
            current: planner,
            last,
        })
    }

    fn parse(text: &str) -> Option<Self> {
        let (planner, rest) = text.split_once(':')?;
        let (current, last) = rest.split_once(':')?;
        let batch = Self {
            planner: planner.parse().ok()?,
            current: current.parse().ok()?,
            last: last.parse().ok()?,
        };
        (batch.planner < batch.last
            && batch.planner <= batch.current
            && batch.current <= batch.last)
            .then_some(batch)
    }

    fn advance(self, index: u64) -> Option<Self> {
        (self.current.checked_add(1)? == index && index <= self.last).then_some(Self {
            current: index,
            ..self
        })
    }

    fn result_id(&self, index: u64) -> Option<NativeId> {
        if index != self.current {
            return None;
        }
        let ordinal = index.checked_sub(self.planner)?.checked_sub(1)?;
        Some(tool_id(self.planner, ordinal))
    }

    fn stamp(&self, ctx: &mut FileContext) {
        ctx.set(
            BATCH.clone(),
            format!("{}:{}:{}", self.planner, self.current, self.last),
        );
    }
}

fn turn(raw: &RawRecord) -> Option<NativeId> {
    Some(step_id(raw.resource.get(TURN.as_str())?.parse().ok()?))
}

fn step_id(index: u64) -> NativeId {
    index
        .to_string()
        .parse()
        .expect("a decimal step index is a native id")
}

fn tool_id(planner: u64, ordinal: u64) -> NativeId {
    format!("{planner}:{ordinal}")
        .parse()
        .expect("two decimal indices form a native id")
}

fn tool_result_id(raw: &RawRecord, index: u64) -> Option<NativeId> {
    Batch::parse(raw.resource.get(BATCH.as_str())?)?.result_id(index)
}
