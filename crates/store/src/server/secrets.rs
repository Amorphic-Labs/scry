//! The reveal's store call: a content row's `secrets`, a `secret`-class column no reader is
//! granted, read as the store's owner.

use scry_query::{
    MESSAGE_CONTENT_PICK, PickedRevision, REQUEST_PART_PICK, REQUEST_SETTINGS_PICK,
    TOOL_INPUT_PICK, TOOL_RESULT_PICK,
};
use scry_schema::{CoreTable, EventId, SessionId, TenantId};
use serde::Deserialize;

use crate::{ClickHouse, ClickHouseError};

#[derive(Debug, Deserialize, clickhouse::Row)]
struct SecretSelection {
    row_count: u64,
    selected: (Vec<String>, (u32, u64)),
}

/// A content row a transcript reveals the secrets of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SecretsRow {
    /// A message's content row, by the message's `event_id`.
    Message(EventId),
    /// A tool call's arguments, under the call's own event id.
    ToolInput(EventId),
    /// A tool call's stored result row, by the tool call's `event_id`.
    ToolResult(EventId),
    /// A Claude Code request replay part: a blob's message or a shape's system prompt and tools,
    /// by the part's `event_id`.
    RequestPart(EventId),
    /// A Claude Code request attempt's `params` and `cacheControl`, by the attempt's `event_id`.
    RequestSettings(EventId),
}

impl SecretsRow {
    pub(crate) const fn table(self) -> CoreTable {
        match self {
            Self::Message(_) => CoreTable::ContentMessages,
            Self::ToolInput(_) => CoreTable::ContentToolIo,
            Self::ToolResult(_) => CoreTable::ContentToolResults,
            Self::RequestPart(_) => CoreTable::ContentClaudeCodeRequestParts,
            Self::RequestSettings(_) => CoreTable::ContentClaudeCodeRequests,
        }
    }

    /// The key the transcript picks the row by, which the reveal picks by too.
    pub(crate) const fn pick(self) -> &'static str {
        match self {
            Self::Message(_) => MESSAGE_CONTENT_PICK,
            Self::ToolInput(_) => TOOL_INPUT_PICK,
            Self::ToolResult(_) => TOOL_RESULT_PICK,
            Self::RequestPart(_) => REQUEST_PART_PICK,
            Self::RequestSettings(_) => REQUEST_SETTINGS_PICK,
        }
    }

    pub(crate) const fn event_id(self) -> EventId {
        match self {
            Self::Message(id)
            | Self::ToolInput(id)
            | Self::ToolResult(id)
            | Self::RequestPart(id)
            | Self::RequestSettings(id) => id,
        }
    }
}

impl ClickHouse {
    /// The secrets masked out of `tenant`'s content row `row` of session `session`, at the index
    /// each `[secret:<rule>:<index>]` placeholder in its content names; empty when its content
    /// masks none. Returns `None` when no such row is stored or the row it selects is no longer
    /// of revision `expected`.
    pub async fn read_content_secrets(
        &self,
        tenant: TenantId,
        session: SessionId,
        row: SecretsRow,
        expected: PickedRevision,
    ) -> Result<Option<Vec<String>>, ClickHouseError> {
        let sql = format!(
            "SELECT count() AS row_count, argMax((secrets, {pick}), {pick}) AS selected FROM {table} \
             WHERE tenant_id = {{tenant:UUID}} \
                AND session_id = toFixedString(unhex({{session:String}}), 16) \
                AND event_id = toFixedString(unhex({{id:String}}), 16)",
            pick = row.pick(),
            table = row.table(),
        );
        let SecretSelection {
            row_count,
            selected: (secrets, (version, hash)),
        } = self
            .retry_transient(|| {
                self.client
                    .query(&sql)
                    .param("tenant", tenant.to_string())
                    .param("session", session.to_string())
                    .param("id", row.event_id().to_string())
                    .fetch_one()
            })
            .await?;
        let is_shown = row_count > 0
            && expected.normalizer_version == version
            && expected.content_hash == hash;
        Ok(is_shown.then_some(secrets))
    }
}
