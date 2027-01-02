//! Read evidence for ownership independently of the conversation's rows.

use crate::{
    MapOutcome, MappedRows, Normalizer, RawInput, RawRecord, RowContext, RuleName, SkipRule,
    SkippedRecord, fields::content_digest,
};
use scry_count::{CallKey, CallLine, Held, LineOrigin, Tokens};
use scry_schema::{
    CallCopyKind, CallCopyRow, CallOrigin, CoreRow, EventId, NormalizerId, RawTable, TokenBuckets,
    UncountedReason, UsageSource,
};
use std::collections::BTreeMap;

/// One record's contributions, empty for a record with nothing to count.
pub type CallReading = Result<Vec<CallLine>, UncountedReason>;

/// A log stream that can supply calls, including copies of other sessions' calls.
#[derive(Clone, Copy, Debug)]
pub struct CallStream {
    /// Name of the stream in the harness declaration.
    pub stream: &'static str,
    /// Replay all the harness's call streams when this changes.
    pub version: u32,
    /// Read one record with the context stamped on it in file order.
    pub read: fn(&RawRecord) -> CallReading,
}

/// Convert exclusive buckets and writes with no known lifetime, retaining a missing reading.
pub fn call_tokens(
    buckets: TokenBuckets,
    unspecified: Option<u64>,
) -> Result<Option<Tokens>, UncountedReason> {
    let counts = [
        buckets.input_uncached,
        buckets.cache_read,
        buckets.cache_write_5m,
        buckets.cache_write_1h,
        buckets.output,
        unspecified,
    ];
    if counts.iter().all(Option::is_none) {
        return Ok(None);
    }
    let mut tokens = Tokens::default();
    for (bucket, n) in tokens.0.iter_mut().zip(counts) {
        *bucket =
            u32::try_from(n.unwrap_or_default()).map_err(|_| UncountedReason::ImplausibleTokens)?;
    }
    Ok(Some(tokens))
}

// The accounting reader still owns the outcome and extra fields. This reader
// also sees skipped history and records that only break the conversation schema.
struct CallNormalizer {
    id: NormalizerId,
    version: u32,
    inputs: Vec<RawInput>,
    streams: &'static [CallStream],
}

pub(crate) fn with_calls(
    mut normalizers: Vec<Box<dyn Normalizer>>,
    kind: &scry_schema::HarnessKind,
    streams: &'static [CallStream],
) -> Vec<Box<dyn Normalizer>> {
    if streams.is_empty() {
        return normalizers;
    }
    let inputs = streams
        .iter()
        .map(|s| {
            normalizers
                .iter()
                .flat_map(|n| n.inputs())
                .find(|i| {
                    i.inventory.table() == RawTable::Logs
                        && i.inventory.stream().as_str() == s.stream
                })
                .expect("a call stream has a log inventory")
                .clone()
        })
        .collect();
    let id = format!("{kind}.calls")
        .parse()
        .expect("harness normalizer id");
    // Each stream starts at one. Bumping any stream bumps their shared replay cursor.
    let version = 1 + streams.iter().map(|s| s.version - 1).sum::<u32>();
    normalizers.push(Box::new(CallNormalizer {
        id,
        version,
        inputs,
        streams,
    }));
    normalizers
}

impl Normalizer for CallNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.id
    }
    fn version(&self) -> u32 {
        self.version
    }
    fn inputs(&self) -> &[RawInput] {
        &self.inputs
    }
    fn reads_whole_stream(&self) -> bool {
        true
    }

    fn map(&self, ctx: RowContext<'_>) -> MapOutcome {
        let raw = ctx.raw();
        let Some(stream) = self
            .streams
            .iter()
            .find(|s| s.stream == raw.stream.as_str())
        else {
            return MapOutcome::Unmapped;
        };
        let Ok(lines) = (stream.read)(raw) else {
            return MapOutcome::Malformed;
        };
        if lines.is_empty() {
            return MapOutcome::Skipped(SkipRule {
                name: RuleName::new("no_call_evidence"),
                source: "the harness call stream returned no observations",
                record: SkippedRecord::NothingToWrite,
            });
        }
        let digest = content_digest(raw);
        let mut rows = Vec::with_capacity(lines.len());
        for (slot, line) in (0_u64..).zip(lines) {
            let file = match &line.holds {
                Held::Model(call) => call.position.map(|(file, _)| file),
                _ => None,
            };
            let source_id = EventId::for_call_copy(
                &raw.stream,
                line.session,
                file,
                raw.file_offset(),
                &digest,
                slot,
                0,
            );
            let mut row = observation(ctx, source_id, &line);
            if let Held::Model(call) = line.holds {
                if let Some(file) = file {
                    row.header
                        .attributes
                        .insert("scry.call_file".into(), file.to_string());
                }
                row.call_id = Some(call.id.event());
                match call.id {
                    CallKey::Request { message, .. } => row.message_key = message,
                    CallKey::Message { line, .. } => row.line_key = line,
                    CallKey::RunningTotal { offset, .. } => row.source_offset = Some(offset),
                }
                (row.origin, row.copied_from) = match call.origin {
                    LineOrigin::Own => (CallOrigin::Own, None),
                    LineOrigin::Copied { from, has_new_time } => (
                        if has_new_time {
                            CallOrigin::Retimed
                        } else {
                            CallOrigin::Copied
                        },
                        from,
                    ),
                    LineOrigin::Telemetry => (CallOrigin::Telemetry, None),
                    LineOrigin::SessionTelemetry => (CallOrigin::SessionTelemetry, None),
                    LineOrigin::ModelTelemetry => (CallOrigin::ModelTelemetry, None),
                };
                row.source = call.source;
                row.model = call.model.filter(|id| billing_id(id.as_str()));
                row.output_reasoning = u64::from(call.reasoning);
                row.speed = call.speed;
                row.service_tier = call.service_tier.filter(|id| billing_id(id.as_str()));
                row.region = call.region.filter(|id| billing_id(id.as_str()));
                row.is_finished = call.is_finished;
                if let Some(tokens) = call.tokens {
                    set_tokens(&mut row, tokens);
                }
                for (part, (model, tokens)) in (1_u32..).zip(call.parts) {
                    let mut iteration = row.clone();
                    iteration.header.event_id = EventId::for_call_copy(
                        &raw.stream,
                        line.session,
                        file,
                        raw.file_offset(),
                        &digest,
                        slot,
                        part,
                    );
                    iteration.part = part;
                    iteration.model = model.filter(|id| billing_id(id.as_str()));
                    iteration.output_reasoning = 0;
                    set_tokens(&mut iteration, tokens);
                    rows.push(CoreRow::CallCopy(Box::new(iteration)));
                }
            }
            rows.push(CoreRow::CallCopy(Box::new(row)));
        }
        MapOutcome::Mapped(MappedRows::new(rows).expect("one row per observation"))
    }
}

/// Whether a billing label can outlive a transcript. Keep provider/model
/// and version suffixes, but no prose or local model paths.
pub fn billing_id(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"[]_@:./+-".contains(&b))
        && !name.contains(":/")
        && !name.contains("/../")
}

fn observation(ctx: RowContext<'_>, source_id: EventId, line: &CallLine) -> CallCopyRow {
    use CallCopyKind as Kind;
    let kind = match &line.holds {
        Held::Model(model) => match model.id {
            CallKey::Request { .. } => Kind::Request,
            CallKey::Message { .. } => Kind::Message,
            CallKey::RunningTotal { .. } => Kind::RunningTotal,
        },
        Held::Parent(_) => Kind::Parent,
        Held::Own => Kind::Own,
        Held::Tool { .. } => Kind::Tool,
        Held::CopiesEnd => Kind::CopiesEnd,
        Held::LaunchedBy(_) => Kind::LaunchedBy,
        Held::CopiedWithoutCounts => Kind::CopiedWithoutCounts,
        Held::CoveredTotal(_) => Kind::CoveredTotal,
    };
    let call_id = match line.holds {
        Held::Tool { id, .. } | Held::LaunchedBy(id) => Some(id),
        Held::CoveredTotal(id) => Some(id.into()),
        _ => None,
    };
    let mut header = ctx.header(source_id, line.at, BTreeMap::new());
    header.harness_version = header.harness_version.filter(|v| billing_id(v.as_str()));
    CallCopyRow {
        header,
        session_id: line.session,
        source_id,
        kind,
        call_id,
        message_key: 0,
        line_key: 0,
        source_offset: ctx.raw().file_offset(),
        part: 0,
        model: None,
        input_uncached: None,
        cache_read: None,
        cache_write_5m: None,
        cache_write_1h: None,
        output: None,
        cache_write_unspecified: None,
        output_reasoning: 0,
        source: UsageSource::Recorded,
        origin: if matches!(
            line.holds,
            Held::Tool {
                is_copied: true,
                ..
            }
        ) {
            CallOrigin::Copied
        } else {
            CallOrigin::Own
        },
        is_finished: false,
        copied_from: if let Held::Parent(parent) = line.holds {
            Some(parent)
        } else {
            None
        },
        speed: None,
        service_tier: None,
        region: None,
    }
}

fn set_tokens(row: &mut CallCopyRow, tokens: Tokens) {
    [
        row.input_uncached,
        row.cache_read,
        row.cache_write_5m,
        row.cache_write_1h,
        row.output,
        row.cache_write_unspecified,
    ] = tokens.0.map(|t| Some(u64::from(t)));
}
