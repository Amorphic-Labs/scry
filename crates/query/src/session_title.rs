//! The one rule for a session's title, which every reader of titles reads it through.

use scry_schema::{ANTIGRAVITY_OBSERVED_NS_ATTRIBUTE, ANTIGRAVITY_TITLE_EVENT_KIND};

use crate::{TenantCondition, shown_message_sql};

/// Claude Code's `TitleKind` events, lowest rank first. Other events such as
/// `git_branch` store text in the same column but never name the session.
const TITLE_KINDS: [&str; 3] = ["ai-title", "custom-title", "agent-name"];

/// The order that makes a row newer than another of its subject: its time, then its raw block
/// and offset among rows of one time.
pub const NEWEST_ROW_ORDER: &str = "ts, raw_ref.block, raw_ref.offset";

/// Antigravity summary events rank by CLI modification time, then by the agent's
/// observation time. Collector workers may store the observations in either order.
pub fn antigravity_summary_order_sql() -> String {
    format!(
        "(ts, toInt64OrZero(attributes['{ANTIGRAVITY_OBSERVED_NS_ATTRIBUTE}']), raw_ref.block, raw_ref.offset)"
    )
}

/// The first line of a prompt's `text` that isn't blank or a tag a harness wraps its commands in,
/// cut to 120 characters.
const PROMPT_LINE_SQL: &str = "substringUTF8(arrayFirst(line -> line != '' AND NOT startsWith(line, '<'), \
    arrayMap(line -> trimBoth(line), splitByChar('\n', text))), 1, 120)";

/// Each session's title, from its title events, else from the thread an orchestrator ran it in,
/// else from the first prompt a person typed, one row per session that has one.
///
/// Claude Code shows the agent name, else the person's rename, else the AI title.
/// Rank by kind first, then by event time, then by raw block and offset among
/// events of one read. A title line carries no time of its own and takes the time it was read,
/// which rises with the file's line order across reads; raw position follows line order only
/// within one batch, since batches may land out of order. A title repeated after another of its
/// kind keeps its first line's place, because a session's title events are keyed on their text.
///
/// Antigravity uses the latest explicit summary title. Clearing it removes the previous title.
///
/// When the harness supplies no title, as with Codex, use the orchestrator's newest
/// thread state by change time, then raw position. A placeholder with no title leaves
/// none. Both rules wrap the newest value in a tuple because `argMax` skips nulls.
///
/// With neither, the first line of its first typed prompt names it. A prompt the harness withheld,
/// or one with no words, names nothing.
///
/// The subquery's columns are `titled_session_id` and `ranked_title`, nullable so that a session
/// a `LEFT JOIN` finds no title for reads null.
/// The read keeps the tenant `tenant_condition` names. `session_condition` is a SQL condition on
/// `session_id`, such as `session_id IN (…)`, which keeps the read to those sessions through each
/// table's sort key.
pub fn session_titles_sql(tenant_condition: TenantCondition, session_condition: &str) -> String {
    let kinds = TITLE_KINDS.map(|kind| format!("'{kind}'")).join(", ");
    format!(
        "(SELECT titled_session_id, toNullable(argMax(title, rank)) AS ranked_title \
         FROM (SELECT session_id AS titled_session_id, assumeNotNull(title) AS title, \
                (indexOf([{kinds}], kind) + 1, {NEWEST_ROW_ORDER}) AS rank \
            FROM core_session_event \
            WHERE {tenant_condition} AND ({session_condition}) \
                AND kind IN ({kinds}) AND title IS NOT NULL \
            UNION ALL \
            SELECT session_id, assumeNotNull(newest.1), (2, newest.2, newest.3, newest.4) \
            FROM (SELECT session_id, \
                    argMax(tuple(title, {NEWEST_ROW_ORDER}), {summary_order}) AS newest \
                FROM core_session_event \
                WHERE {tenant_condition} AND ({session_condition}) AND kind = '{ANTIGRAVITY_TITLE_EVENT_KIND}' \
                GROUP BY session_id) \
            WHERE newest.1 IS NOT NULL \
            UNION ALL \
            SELECT session_id, assumeNotNull(newest.1), (1, newest.2, newest.3, newest.4) \
            FROM (SELECT session_id, \
                    argMax(tuple(thread_title, {NEWEST_ROW_ORDER}), ({NEWEST_ROW_ORDER})) AS newest \
                FROM core_session_orchestrator \
                WHERE {tenant_condition} AND ({session_condition}) \
                GROUP BY session_id) \
            WHERE newest.1 IS NOT NULL \
            UNION ALL \
            SELECT session_id, {PROMPT_LINE_SQL} AS prompt_line, (0, {NEWEST_ROW_ORDER}) \
            FROM core_content_messages \
            WHERE {tenant_condition} AND ({session_condition}) AND (session_id, event_id) IN \
                (SELECT session_id, argMin(event_id, ({NEWEST_ROW_ORDER})) FROM core_message \
                WHERE {tenant_condition} AND ({session_condition}) \
                    AND role = 'user' AND is_injected = false AND {shown} \
                GROUP BY session_id) \
                AND prompt_line != '') \
         GROUP BY titled_session_id)",
        summary_order = antigravity_summary_order_sql(),
        shown = shown_message_sql(tenant_condition, session_condition),
    )
}
