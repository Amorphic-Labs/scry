//! Reassemble each version with its own iterations, in the order the harness gave them.

use std::collections::BTreeMap;
use std::num::TryFromIntError;

use scry_count::{CallKey, CallLine, CallList, Held, JoinError, LineOrigin, ModelCallLine, Tokens};
use scry_schema::{CallCopyKind as Kind, CallCopyRow, CallOrigin, LlmCallId, SessionId};
use thiserror::Error;

#[derive(Debug, Error)]
pub(crate) enum CopyError {
    #[error("cannot record the stored copies")]
    Record(#[from] scry_store::PostgresError),
    #[error("missing call evidence for {0}")]
    Missing(Kind),
    #[error("a stored reading exceeds the call list's limits")]
    Reading(#[from] TryFromIntError),
    #[error("cannot join the holder's calls")]
    Join(#[from] JoinError),
}

#[derive(Debug)]
pub(super) struct Holder {
    pub(super) list: CallList,
    pub(super) harness: Box<str>,
}

pub(super) type Batch = BTreeMap<SessionId, Holder>;

/// Adds one holder's rows, sorted by source and part. A repeated insert must not add an iteration.
pub(super) fn join(batch: &mut Batch, mut rows: Vec<CallCopyRow>) -> Result<(), CopyError> {
    let Some(first) = rows.first() else {
        return Ok(());
    };
    let holder = batch.entry(first.session_id).or_insert_with(|| Holder {
        list: CallList::new(first.session_id),
        harness: first
            .header
            .stream
            .as_str()
            .split_once('.')
            .expect("a stream has an owner")
            .0
            .into(),
    });
    rows.dedup_by_key(|row| (row.source_id, row.part));
    let lines = rows
        .chunk_by_mut(|a, b| a.source_id == b.source_id)
        // A seed can have iterations left without their request. They name no new call.
        .filter(|version| version[0].part == 0)
        .map(|version| {
            let (base, parts) = version.split_first_mut().expect("nonempty version");
            Ok::<_, CopyError>(CallLine {
                session: base.session_id,
                at: base.header.ts,
                holds: evidence(base, parts)?,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    holder.list.join(lines)?;
    Ok(())
}

fn evidence(row: &mut CallCopyRow, parts: &mut [CallCopyRow]) -> Result<Held, CopyError> {
    let missing = || CopyError::Missing(row.kind);
    let event = || row.call_id.ok_or_else(missing);
    let call = || event().map(|id| LlmCallId::from_bytes(*id.as_bytes()));
    let id = match row.kind {
        Kind::Request => CallKey::Request {
            call: call()?,
            message: row.message_key,
        },
        Kind::Message => CallKey::Message {
            message: event()?,
            line: row.line_key,
        },
        Kind::RunningTotal => CallKey::RunningTotal {
            call: call()?,
            offset: row.source_offset.ok_or_else(missing)?,
        },
        Kind::Tool => {
            return Ok(Held::Tool {
                id: event()?,
                is_copied: row.origin == CallOrigin::Copied,
            });
        }
        Kind::Own => return Ok(Held::Own),
        Kind::Parent => return Ok(Held::Parent(row.copied_from.ok_or_else(missing)?)),
        Kind::CopiesEnd => return Ok(Held::CopiesEnd),
        Kind::LaunchedBy => return Ok(Held::LaunchedBy(event()?)),
        Kind::CopiedWithoutCounts => return Ok(Held::CopiedWithoutCounts),
        Kind::CoveredTotal => return Ok(Held::CoveredTotal(call()?)),
    };
    let origin = match row.origin {
        CallOrigin::Own => LineOrigin::Own,
        CallOrigin::Copied | CallOrigin::Retimed => LineOrigin::Copied {
            from: row.copied_from,
            has_new_time: row.origin == CallOrigin::Retimed,
        },
        CallOrigin::Telemetry => LineOrigin::Telemetry,
        CallOrigin::SessionTelemetry => LineOrigin::SessionTelemetry,
        CallOrigin::ModelTelemetry => LineOrigin::ModelTelemetry,
    };
    let parts = parts
        .iter_mut()
        .map(|part| Ok::<_, CopyError>((part.model.take(), tokens(part)?.ok_or_else(missing)?)))
        .collect::<Result<_, _>>()?;
    Ok(Held::Model(ModelCallLine {
        position: row
            .header
            .attributes
            .get("scry.call_file")
            .and_then(|v| v.parse().ok())
            .zip(row.source_offset),
        id,
        origin,
        parts,
        model: row.model.take(),
        tokens: tokens(row)?,
        reasoning: row.output_reasoning.try_into()?,
        is_finished: row.is_finished,
        source: row.source,
        speed: row.speed,
        service_tier: row.service_tier.take(),
        region: row.region.take(),
    }))
}

fn tokens(row: &CallCopyRow) -> Result<Option<Tokens>, TryFromIntError> {
    let counts = [
        row.input_uncached,
        row.cache_read,
        row.cache_write_5m,
        row.cache_write_1h,
        row.output,
        row.cache_write_unspecified,
    ];
    if counts.iter().all(Option::is_none) {
        return Ok(None);
    }
    let mut tokens = Tokens::default();
    for (bucket, count) in tokens.0.iter_mut().zip(counts) {
        *bucket = count.unwrap_or_default().try_into()?;
    }
    Ok(Some(tokens))
}
