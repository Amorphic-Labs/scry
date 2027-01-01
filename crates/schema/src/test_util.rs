//! Checks and builders the harness and stem crates' tests share (`test-util` feature).

use serde::Serialize;

use crate::{
    Column, CoreRow, CoreTable, EdgeKind, EventId, HarnessKind, Link, LinkRow, MonitorRunRow,
    PEOPLE_COLUMNS, PEOPLE_TABLE, PipelineRangeRow, SessionId, Sha256Hash,
};

/// Every table scry writes, with its columns and their data classes: the core tables in
/// [`CoreTable::ALL`] order, then the tables no normalizer writes.
pub fn tables() -> impl Iterator<Item = (&'static str, Vec<Column>)> {
    CoreTable::ALL
        .iter()
        .map(|table| (table.as_str(), table.columns().collect()))
        .chain([
            (LinkRow::TABLE, LinkRow::COLUMNS.to_vec()),
            (PipelineRangeRow::TABLE, PipelineRangeRow::COLUMNS.to_vec()),
            (MonitorRunRow::TABLE, MonitorRunRow::COLUMNS.to_vec()),
            (PEOPLE_TABLE, PEOPLE_COLUMNS.to_vec()),
        ])
}

/// A hash whose every byte is `byte`.
pub const fn sha256_hash(byte: u8) -> Sha256Hash {
    Sha256Hash::from_bytes([byte; 32])
}

/// Data named for another harness that a row sets.
#[derive(Debug, PartialEq, Eq)]
pub enum OtherHarnessData {
    /// A row of a table `core_<other>_*`.
    Table(CoreTable),
    /// A column `<other>_<name>` holding a value.
    Column {
        /// The row's table.
        table: CoreTable,
        /// The column.
        column: &'static str,
    },
}

/// The data named for `other` that `rows` set, one entry per row's table or set column.
///
/// Empty when one harness's normalizers leave the other harness's columns null; each harness's
/// tests run it over their fixtures' rows.
pub fn columns_set_for(other: &HarnessKind, rows: &[CoreRow]) -> Vec<OtherHarnessData> {
    let prefix = format!("{}_", other.as_str().replace('-', "_"));
    let table_prefix = format!("core_{prefix}");
    let mut set = Vec::new();
    for row in rows {
        let table = row.table();
        if table.as_str().starts_with(&table_prefix) {
            set.push(OtherHarnessData::Table(table));
            continue;
        }
        let json = row_json(row);
        for column in table
            .columns()
            .filter(|column| column.name.starts_with(&prefix))
        {
            if json.get(column.name).is_some_and(|value| !value.is_null()) {
                set.push(OtherHarnessData::Column {
                    table,
                    column: column.name,
                });
            }
        }
    }
    set
}

/// The row's columns as a JSON object, by column name.
pub fn row_json(row: &CoreRow) -> serde_json::Value {
    fn json(row: &impl Serialize) -> serde_json::Value {
        serde_json::to_value(row).expect("a core row serializes")
    }
    match row {
        CoreRow::Session(row) => json(row),
        CoreRow::SessionEnd(row) => json(row),
        CoreRow::Turn(row) => json(row),
        CoreRow::TurnEnd(row) => json(row),
        CoreRow::LlmCall(row) => json(row),
        CoreRow::LlmCallOtel(row) => json(row),
        CoreRow::AntigravityGeneration(row) => json(row),
        CoreRow::ClaudeCodeLlmCallEnd(row) => json(row),
        CoreRow::ClaudeCodeLlmCallIteration(row) => json(row),
        CoreRow::ClaudeCodeApiRequest(row) => json(row),
        CoreRow::ContentClaudeCodeRequests(row) => json(row),
        CoreRow::ClaudeCodeRequestPart(row) => json(row),
        CoreRow::ContentClaudeCodeRequestParts(row) => json(row),
        CoreRow::ClaudeCodeModelFallback(row) => json(row),
        CoreRow::ClaudeCodeSpan(row) => json(row),
        CoreRow::CodexLlmCallSpan(row) => json(row),
        CoreRow::CodexTurnCost(row) => json(row),
        CoreRow::CodexToolCallCell(row) => json(row),
        CoreRow::CodexToolCallItem(row) => json(row),
        CoreRow::SessionBilling(row) => json(row),
        CoreRow::SessionOrchestrator(row) => json(row),
        CoreRow::SessionHook(row) => json(row),
        CoreRow::SessionEvent(row) => json(row),
        CoreRow::Message(row) => json(row),
        CoreRow::ContentMessages(row) => json(row),
        CoreRow::ToolCall(row) => json(row),
        CoreRow::ToolCallEnd(row) => json(row),
        CoreRow::ToolCallDecision(row) => json(row),
        CoreRow::ToolCallOtel(row) => json(row),
        CoreRow::ToolCallShell(row) => json(row),
        CoreRow::ContentToolIo(row) => json(row),
        CoreRow::ContentToolResults(row) => json(row),
        CoreRow::Wait(row) => json(row),
        CoreRow::WaitEnd(row) => json(row),
        CoreRow::HookRun(row) => json(row),
        CoreRow::ClaudeCodeHookEventRun(row) => json(row),
        CoreRow::ClaudeCodeToolHook(row) => json(row),
        CoreRow::CodexToolHook(row) => json(row),
        CoreRow::Compaction(row) => json(row),
        CoreRow::Error(row) => json(row),
        CoreRow::ContentErrors(row) => json(row),
        CoreRow::ContentExtraFields(row) => json(row),
        CoreRow::CallCopy(row) => json(row),
        CoreRow::UncountedRecord(row) => json(row),
        CoreRow::QuotaSample(row) => json(row),
        CoreRow::ScryMetric(row) => json(row),
        CoreRow::Host(row) => json(row),
        CoreRow::SessionMetric(row) => json(row),
        CoreRow::Artifact(row) => json(row),
    }
}

/// The `root_session` edge from the session `child` to its tree's root `root`, as a session
/// linker writes it.
pub fn root_session_edge(child: EventId, root: SessionId) -> Link {
    Link::Edge {
        kind: EdgeKind::RootSession,
        child,
        parent: root.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::fixtures::{header, id, time};
    use crate::{CodexTurnCostRow, QuotaSampleRow, QuotaSource};

    #[test]
    fn finds_a_column_and_a_table_named_for_the_other_harness() {
        let quota = |cents: Option<u64>, plan: Option<&str>| {
            CoreRow::QuotaSample(Box::new(QuotaSampleRow {
                header: header(CoreTable::QuotaSample, "q-1"),
                harness: HarnessKind::ClaudeCode,
                session_id: Some(id("s-1")),
                account: None,
                window: "five_hour".parse().expect("valid window"),
                window_minutes: None,
                used_basis_points: None,
                resets_at: None,
                fetched_at: time(1),
                source: QuotaSource::CachedUsage,
                claude_code_extra_usage_used_cents: cents,
                claude_code_extra_usage_is_enabled: None,
                claude_code_extra_usage_disabled_reason: None,
                claude_code_extra_usage_is_spend_limit_reached: None,
                claude_code_extra_usage_is_user_disabled: None,
                claude_code_extra_usage_monthly_limit_cents: None,
                claude_code_extra_usage_currency: None,
                codex_is_ordinary_usage_allowed: None,
                codex_has_credits: None,
                codex_plan_type: plan.map(|plan| plan.parse().expect("valid plan")),
            }))
        };
        let turn_cost = CoreRow::CodexTurnCost(Box::new(CodexTurnCostRow {
            header: header(CoreTable::Turn, "t-1"),
            session_id: id("s-1"),
            turn_id: id("t-1"),
            cost_reported_nano_usd: 1,
            speed: None,
        }));
        let rows = [quota(Some(1), None), quota(None, Some("pro")), turn_cost];

        assert_eq!(
            columns_set_for(&HarnessKind::Codex, &rows),
            [
                OtherHarnessData::Column {
                    table: CoreTable::QuotaSample,
                    column: "codex_plan_type",
                },
                OtherHarnessData::Table(CoreTable::CodexTurnCost),
            ]
        );
        assert_eq!(
            columns_set_for(&HarnessKind::ClaudeCode, &rows),
            [OtherHarnessData::Column {
                table: CoreTable::QuotaSample,
                column: "claude_code_extra_usage_used_cents",
            }]
        );
    }
}
