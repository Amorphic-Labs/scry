//! `core_session_block`: the raw blocks each session's records sit in, which a session's replay
//! reads. It comes from a range of raw records, not one, so it carries no
//! [`RowHeader`](super::RowHeader).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::class::Column;
use crate::{HarnessKind, RawTable, SessionId, StreamName, TenantId};

/// One block's records of one stream that name a requester or copy holder, or no session, or
/// that name none and came from a file named after the session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionBlockRow {
    /// The data owner; leads the sort key.
    pub tenant_id: TenantId,
    /// The harness whose records these are.
    pub harness: HarnessKind,
    /// The session the harness's ids name or the session holding a copy; `None` for records that name none, such as a quota
    /// poll or a Codex span other than `codex.sampling`.
    pub session_id: Option<SessionId>,
    /// The raw table the block is in.
    pub raw_table: RawTable,
    /// The records' stream.
    pub stream: StreamName,
    /// The block.
    pub block: u64,
    /// How many of the block's records of `stream` name `session_id`; 0 when the block only holds
    /// lines that name no session, of a file named after this one.
    pub record_count: u64,
    /// The version of the index that wrote the row; a replay reads only the current one's.
    pub index_version: u32,
    /// The newest of those records' times.
    pub ts: DateTime<Utc>,
}

impl SessionBlockRow {
    /// The table session blocks live in.
    pub const TABLE: &'static str = "core_session_block";

    /// The table's columns with their data classes, in serde field order.
    pub const COLUMNS: &'static [Column] = &[
        Column::meta("tenant_id"),
        Column::meta("harness"),
        Column::meta("session_id"),
        Column::meta("raw_table"),
        Column::meta("stream"),
        Column::meta("block"),
        Column::meta("record_count"),
        Column::meta("index_version"),
        Column::meta("ts"),
    ];
}
