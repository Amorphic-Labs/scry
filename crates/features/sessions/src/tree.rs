//! Session trees: which tree each session belongs to, the sessions of a tree, the parent each one
//! hangs from, and what a subtree adds up to.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use scry_query::{
    CompiledQuery, HARNESS_SQL, Param, ParamValue, TENANT_PARAM_SQL, TenantCondition,
    current_links_sql,
};
use scry_schema::{SessionId, StepStatus, TenantId};
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::facts::{SESSION_SQL, StoredSessionRow};

/// A session and the tree it belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeMemberRow {
    /// The session.
    pub id: SessionId,
    /// Its tree's root; the session itself when it roots its own tree.
    pub root_id: SessionId,
    /// The parent its row names; null when it names none.
    pub parent_session_id: Option<SessionId>,
    /// When it started.
    pub start: DateTime<Utc>,
}

// Only a Codex billing facet can stand in for a missing session row.
const CODEX_BILLING_SQL: &str = "stream = 'codex.otel'";

/// The session rows of the tenant `tenant_condition` keeps that `condition` keeps, a condition on
/// `event_id`: every `core_session` row, and every `codex.otel` billing facet, the only
/// stored row of a Codex conversation no rollout holds. A caller groups the rows by `event_id`. A
/// session's `any(cwd)` is its `core_session` row's folder, else its hooks'.
///
/// Only a transcript or a rollout writes `core_session`, and a harness persists every
/// conversation a person sends a prompt in, so a session is a background run, one a program
/// started, when `min(is_background)` over its rows is true: it has no `core_session` row. Codex
/// writes no rollout for a conversation quit before its first prompt, so one of those reads as
/// background too; it has no model call.
pub(crate) fn session_rows_sql(tenant_condition: TenantCondition, condition: &str) -> String {
    let null = |column: &str, column_type: &str| format!("CAST(NULL, '{column_type}') AS {column}");
    let text = "Nullable(String)";
    let id = "Nullable(FixedString(16))";
    let billing = format!("{tenant_condition} AND {CODEX_BILLING_SQL} AND {condition}");
    // Attach the hook folder once, to the billing facet if present, else to the rollout.
    format!(
        "(SELECT session.* REPLACE (coalesce(session.cwd, hook.cwd) AS cwd) \
         FROM (SELECT event_id, ts, toString(harness) AS harness, harness_version, \
            CAST(entrypoint, '{text}') AS entrypoint, cwd, git_branch, codex_git_commit, \
            git_repository_url, parent_session_id, root_session_id, \
            CAST(relation, '{text}') AS relation, spawned_by, false AS is_background \
         FROM core_session WHERE {tenant_condition} AND {condition} \
         UNION ALL \
         SELECT event_id, ts, toString({HARNESS_SQL}) AS harness, harness_version, \
            {entrypoint}, {cwd}, {git_branch}, {commit}, {repository}, {parent}, \
            {root}, {relation}, {spawned_by}, true AS is_background \
         FROM core_session_billing WHERE {billing}) AS session \
         LEFT JOIN (SELECT event_id, toNullable(any(cwd)) AS cwd, \
                event_id IN (SELECT event_id FROM core_session_billing WHERE {billing}) AS has_billing \
            FROM core_session_hook WHERE {tenant_condition} AND {condition} \
            AND event_id NOT IN (SELECT event_id FROM core_session \
                WHERE {tenant_condition} AND {condition} AND cwd IS NOT NULL) \
            GROUP BY event_id) AS hook ON hook.event_id = session.event_id \
                AND hook.has_billing = session.is_background)",
        entrypoint = null("entrypoint", text),
        cwd = null("cwd", text),
        git_branch = null("git_branch", text),
        commit = null("codex_git_commit", text),
        repository = null("git_repository_url", text),
        parent = null("parent_session_id", id),
        root = null("root_session_id", id),
        relation = null("relation", text),
        spawned_by = null("spawned_by", id),
    )
}

/// The `session_ids` placeholder as a subquery of `FixedString(16)` ids.
pub(crate) const SESSION_IDS_SQL: &str =
    "(SELECT toFixedString(unhex(arrayJoin({session_ids:Array(String)})), 16))";

/// The `root_ids` placeholder as a subquery of `FixedString(16)` ids. A caller binds at most a
/// page of roots, 1,000 ids, which keeps the parameter under ClickHouse's 128 KiB form-field
/// cap however many sessions their trees hold.
pub(crate) const ROOT_IDS_SQL: &str =
    "(SELECT toFixedString(unhex(arrayJoin({root_ids:Array(String)})), 16))";

/// The `edge_session_ids` placeholder as a subquery of `FixedString(16)` ids.
pub(crate) const EDGE_SESSION_IDS_SQL: &str =
    "(SELECT toFixedString(unhex(arrayJoin({edge_session_ids:Array(String)})), 16))";

/// `sessions` as the `session_ids` parameter.
pub(crate) fn session_ids_param(sessions: &[SessionId]) -> Param {
    ids_param("session_ids", sessions)
}

/// `roots` as the `root_ids` parameter.
pub(crate) fn root_ids_param(roots: &[SessionId]) -> Param {
    ids_param("root_ids", roots)
}

/// `sessions` as the `edge_session_ids` parameter.
pub(crate) fn edge_session_ids_param(sessions: &[SessionId]) -> Param {
    ids_param("edge_session_ids", sessions)
}

/// `ids` as the parameter `name`, an `Array(String)` of hex ids.
pub(crate) fn ids_param(name: &str, ids: &[impl ToString]) -> Param {
    Param::new(
        name,
        ParamValue::TextList(ids.iter().map(ToString::to_string).collect()),
    )
}

/// A session's tree root is its link's root, else the root its row names, else itself: the linker
/// writes an edge only where the climb reaches a root other than the one the row names.
pub(crate) const RESOLVED_ROOT_SQL: &str =
    "coalesce(linked.linked_root, session.named_root, session.event_id)";

/// The newest root link of each session the two conditions keep, keyed by `linked_session`.
/// Sessions without a root link have no row. Left join these links to keep those sessions.
pub(crate) fn linked_roots_sql(
    tenant_condition: TenantCondition,
    session_condition: &str,
) -> String {
    // Only a session with a parent or a named root can have a root edge, so the links read
    // are those sessions' units among the ones kept, never every link of the tenant.
    // Startup rebuilds facts before the root linker catches up. Its old edges attached
    // forks and their subagents to the original, even when it has since been deleted.
    let links = current_links_sql(
        tenant_condition,
        &format!(
            "unit IN (SELECT event_id FROM core_session WHERE {tenant_condition} \
             AND {session_condition} \
             AND (parent_session_id IS NOT NULL OR root_session_id IS NOT NULL)) \
             AND NOT (linker = 'claude-code.root_session' AND linker_version = 1)"
        ),
    );
    format!(
        "(SELECT child_event_id AS linked_session, \
            toNullable(any(assumeNotNull(parent_event_id))) AS linked_root \
         FROM ({links}) WHERE kind = 'root_session' GROUP BY linked_session)"
    )
}

/// One row if `tenant` has `session`, including a Codex session with only a billing facet.
pub fn session_exists(tenant: TenantId, session: SessionId) -> CompiledQuery<IgnoredAny> {
    // Timeline and messages need only the two sources of session rows, without hooks or links.
    let key = format!("{TENANT_PARAM_SQL} AND event_id = {SESSION_SQL}");
    CompiledQuery::new(
        format!(
            "SELECT 1 AS found FROM (\
                SELECT event_id FROM core_session WHERE {key} \
                UNION ALL \
                SELECT event_id FROM core_session_billing WHERE {key} AND {CODEX_BILLING_SQL}) \
             LIMIT 1"
        ),
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
        ],
    )
}

/// The most sessions [`sessions_named`] reads: one it finds, and enough others to name when a start
/// fits several.
const NAMED_MAX: usize = 4;

/// A session whose id starts as a person wrote it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedSessionRow {
    /// The session.
    pub id: SessionId,
    /// Its harness's own id for it, which the harness's files and its `--resume` show.
    pub own_id: Box<str>,
}

/// Up to 4 sessions of `tenant` whose id, or whose harness's own id, starts with `start`.
///
/// One whose own id is exactly `start` comes first. A Codex session with only a billing facet has
/// no own id, so only its whole id finds it.
pub fn sessions_named(tenant: TenantId, start: &str) -> CompiledQuery<NamedSessionRow> {
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(event_id)) AS id, any(native_id) AS own_id FROM core_session \
             WHERE {TENANT_PARAM_SQL} AND (startsWith(native_id, {{start:String}}) \
                OR startsWith(lower(hex(event_id)), lower({{start:String}}))) \
             GROUP BY event_id ORDER BY own_id = {{start:String}} DESC, own_id, id LIMIT {NAMED_MAX}"
        ),
        vec![
            TenantCondition::param(tenant),
            Param::new("start", ParamValue::Text(start.to_owned())),
        ],
    )
}

/// The tree root of each of `sessions` of `tenant`; a session with no row is absent.
pub fn session_roots(tenant: TenantId, sessions: &[SessionId]) -> CompiledQuery<TreeMemberRow> {
    let of_sessions = format!("event_id IN {SESSION_IDS_SQL}");
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(session.event_id)) AS id, \
                lower(hex({RESOLVED_ROOT_SQL})) AS root_id, \
                lower(hex(parent_id)) AS parent_session_id, first_ts AS start \
             FROM (SELECT event_id, any(root_session_id) AS named_root, \
                    any(parent_session_id) AS parent_id, min(ts) AS first_ts \
                FROM {rows} GROUP BY event_id) AS session \
             LEFT JOIN {linked} AS linked ON linked.linked_session = session.event_id \
             ORDER BY id",
            rows = session_rows_sql(TenantCondition::Bound, &of_sessions),
            linked = linked_roots_sql(TenantCondition::Bound, &of_sessions),
        ),
        vec![TenantCondition::param(tenant), session_ids_param(sessions)],
    )
}

/// The sessions of some trees, each under the parent it hangs from in its tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionTrees {
    /// Each session's parent in its tree; a root has none.
    parents: BTreeMap<SessionId, SessionId>,
    /// Each session's children, by start then id.
    children: BTreeMap<SessionId, Vec<SessionId>>,
}

impl SessionTrees {
    /// The trees `members` make. A session hangs from the parent its row names when that
    /// parent is a member of the same tree, else from its root; where the parents its rows name
    /// form a cycle, the session that closes it hangs from its root, so every member is below
    /// its root.
    pub fn new(members: &[TreeMemberRow]) -> Self {
        let by_id: BTreeMap<SessionId, &TreeMemberRow> =
            members.iter().map(|member| (member.id, member)).collect();
        let mut parents: BTreeMap<SessionId, SessionId> = members
            .iter()
            .filter(|member| member.id != member.root_id)
            .map(|member| {
                let parent = member
                    .parent_session_id
                    .filter(|parent| {
                        by_id
                            .get(parent)
                            .is_some_and(|parent| parent.root_id == member.root_id)
                    })
                    .unwrap_or(member.root_id);
                (member.id, parent)
            })
            .collect();

        // Walk up from each session until a root or a session known to reach one; meeting a
        // session twice on one walk is a cycle, broken by hanging that session from its root.
        let mut rooted = BTreeSet::new();
        for member in members {
            let mut walk = BTreeSet::new();
            let mut at = member.id;
            while let Some(&parent) = parents.get(&at) {
                if rooted.contains(&at) {
                    break;
                }
                // A session hangs only from a member of its own tree, so the walk stays in it.
                if !walk.insert(at) {
                    parents.insert(at, member.root_id);
                    break;
                }
                at = parent;
            }
            rooted.extend(walk);
        }

        let mut children = BTreeMap::<SessionId, Vec<SessionId>>::new();
        for (&child, &parent) in &parents {
            children.entry(parent).or_default().push(child);
        }
        for siblings in children.values_mut() {
            siblings.sort_by_key(|id| (by_id.get(id).map(|member| member.start), *id));
        }
        Self { parents, children }
    }

    /// The trees `stored`, stored sessions, make, each placed by its stored root and parent, as
    /// [`new`](Self::new) places a member.
    pub fn from_stored(stored: &[StoredSessionRow]) -> Self {
        let members: Vec<TreeMemberRow> = stored
            .iter()
            .map(|row| TreeMemberRow {
                id: row.id,
                root_id: row.root_session_id,
                parent_session_id: row.parent_session_id,
                start: row.start,
            })
            .collect();
        Self::new(&members)
    }

    /// The session `session` hangs from in its tree; none for a root.
    pub fn parent(&self, session: SessionId) -> Option<SessionId> {
        self.parents.get(&session).copied()
    }

    /// `session` and every session below it, parents first, siblings by start.
    pub fn subtree(&self, session: SessionId) -> Vec<SessionId> {
        let mut order = Vec::new();
        let mut stack = vec![session];
        while let Some(next) = stack.pop() {
            order.push(next);
            if let Some(children) = self.children.get(&next) {
                stack.extend(children.iter().rev());
            }
        }
        order
    }

    /// What `session`'s subtree adds up to, from each session's stored row; a session with none
    /// adds nothing.
    pub fn rollup(
        &self,
        session: SessionId,
        stored: &BTreeMap<SessionId, StoredSessionRow>,
    ) -> TreeRollup {
        let members: Vec<&StoredSessionRow> = self
            .subtree(session)
            .iter()
            .filter_map(|id| stored.get(id))
            .collect();
        let mut rollup = TreeRollup::default();
        for &member in &members {
            if member.id != session {
                rollup.child_session_count += 1;
                match member.end_status {
                    Some(StepStatus::Error) => rollup.failed_child_session_count += 1,
                    Some(StepStatus::Cancelled) => rollup.cancelled_child_session_count += 1,
                    Some(
                        StepStatus::Ok
                        | StepStatus::Denied
                        | StepStatus::Superseded
                        | StepStatus::Unknown,
                    )
                    | None => {}
                }
            }
            rollup.add(member);
        }
        let first = members.iter().map(|member| member.start).min();
        let last = members
            .iter()
            .filter_map(|member| member.end.max(member.last_activity_at))
            .max();
        rollup.duration_ms = first
            .zip(last)
            .and_then(|(first, last)| u64::try_from((last - first).num_milliseconds()).ok())
            .unwrap_or(0);
        rollup
    }
}

/// What a session and every session below it add up to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TreeRollup {
    /// The sessions below it.
    pub child_session_count: u64,
    /// Those that ended in an error.
    pub failed_child_session_count: u64,
    /// Those that were interrupted or cancelled.
    pub cancelled_child_session_count: u64,
    /// The wall-clock time from the first start to the last end or activity, in milliseconds.
    pub duration_ms: u64,
    /// Model calls.
    pub llm_call_count: u64,
    /// Tool calls.
    pub tool_call_count: u64,
    /// Those that ended in an error.
    pub failed_tool_call_count: u64,
    /// Errors.
    pub error_count: u64,
    /// Uncached input tokens.
    pub input_uncached: u64,
    /// Cache-read tokens.
    pub cache_read: u64,
    /// Five-minute cache-write tokens.
    pub cache_write_5m: u64,
    /// One-hour cache-write tokens.
    pub cache_write_1h: u64,
    /// Cache writes with no recorded lifetime.
    pub cache_write_unspecified: u64,
    /// Output tokens.
    pub output: u64,
    /// Estimated cost of `included` calls, in nano-dollars.
    pub included_nano_usd: u64,
    /// Estimated cost of `overflow` calls.
    pub overflow_nano_usd: u64,
    /// Estimated cost of `metered` calls.
    pub metered_nano_usd: u64,
    /// Estimated cost of `unknown` calls.
    pub unknown_nano_usd: u64,
    /// Lines excluded from the estimate because all counts or a required rate were missing.
    pub unpriced_line_count: u64,
    /// The cost its sessions' harnesses reported; null when none of its sessions reported one.
    pub cost_reported: Option<ReportedCost>,
}

/// The cost the harnesses of some sessions reported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReportedCost {
    /// The sum of their reports, in nano-dollars.
    pub nano_usd: u64,
    /// How many sessions reported one, so a part of a tree can tell none from $0.
    pub session_count: u64,
}

impl TreeRollup {
    /// Adds one session's own counts, tokens and cost, each billing kind to its own.
    fn add(&mut self, stored: &StoredSessionRow) {
        // Destructured in full, so a new field fails to compile here until it is summed.
        let Self {
            child_session_count: _,
            failed_child_session_count: _,
            cancelled_child_session_count: _,
            duration_ms: _,
            llm_call_count,
            tool_call_count,
            failed_tool_call_count,
            error_count,
            input_uncached,
            cache_read,
            cache_write_5m,
            cache_write_1h,
            cache_write_unspecified,
            output,
            included_nano_usd,
            overflow_nano_usd,
            metered_nano_usd,
            unknown_nano_usd,
            unpriced_line_count,
            cost_reported,
        } = self;
        *llm_call_count += stored.llm_call_count;
        *tool_call_count += stored.tool_call_count;
        *failed_tool_call_count += stored.failed_tool_call_count;
        *error_count += stored.error_count;
        *input_uncached += stored.input_uncached;
        *cache_read += stored.cache_read;
        *cache_write_5m += stored.cache_write_5m;
        *cache_write_1h += stored.cache_write_1h;
        *cache_write_unspecified += stored.cache_write_unspecified;
        *output += stored.output;
        *included_nano_usd += stored.included_nano_usd;
        *overflow_nano_usd += stored.overflow_nano_usd;
        *metered_nano_usd += stored.metered_nano_usd;
        *unknown_nano_usd += stored.unknown_nano_usd;
        *unpriced_line_count += stored.unpriced_line_count;
        if let Some(nano_usd) = stored.cost_reported_nano_usd {
            let reported = cost_reported.get_or_insert_default();
            reported.nano_usd += nano_usd;
            reported.session_count += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(n: u32) -> SessionId {
        format!("{n:032x}").parse().expect("32 hex digits")
    }

    /// Member `n` of the tree `root` roots, naming `parent`, starting at minute `minute`.
    fn member(n: u32, root: u32, parent: Option<u32>, minute: i64) -> TreeMemberRow {
        TreeMemberRow {
            id: session(n),
            root_id: session(root),
            parent_session_id: parent.map(session),
            start: DateTime::UNIX_EPOCH + chrono::TimeDelta::minutes(minute),
        }
    }

    fn ids(ns: &[u32]) -> Vec<SessionId> {
        ns.iter().copied().map(session).collect()
    }

    #[test]
    fn each_session_hangs_from_its_named_parent_only_inside_its_own_tree() {
        // Tree 1: 2 and 3 below 1, 4 below 2; 5 names 9, which isn't a member; 6 names 12,
        // a member of tree 11; 7 names itself; 8 and 10 name each other, and 13 names 8.
        // Tree 11: 12 below 11.
        let members = [
            member(1, 1, None, 0),
            member(2, 1, Some(1), 1),
            member(3, 1, Some(1), 2),
            member(4, 1, Some(2), 2),
            member(5, 1, Some(9), 5),
            member(6, 1, Some(12), 6),
            member(7, 1, Some(7), 7),
            member(8, 1, Some(10), 8),
            member(10, 1, Some(8), 9),
            member(13, 1, Some(8), 10),
            member(11, 11, None, 0),
            member(12, 11, Some(11), 1),
        ];
        let trees = SessionTrees::new(&members);
        let cases = [
            (1, None),
            (2, Some(1)),
            (4, Some(2)),
            (5, Some(1)),
            (6, Some(1)),
            (7, Some(1)),
            (12, Some(11)),
        ];
        for (n, parent) in cases {
            assert_eq!(trees.parent(session(n)), parent.map(session), "{n}");
        }
        // The cycle breaks at the session a walk meets twice: from 8, that is 8.
        assert_eq!(
            (trees.parent(session(8)), trees.parent(session(10))),
            (Some(session(1)), Some(session(8)))
        );
        // Every member is below its root, once, parents first and siblings by start.
        assert_eq!(
            trees.subtree(session(1)),
            ids(&[1, 2, 4, 3, 5, 6, 7, 8, 10, 13])
        );
        assert_eq!(trees.subtree(session(11)), ids(&[11, 12]));
    }

    /// Session `n`'s stored row: below root 1, from minute `minutes.0` to `minutes.1`, with two
    /// tool calls, an error, `n` model calls, 10 output tokens, $100n of included cost, 7 metered
    /// and 1 unknown.
    fn stored_row(n: u32, status: Option<StepStatus>, minutes: (i64, i64)) -> StoredSessionRow {
        let at = |minute: i64| DateTime::UNIX_EPOCH + chrono::TimeDelta::minutes(minute);
        StoredSessionRow {
            id: session(n),
            harness: scry_schema::HarnessKind::ClaudeCode,
            harness_version: None,
            entrypoint: None,
            cwd: None,
            git_branch: None,
            codex_git_commit: None,
            git_repository_url: None,
            project: None,
            parent_session_id: None,
            root_session_id: session(1),
            relation: None,
            spawned_by_tool_call_id: None,
            is_background: false,
            start: at(minutes.0),
            end: Some(at(minutes.1)),
            end_status: status,
            end_reason: None,
            title: None,
            orchestrator: None,
            orchestrator_thread_title: None,
            orchestrator_worktree: None,
            orchestrator_branch: None,
            turn_count: 1,
            harness_turn_count: 0,
            tool_call_count: 2,
            failed_tool_call_count: 1,
            denied_tool_call_count: 0,
            error_count: 1,
            retryable_error_count: 0,
            wait_count: 0,
            wait_ms: 0,
            compaction_count: 0,
            hook_run_count: 0,
            cost_reported_nano_usd: None,
            account_emails: Vec::new(),
            last_activity_at: None,
            artifacts: Vec::new(),
            settled_at: at(minutes.1),
            llm_call_count: u64::from(n),
            input_uncached: 0,
            cache_read: 0,
            cache_write_5m: 0,
            cache_write_1h: 0,
            cache_write_unspecified: 0,
            output: 10,
            included_nano_usd: 100 * u64::from(n),
            overflow_nano_usd: 0,
            metered_nano_usd: 7,
            unknown_nano_usd: 1,
            unpriced_line_count: 0,
            models: Vec::new(),
            accounts: Vec::new(),
            installs: Vec::new(),
            install_host_names: Vec::new(),
            person_ids: Vec::new(),
            context_peak_tokens: None,
            context_window_tokens: None,
        }
    }

    #[test]
    fn a_subtree_rolls_up_the_sum_of_its_sessions_each_billing_kind_apart() {
        // 1 roots 2 and 3; 4 sits below 2; 5 names a parent outside the tree, so it hangs from 1.
        let members = [
            member(1, 1, None, 0),
            member(2, 1, Some(1), 1),
            member(3, 1, Some(1), 2),
            member(4, 1, Some(2), 2),
            member(5, 1, Some(9), 5),
        ];
        let stored: BTreeMap<SessionId, StoredSessionRow> = [
            stored_row(1, Some(StepStatus::Ok), (0, 10)),
            stored_row(2, Some(StepStatus::Error), (1, 3)),
            stored_row(3, None, (2, 4)),
            stored_row(4, Some(StepStatus::Cancelled), (2, 25)),
            stored_row(5, Some(StepStatus::Ok), (5, 6)),
        ]
        .into_iter()
        .map(|row| (row.id, row))
        .collect();
        let trees = SessionTrees::new(&members);
        let rollup = trees.rollup(session(1), &stored);
        assert_eq!(
            rollup,
            TreeRollup {
                child_session_count: 4,
                failed_child_session_count: 1,
                cancelled_child_session_count: 1,
                duration_ms: 25 * 60_000,
                llm_call_count: 1 + 2 + 3 + 4 + 5,
                tool_call_count: 10,
                failed_tool_call_count: 5,
                error_count: 5,
                output: 50,
                included_nano_usd: 1500,
                metered_nano_usd: 35,
                unknown_nano_usd: 5,
                ..TreeRollup::default()
            }
        );
        let below = trees.rollup(session(2), &stored);
        assert_eq!(
            (
                below.child_session_count,
                below.cancelled_child_session_count,
                below.included_nano_usd
            ),
            (1, 1, 600)
        );
    }

    #[test]
    fn a_subtree_reports_the_sum_and_count_of_its_sessions_reported_costs() {
        // 1 roots 2 and 3; 4 sits below 2 and 5 below 3. 1, 2 and 4 report; 3 and 5 don't.
        let members = [
            member(1, 1, None, 0),
            member(2, 1, Some(1), 1),
            member(3, 1, Some(1), 2),
            member(4, 1, Some(2), 2),
            member(5, 1, Some(3), 3),
        ];
        let stored: BTreeMap<SessionId, StoredSessionRow> = [
            (1, Some(10)),
            (2, Some(20)),
            (3, None),
            (4, Some(40)),
            (5, None),
        ]
        .map(|(n, reported)| {
            let row = StoredSessionRow {
                cost_reported_nano_usd: reported,
                ..stored_row(n, None, (0, 1))
            };
            (session(n), row)
        })
        .into_iter()
        .collect();
        let trees = SessionTrees::new(&members);
        let reported = |n| trees.rollup(session(n), &stored).cost_reported;
        let cost = |nano_usd, session_count| {
            Some(ReportedCost {
                nano_usd,
                session_count,
            })
        };
        assert_eq!(
            (reported(1), reported(2), reported(3)),
            (cost(70, 3), cost(60, 2), None)
        );
    }

    /// A session whose rollout states a folder states it on its `core_session` row alone, so a
    /// reader's `any(cwd)` over its rows can't take its hooks' other folder; a session with no
    /// rollout, or whose rollout states none, takes its hooks'.
    #[test]
    #[ignore = "needs the services"]
    fn only_a_session_whose_rollout_states_no_folder_takes_its_folder_from_its_hooks() {
        let ch = scry_store::test_util::HttpClickHouse::connect();
        let tenant = ch.new_tenant();
        let id = scry_store::test_util::id_literal;
        // 61 has no rollout; 62 has one, and its hooks name another folder; 63's rollout states
        // no folder.
        for insert in [
            format!(
                "INSERT INTO core_session (tenant_id, event_id, ts, stream, harness, cwd) VALUES \
                 ('{tenant}', {}, '2026-11-01 07:00:00', 'codex.rollout', 'codex', '/work/codex'), \
                 ('{tenant}', {}, '2026-11-01 08:00:00', 'codex.rollout', 'codex', NULL)",
                id(62),
                id(63)
            ),
            format!(
                "INSERT INTO core_session_billing (tenant_id, event_id, ts, stream) VALUES \
                 ('{tenant}', {}, '2026-11-01 06:00:00', 'codex.otel'), \
                 ('{tenant}', {}, '2026-11-01 07:00:01', 'codex.otel'), \
                 ('{tenant}', {}, '2026-11-01 08:00:01', 'codex.otel')",
                id(61),
                id(62),
                id(63)
            ),
            format!(
                "INSERT INTO core_session_hook (tenant_id, event_id, ts, stream, cwd) VALUES \
                 ('{tenant}', {}, '2026-11-01 06:00:00', 'codex.hook', '/work/background'), \
                 ('{tenant}', {}, '2026-11-01 07:00:00', 'codex.hook', '/work/elsewhere'), \
                 ('{tenant}', {}, '2026-11-01 08:00:00', 'codex.hook', '/work/hooked')",
                id(61),
                id(62),
                id(63)
            ),
        ] {
            ch.run(&insert, &[]);
        }
        let rows = session_rows_sql(TenantCondition::Bound, "true");
        let folders: Vec<serde_json::Value> = ch.json_rows(
            &format!(
                "SELECT lower(hex(event_id)) AS id, is_background, cwd FROM {rows} \
                 ORDER BY id, is_background"
            ),
            &[("tenant_id", tenant.to_string())],
        );
        let folder = |n: u32, is_background: bool, cwd: Option<&str>| serde_json::json!({"id": format!("{n:032x}"), "is_background": is_background, "cwd": cwd});
        assert_eq!(
            folders,
            [
                folder(61, true, Some("/work/background")),
                folder(62, false, Some("/work/codex")),
                folder(62, true, None),
                folder(63, false, None),
                folder(63, true, Some("/work/hooked")),
            ]
        );
    }
}
