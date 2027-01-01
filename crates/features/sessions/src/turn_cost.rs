//! Recorded child lifetime costs allocated through proved launch paths.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
use scry_query::{
    CALL_LINES_CONSUMER, CompiledQuery, SESSION_STEPS_CONSUMER, TenantCondition, current_links_sql,
    priced_call_lines_sql, stored_session_steps_sql,
};
use scry_schema::{EventId, HarnessKind, SessionId, TenantId, UsageSource};
use serde::Deserialize;
use thiserror::Error;

use crate::tree::{
    EDGE_SESSION_IDS_SQL, SESSION_IDS_SQL, edge_session_ids_param, ids_param, session_ids_param,
};

/// A stored native tree boundary, without the display tree's missing-parent fallback.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CostSessionRow {
    /// The stored session.
    pub id: SessionId,
    /// Its stored tree root, including the harness's fork boundary.
    pub root_id: SessionId,
    /// Its recorded parent; null when absent.
    pub parent_id: Option<SessionId>,
    /// Its parent's tool call its own records name as the one that started it; null when absent.
    pub spawned_by: Option<EventId>,
}

/// Native tree candidates around `sessions`, resolved before applying root filters.
///
/// These candidates do not establish launch kind or expand a child view to its ancestors.
pub fn turn_cost_sessions(
    tenant: TenantId,
    sessions: &[SessionId],
) -> CompiledQuery<CostSessionRow> {
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(session_id)) AS id, lower(hex(root_session_id)) AS root_id, \
                lower(hex(parent_session_id)) AS parent_id, lower(hex(spawned_by)) AS spawned_by \
             FROM core_session_fact FINAL WHERE {tenant} AND NOT is_deleted \
             AND (session_id IN {SESSION_IDS_SQL} OR root_session_id IN {SESSION_IDS_SQL} \
                OR root_session_id IN ( \
                SELECT root_session_id FROM core_session_fact FINAL \
                WHERE {tenant} AND NOT is_deleted AND session_id IN {SESSION_IDS_SQL})) \
             ORDER BY id",
            tenant = TenantCondition::Bound,
        ),
        vec![TenantCondition::param(tenant), session_ids_param(sessions)],
    )
}

/// A session whose stored steps or links can hold an edge touching the selected sessions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeSessionRow {
    /// The session.
    id: SessionId,
}

/// Selected sessions, paired with the sessions whose stored steps and links can hold an edge
/// touching them.
///
/// [`Self::new`] builds both from one selection: the edge sessions are the selected ones plus the
/// found rows, by id, once each. Found rows come only from [`turn_cost_edge_sessions`], whose
/// query is the only way to build an [`EdgeSessionRow`]; an empty list is accepted too. Each of
/// [`Self::parts`] keeps the whole selection and a share of the edge sessions.
#[derive(Debug)]
pub struct EdgeSessions {
    /// The selected sessions, sorted, once each.
    selected: Box<[SessionId]>,
    /// The edge sessions: the selected ones plus the found rows, sorted, once each.
    sessions: Box<[SessionId]>,
}

impl EdgeSessions {
    /// `selected` and `found`, the rows [`turn_cost_edge_sessions`] read for them.
    pub fn new(selected: &[SessionId], found: &[EdgeSessionRow]) -> Self {
        let selected: BTreeSet<_> = selected.iter().copied().collect();
        let sessions: BTreeSet<_> = selected
            .iter()
            .copied()
            .chain(found.iter().map(|row| row.id))
            .collect();
        Self {
            selected: selected.into_iter().collect(),
            sessions: sessions.into_iter().collect(),
        }
    }

    /// The edge sessions in parts of at most `max` each, every part with the whole selection, so
    /// the parts' edge sessions together are the whole's. Panics when `max` is 0.
    pub fn parts(&self, max: usize) -> impl Iterator<Item = Self> {
        // Each part's read binds the whole selection, so each part owns a copy of it; a selection
        // holds at most a batch of ids.
        self.sessions.chunks(max).map(|part| Self {
            selected: self.selected.clone(),
            sessions: part.into(),
        })
    }
}

/// The sessions whose stored steps, in any batch, name one of `sessions` as spawned, and the
/// sessions one of them delegated to, by id.
pub fn turn_cost_edge_sessions(
    tenant: TenantId,
    sessions: &[SessionId],
) -> CompiledQuery<EdgeSessionRow> {
    // A delegate edge sits in its child's unit (`t3code.delegate` links a session to its
    // delegator), so the delegated children are the units of the edges naming a parent here.
    // `spawned_session_id_idx` and `parent_event_id_idx` bound the two reads.
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(edge_session)) AS id FROM ( \
                SELECT session_id AS edge_session FROM core_session_step \
                WHERE {tenant} AND spawned_session_id IN {SESSION_IDS_SQL} \
                UNION DISTINCT SELECT unit FROM core_link \
                WHERE {tenant} AND kind = 'delegate' AND parent_event_id IN {SESSION_IDS_SQL}) \
             ORDER BY id",
            tenant = TenantCondition::Bound,
        ),
        vec![TenantCondition::param(tenant), session_ids_param(sessions)],
    )
}

/// Current child/delegate edges touching `edge_sessions`' selected sessions, including reverse
/// owners outside them.
///
/// They come from the newest stored steps and current links of its edge sessions. Old rows find
/// candidate owners only; newest headers, including empty ones, select edges. Native Codex item
/// identity, owner, child and captured turn must all agree to prove a launch.
pub fn turn_cost_associations(
    tenant: TenantId,
    edge_sessions: &EdgeSessions,
) -> CompiledQuery<ChildAssociation> {
    let tenant_sql = TenantCondition::Bound;
    let steps = stored_session_steps_sql(tenant_sql, EDGE_SESSION_IDS_SQL);
    let links = current_links_sql(tenant_sql, &format!("unit IN {EDGE_SESSION_IDS_SQL}"));
    CompiledQuery::new(
        format!(
            "WITH selected_steps AS ( \
                SELECT session_id AS owner_id, event_id AS call_id, turn_id AS owner_turn, \
                    assumeNotNull(spawned_session_id) AS child_id \
                FROM {steps} WHERE kind = 'tool_call' AND spawned_session_id IS NOT NULL), \
             native_launches AS ( \
                SELECT session_id AS native_owner, event_id AS native_call, \
                    any(turn_id) AS native_turn, any(spawned_session_id) AS native_child, \
                    uniqExact(tuple(turn_id, spawned_session_id)) AS native_identity_count \
                FROM core_codex_tool_call_item WHERE {tenant_sql} \
                AND session_id IN {EDGE_SESSION_IDS_SQL} \
                AND event_id IN (SELECT call_id FROM selected_steps) \
                GROUP BY native_owner, native_call) \
             SELECT * FROM ( \
                SELECT lower(hex(owner_id)) AS owner, lower(hex(child_id)) AS child, \
                    if(native_identity_count = 1 AND native_child = child_id \
                        AND isNotDistinctFrom(native_turn, owner_turn), \
                        'launch', 'association') AS kind, \
                    lower(hex(call_id)) AS tool_call_id, lower(hex(owner_turn)) AS turn_id \
                FROM selected_steps LEFT JOIN native_launches \
                    ON native_owner = owner_id AND native_call = call_id \
                WHERE owner_id IN {SESSION_IDS_SQL} OR child_id IN {SESSION_IDS_SQL} \
                UNION DISTINCT \
                SELECT lower(hex(assumeNotNull(parent_event_id))), lower(hex(child_event_id)), \
                    'delegate', NULL, NULL \
                FROM ({links}) WHERE kind = 'delegate' AND parent_event_id IS NOT NULL \
                AND (parent_event_id IN {SESSION_IDS_SQL} OR child_event_id IN {SESSION_IDS_SQL})) \
             ORDER BY owner, child, kind, tool_call_id, turn_id"
        ),
        vec![
            TenantCondition::param(tenant),
            session_ids_param(&edge_sessions.selected),
            edge_session_ids_param(&edge_sessions.sessions),
        ],
    )
}

/// The launches that the stored facts of `members` name, each in the turn its call has in its
/// parent's newest stored steps. A member with no spawning call has none here.
pub fn turn_cost_launches(
    tenant: TenantId,
    members: &[CostSessionRow],
) -> CompiledQuery<ChildAssociation> {
    let mut parents = Vec::new();
    let mut children = Vec::new();
    let mut calls = Vec::new();
    for member in members {
        if let (Some(parent), Some(call)) = (member.parent_id, member.spawned_by) {
            parents.push(parent);
            children.push(member.id);
            calls.push(call);
        }
    }
    let steps = stored_session_steps_sql(TenantCondition::Bound, SESSION_IDS_SQL);
    CompiledQuery::new(
        format!(
            "SELECT launch.1 AS owner, launch.2 AS child, 'launch' AS kind, \
                launch.3 AS tool_call_id, lower(hex(call_turn)) AS turn_id \
             FROM (SELECT arrayJoin(arrayZip({{session_ids:Array(String)}}, \
                {{child_ids:Array(String)}}, {{call_ids:Array(String)}})) AS launch) AS launches \
             LEFT JOIN (SELECT lower(hex(event_id)) AS call_id, turn_id AS call_turn FROM {steps} \
                WHERE event_id IN ( \
                    SELECT toFixedString(unhex(arrayJoin({{call_ids:Array(String)}})), 16))) AS step \
                ON call_id = launch.3 \
             ORDER BY owner, child"
        ),
        vec![
            TenantCondition::param(tenant),
            session_ids_param(&parents),
            ids_param("child_ids", &children),
            ids_param("call_ids", &calls),
        ],
    )
}

/// Whole-life iteration-line subtotals, before launch allocation changes their turn grouping.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnCostRow {
    /// The actual owning session, never an ancestor rollup.
    pub session_id: SessionId,
    /// Its captured own turn, null when absent.
    pub turn_id: Option<EventId>,
    /// The actual usage-line iteration model, null when absent.
    pub model: Option<Box<str>>,
    /// Known priced included usage, in nano-dollars.
    pub included_nano_usd: u64,
    /// Known priced overflow usage, in nano-dollars.
    pub overflow_nano_usd: u64,
    /// Known priced metered usage, in nano-dollars.
    pub metered_nano_usd: u64,
    /// Known priced usage with unknown billing kind, in nano-dollars.
    pub unknown_nano_usd: u64,
    /// Actual line records with a known price, including zero.
    pub priced_line_count: u64,
    /// Actual line records whose price is unknown.
    pub unpriced_line_count: u64,
    /// Where the lines' tokens come from.
    pub source: UsageSource,
}

/// Actual priced iteration lines for `sessions`, grouped by owner, captured turn, model and source.
///
/// Missing batches produce no rows; they never manufacture zero cost or an unpriced line.
pub fn turn_costs(tenant: TenantId, sessions: &[SessionId]) -> CompiledQuery<TurnCostRow> {
    let lines = priced_call_lines_sql(
        TenantCondition::Bound,
        &format!("session_id IN {SESSION_IDS_SQL}"),
    );
    // Canonical observations can disagree or lag the stored batch; neither supplies a new label.
    let models = format!(
        "(SELECT session_id AS model_session, parent_event_id AS model_call, \
            iteration AS model_iteration, \
            if(uniqExact(tuple(model)) = 1, any(model), NULL) AS captured_model \
         FROM core_claude_code_llm_call_iteration \
         WHERE {} AND session_id IN {SESSION_IDS_SQL} \
         GROUP BY model_session, model_call, model_iteration)",
        TenantCondition::Bound,
    );
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(cost_session)) AS session_id, lower(hex(cost_turn)) AS turn_id, \
                nullIf(iteration_model, '') AS model, included_nano_usd, overflow_nano_usd, \
                metered_nano_usd, unknown_nano_usd, priced_line_count, unpriced_line_count, source \
             FROM (SELECT lines.session_id AS cost_session, lines.turn_id AS cost_turn, \
                toString(lines.source) AS source, \
                if(lines.iteration IS NULL, nullIf(lines.model, ''), \
                    if(models.captured_model = lines.model, nullIf(models.captured_model, ''), NULL)) \
                    AS iteration_model, \
                sumIf(ifNull(lines.cost_estimated_nano_usd, 0), lines.billing_kind = 'included') AS included_nano_usd, \
                sumIf(ifNull(lines.cost_estimated_nano_usd, 0), lines.billing_kind = 'overflow') AS overflow_nano_usd, \
                sumIf(ifNull(lines.cost_estimated_nano_usd, 0), lines.billing_kind = 'metered') AS metered_nano_usd, \
                sumIf(ifNull(lines.cost_estimated_nano_usd, 0), lines.billing_kind = 'unknown') AS unknown_nano_usd, \
                countIf(lines.cost_estimated_nano_usd IS NOT NULL) AS priced_line_count, \
                countIf(lines.cost_estimated_nano_usd IS NULL) AS unpriced_line_count \
                FROM {lines} AS lines LEFT JOIN {models} AS models \
                    ON models.model_session = lines.session_id AND models.model_call = lines.llm_call_id \
                    AND models.model_iteration = lines.iteration \
                GROUP BY cost_session, cost_turn, iteration_model, source) \
             ORDER BY session_id, turn_id, model, source"
        ),
        vec![TenantCondition::param(tenant), session_ids_param(sessions)],
    )
}

/// Stored processing observations for one selected session, without a currentness claim.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnCostCoverageRow {
    /// The selected session, even when its fact row is unavailable.
    pub id: SessionId,
    /// Its stored harness, null when no visible fact row can identify it.
    pub harness: Option<HarnessKind>,
    /// Its existing fact write clock; null when absent.
    pub settled_at: Option<DateTime<Utc>>,
    /// A visible call batch header exists, including a newest empty batch.
    pub has_call_batch: bool,
    /// A visible stored-step batch header exists, including a newest empty batch.
    pub has_step_batch: bool,
}

/// Bulk fact clocks and batch-header presence for `sessions`; never settles or writes.
pub fn turn_cost_coverage(
    tenant: TenantId,
    sessions: &[SessionId],
) -> CompiledQuery<TurnCostCoverageRow> {
    CompiledQuery::new(
        format!(
            "SELECT lower(hex(selected_id)) AS id, facts.harness AS harness, \
                facts.settled_at AS settled_at, batches.has_call_batch AS has_call_batch, \
                batches.has_step_batch AS has_step_batch \
             FROM (SELECT toFixedString(unhex(arrayJoin({{session_ids:Array(String)}})), 16) AS selected_id) AS selected \
             LEFT JOIN (SELECT session_id, toNullable(toString(harness)) AS harness, \
                    toNullable(settled_at) AS settled_at \
                FROM core_session_fact FINAL WHERE {tenant} AND NOT is_deleted \
                AND session_id IN {SESSION_IDS_SQL}) AS facts ON facts.session_id = selected_id \
             LEFT JOIN (SELECT unit, toBool(countIf(linker = '{CALL_LINES_CONSUMER}') > 0) AS has_call_batch, \
                    toBool(countIf(linker = '{SESSION_STEPS_CONSUMER}') > 0) AS has_step_batch \
                FROM core_link WHERE {tenant} AND kind = 'batch' AND unit IN {SESSION_IDS_SQL} \
                GROUP BY unit) AS batches ON batches.unit = selected_id ORDER BY id",
            tenant = TenantCondition::Bound,
        ),
        vec![TenantCondition::param(tenant), session_ids_param(sessions)],
    )
}

/// One recorded child association, owned by its actual tool session or delegator.
// Serde cannot combine deny_unknown_fields with the flattened evidence.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
pub struct ChildAssociation {
    /// The recorded owning session, never a display-parent fallback.
    pub owner: SessionId,
    /// The session the association names.
    pub child: SessionId,
    /// What the retained records prove about this association.
    #[serde(flatten)]
    pub evidence: AssociationEvidence,
}

/// Retained launch evidence, an unproved tool association, or turnless delegation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AssociationEvidence {
    /// A native spawn-only item agrees with the selected current owning tool step, or the child's
    /// stored facts name the call that started it.
    Launch {
        /// The exact tool call.
        tool_call_id: EventId,
        /// Its captured turn; null when no turn is retained.
        turn_id: Option<EventId>,
    },
    /// A tool names a child, but retained metadata does not prove an initial launch.
    Association {
        /// The exact owning tool call.
        tool_call_id: EventId,
    },
    /// An orchestrator records the delegator without a launching call or turn.
    Delegate,
}

/// Why a known child lifetime has no proved launch-turn allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum UnattributedReason {
    /// An association, missing path, or ancestor does not prove an initial launch.
    MissingLaunchEvidence,
    /// A launch or delegate has no retained owning turn.
    MissingTurn,
    /// Claude Code's running total counts the tokens and its transcripts list no call with them, such
    /// as a compaction's.
    Unlisted,
    /// A Codex rollout's running total counts the tokens, of no known model or turn.
    Unexplained,
    /// Distinct recorded paths compete, even when they would name the same turn.
    AmbiguousPath,
    /// The recorded path touches a cycle.
    Cycle,
}

/// A child's root launch turn, or the reason its lifetime remains unattributed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnAllocation {
    /// The viewed session's originating launch turn.
    Turn(EventId),
    /// The known lifetime stays in the result without a turn assignment.
    Unattributed(UnattributedReason),
}

/// Allocates each selected child once through a unique proved launch path to `viewed`.
///
/// `associations` may include reverse-discovered owners outside `sessions`; those validate
/// uniqueness but never expand the returned cost scope. Exact retries deduplicate. Every
/// nested edge needs its own launch and turn evidence. No time or display ancestry is used.
pub fn launch_turns(
    viewed: SessionId,
    sessions: &[SessionId],
    associations: &[ChildAssociation],
) -> BTreeMap<SessionId, TurnAllocation> {
    let scope: BTreeSet<_> = sessions.iter().copied().chain([viewed]).collect();
    let distinct: BTreeSet<_> = associations.iter().collect();
    let mut incoming: BTreeMap<SessionId, Vec<&ChildAssociation>> = BTreeMap::new();
    for association in &distinct {
        incoming
            .entry(association.child)
            .or_default()
            .push(association);
    }
    let mut allocated: BTreeMap<_, _> = cycle_paths(&scope, &distinct)
        .into_iter()
        .filter(|&session| session != viewed)
        .map(|session| {
            (
                session,
                TurnAllocation::Unattributed(UnattributedReason::Cycle),
            )
        })
        .collect();
    for &session in &scope {
        if session == viewed || allocated.contains_key(&session) {
            continue;
        }
        let mut path = Vec::new();
        let mut at = session;
        let allocation = loop {
            if let Some(&known) = allocated.get(&at) {
                break known;
            }
            path.push(at);
            let edges = incoming.get(&at).map_or_default(Vec::as_slice);
            let edge = match edges {
                [] => {
                    break TurnAllocation::Unattributed(UnattributedReason::MissingLaunchEvidence);
                }
                [edge] => edge,
                _ => break TurnAllocation::Unattributed(UnattributedReason::AmbiguousPath),
            };
            let turn = match edge.evidence {
                AssociationEvidence::Launch {
                    turn_id: Some(turn),
                    ..
                } => turn,
                AssociationEvidence::Launch { turn_id: None, .. }
                | AssociationEvidence::Delegate => {
                    break TurnAllocation::Unattributed(UnattributedReason::MissingTurn);
                }
                AssociationEvidence::Association { .. } => {
                    break TurnAllocation::Unattributed(UnattributedReason::MissingLaunchEvidence);
                }
            };
            if edge.owner == viewed {
                break TurnAllocation::Turn(turn);
            }
            if !scope.contains(&edge.owner) {
                break TurnAllocation::Unattributed(UnattributedReason::MissingLaunchEvidence);
            }
            at = edge.owner;
        };
        for session in path {
            allocated.insert(session, allocation);
        }
    }
    allocated
}

/// The scoped nodes in a cycle or below one, found without recursion on captured input.
fn cycle_paths(
    scope: &BTreeSet<SessionId>,
    associations: &BTreeSet<&ChildAssociation>,
) -> BTreeSet<SessionId> {
    let mut degrees: BTreeMap<_, usize> = scope.iter().map(|&id| (id, 0)).collect();
    let mut children: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for association in associations {
        if scope.contains(&association.owner)
            && scope.contains(&association.child)
            && children
                .entry(association.owner)
                .or_default()
                .insert(association.child)
        {
            *degrees.entry(association.child).or_default() += 1;
        }
    }
    let mut roots: BTreeSet<_> = degrees
        .iter()
        .filter(|&(_, &degree)| degree == 0)
        .map(|(&id, _)| id)
        .collect();
    while let Some(root) = roots.pop_first() {
        for &child in children.get(&root).into_iter().flatten() {
            let degree = degrees.entry(child).or_default();
            *degree -= 1;
            if *degree == 0 {
                roots.insert(child);
            }
        }
    }
    degrees
        .into_iter()
        .filter(|&(_, degree)| degree != 0)
        .map(|(id, _)| id)
        .collect()
}

/// A viewed session's lifetime cost scope while it is discovered, over rows read so far.
///
/// Discovery owns the scope; reverse owners can invalidate an allocation but never join it. A
/// reader adds each round's member rows and associations, then reads the
/// [`native_frontier`](Self::native_frontier) with [`add_boundary`](Self::add_boundary) until
/// it is empty, then calls [`expand`](Self::expand), and repeats while expanding adds sessions
/// it hasn't read.
#[derive(Debug)]
pub struct CostScope {
    /// The session whose lifetime cost the scope is for.
    viewed: SessionId,
    /// The sessions whose lifetime usage the scope includes, the viewed one among them.
    sessions: BTreeSet<SessionId>,
    /// Native tree rows read so far, boundary metadata included, by session.
    native: BTreeMap<SessionId, CostSessionRow>,
    /// Sessions whose boundary rows were read, found or not.
    boundary_read: BTreeSet<SessionId>,
    /// Recorded associations read so far, including reverse-discovered owners.
    associations: BTreeSet<ChildAssociation>,
}

/// [`CostScope::expand`] called while the scope's boundary still has sessions to read.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("cannot expand a cost scope before its boundary is read")]
pub struct UnreadBoundaryError;

impl CostScope {
    /// The scope of `viewed` before any rows are read.
    pub fn new(viewed: SessionId) -> Self {
        Self {
            viewed,
            sessions: BTreeSet::from([viewed]),
            native: BTreeMap::new(),
            boundary_read: BTreeSet::new(),
            associations: BTreeSet::new(),
        }
    }

    /// The sessions whose lifetime usage the scope includes, the viewed one among them.
    pub const fn sessions(&self) -> &BTreeSet<SessionId> {
        &self.sessions
    }

    /// Records the native tree rows read for members.
    pub fn add_native(&mut self, rows: Vec<CostSessionRow>) {
        self.native
            .extend(rows.into_iter().map(|row| (row.id, row)));
    }

    /// Records the boundary rows read for `sessions`, which may lack a row; boundary rows never
    /// grant membership.
    pub fn add_boundary(&mut self, sessions: &[SessionId], rows: Vec<CostSessionRow>) {
        self.boundary_read.extend(sessions);
        self.add_native(rows);
    }

    /// Records associations read for the members, reverse-discovered owners included.
    pub fn add_associations(&mut self, associations: Vec<ChildAssociation>) {
        self.associations.extend(associations);
    }

    /// Each member's originating launch turn, or why it has none ([`launch_turns`]).
    pub fn allocations(&self) -> BTreeMap<SessionId, TurnAllocation> {
        let sessions: Vec<_> = self.sessions.iter().copied().collect();
        let associations: Vec<_> = self.associations.iter().cloned().collect();
        launch_turns(self.viewed, &sessions, &associations)
    }

    /// Sessions whose native tree rows the scope's boundary needs and that have not been read.
    pub fn native_frontier(&self) -> Vec<SessionId> {
        let mut pending: BTreeSet<_> = std::iter::once(self.viewed)
            .chain(
                self.associations
                    .iter()
                    .filter(|edge| self.sessions.contains(&edge.owner))
                    .map(|edge| edge.child),
            )
            .collect();
        let mut seen = BTreeSet::new();
        let mut missing = Vec::new();
        while let Some(id) = pending.pop_first() {
            if !seen.insert(id) {
                continue;
            }
            if let Some(row) = self.native.get(&id) {
                pending.extend([Some(row.root_id), row.parent_id].into_iter().flatten());
            } else if !self.boundary_read.contains(&id) {
                missing.push(id);
            }
        }
        missing
    }

    /// Adds every native descendant and associated child of the scope's sessions, to a
    /// fixpoint, excluding the viewed session's native ancestors, cousins and their trees;
    /// refused while the [`native_frontier`](Self::native_frontier) has sessions to read, since
    /// expanding never removes a member.
    pub fn expand(&mut self) -> Result<(), UnreadBoundaryError> {
        if !self.native_frontier().is_empty() {
            return Err(UnreadBoundaryError);
        }
        loop {
            let before = self.sessions.len();
            for row in self.native.values() {
                let beneath_parent = row.parent_id.is_some_and(|parent| {
                    self.sessions.contains(&parent)
                        && row.root_id != row.id
                        && self
                            .native
                            .get(&parent)
                            .is_none_or(|owning| owning.root_id == row.root_id)
                });
                if self.sessions.contains(&row.root_id) || beneath_parent {
                    self.sessions.insert(row.id);
                }
            }
            for association in &self.associations {
                if self.sessions.contains(&association.owner)
                    && !self.is_outside_native_subtree(association.child)
                {
                    self.sessions.insert(association.child);
                }
            }
            if self.sessions.len() == before {
                return Ok(());
            }
        }
    }

    fn is_outside_native_subtree(&self, candidate: SessionId) -> bool {
        let Some(viewed) = self.native.get(&self.viewed) else {
            return false;
        };
        let mut pending: BTreeSet<_> = [Some(viewed.root_id), viewed.parent_id]
            .into_iter()
            .flatten()
            .collect();
        let mut ancestors = BTreeSet::new();
        let mut outside_roots = BTreeSet::new();
        while let Some(id) = pending.pop_first() {
            if id == viewed.id || !ancestors.insert(id) {
                continue;
            }
            if let Some(row) = self.native.get(&id) {
                if row.root_id != viewed.root_id {
                    outside_roots.insert(row.root_id);
                }
                pending.extend([Some(row.root_id), row.parent_id].into_iter().flatten());
            }
        }
        let mut at = Some(candidate);
        let mut seen = BTreeSet::new();
        while let Some(id) = at {
            if id == viewed.id {
                return false;
            }
            if !seen.insert(id) {
                break;
            }
            at = self.native.get(&id).and_then(|row| row.parent_id);
        }
        seen.iter().any(|id| {
            ancestors.contains(id)
                || self
                    .native
                    .get(id)
                    .is_some_and(|row| outside_roots.contains(&row.root_id))
        })
    }
}

/// The session that owns grouped usage; descendant amounts may overlap later work in wall time.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum TurnCostOrigin {
    /// The viewed session's own usage.
    Own,
    /// A recorded descendant's own lifetime usage.
    Descendant,
}

/// One allocation's, origin's and actual iteration model's known priced subtotal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnCostGroup {
    /// The originating turn, or why the usage has none.
    pub allocation: TurnAllocation,
    /// Whether the usage is the viewed session's own or a descendant's.
    pub origin: TurnCostOrigin,
    /// The actual iteration-line model; null when absent, never a session headline.
    pub model: Option<Box<str>>,
    /// Known priced included usage, in nano-dollars.
    pub included_nano_usd: u64,
    /// Known priced overflow usage, in nano-dollars.
    pub overflow_nano_usd: u64,
    /// Known priced metered usage, in nano-dollars.
    pub metered_nano_usd: u64,
    /// Known priced usage with unknown billing kind, in nano-dollars.
    pub unknown_nano_usd: u64,
    /// Actual usage-line records with a known price, including zero.
    pub priced_line_count: u64,
    /// Actual usage-line records whose price is unknown.
    pub unpriced_line_count: u64,
}

/// `costs` grouped by allocation, origin and model, unattributed groups first.
///
/// The viewed session's own lines keep their captured turn, or without one say why: what a running
/// total counts past the session's calls never has one, and any other line has
/// [`UnattributedReason::MissingTurn`]. A descendant's lines take its `allocations` entry, or
/// [`UnattributedReason::MissingLaunchEvidence`] without one. Every amount and line count is kept.
pub fn turn_cost_groups(
    viewed: SessionId,
    costs: Vec<TurnCostRow>,
    allocations: &BTreeMap<SessionId, TurnAllocation>,
) -> Vec<TurnCostGroup> {
    let mut groups = BTreeMap::new();
    for row in costs {
        let (allocation, origin) =
            if row.session_id == viewed {
                let allocation = row.turn_id.map_or(
                    TurnAllocation::Unattributed(match row.source {
                        UsageSource::Recorded | UsageSource::WorkedOut => {
                            UnattributedReason::MissingTurn
                        }
                        UsageSource::Unexplained => UnattributedReason::Unexplained,
                        UsageSource::Unlisted => UnattributedReason::Unlisted,
                    }),
                    TurnAllocation::Turn,
                );
                (allocation, TurnCostOrigin::Own)
            } else {
                let allocation = allocations.get(&row.session_id).copied().unwrap_or(
                    TurnAllocation::Unattributed(UnattributedReason::MissingLaunchEvidence),
                );
                (allocation, TurnCostOrigin::Descendant)
            };
        // A null turn sorts first, so unattributed usage leads.
        let (turn, reason) = match allocation {
            TurnAllocation::Turn(turn) => (Some(turn), None),
            TurnAllocation::Unattributed(reason) => (None, Some(reason)),
        };
        let group = groups
            .entry((turn, row.model, origin, reason))
            .or_insert_with(|| TurnCostGroup {
                allocation,
                origin,
                model: None,
                included_nano_usd: 0,
                overflow_nano_usd: 0,
                metered_nano_usd: 0,
                unknown_nano_usd: 0,
                priced_line_count: 0,
                unpriced_line_count: 0,
            });
        group.included_nano_usd += row.included_nano_usd;
        group.overflow_nano_usd += row.overflow_nano_usd;
        group.metered_nano_usd += row.metered_nano_usd;
        group.unknown_nano_usd += row.unknown_nano_usd;
        group.priced_line_count += row.priced_line_count;
        group.unpriced_line_count += row.unpriced_line_count;
    }
    groups
        .into_iter()
        .map(|((_, model, _, _), mut group)| {
            group.model = model;
            group
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(n: u32) -> SessionId {
        format!("{n:032x}").parse().expect("a fixture session id")
    }

    fn event(n: u32) -> EventId {
        format!("{n:032x}").parse().expect("a fixture event id")
    }

    fn launch(owner: u32, child: u32, call: u32, turn: Option<u32>) -> ChildAssociation {
        ChildAssociation {
            owner: session(owner),
            child: session(child),
            evidence: AssociationEvidence::Launch {
                tool_call_id: event(call),
                turn_id: turn.map(event),
            },
        }
    }

    #[test]
    fn nested_launches_keep_the_originating_turn_and_exact_retries_count_once() {
        let first = launch(1, 2, 101, Some(11));
        let edges = [first.clone(), launch(2, 3, 102, Some(22)), first];
        assert_eq!(
            launch_turns(session(1), &[session(2), session(3), session(3)], &edges),
            BTreeMap::from([
                (session(2), TurnAllocation::Turn(event(11))),
                (session(3), TurnAllocation::Turn(event(11))),
            ])
        );
        assert_eq!(
            launch_turns(session(2), &[session(2), session(3)], &edges),
            BTreeMap::from([(session(3), TurnAllocation::Turn(event(22)))])
        );
    }

    // Ascending ids reach each child after its owner; descending ids reach the deepest child
    // first, so its walk up allocates the sessions above it before they are visited.
    #[test]
    fn a_three_edge_chain_keeps_the_originating_turn_whichever_session_is_reached_first() {
        for chain in [[1, 2, 3, 4], [9, 7, 4, 2]] {
            let edges: Vec<_> = chain
                .windows(2)
                .zip(100..)
                .map(|(pair, call)| launch(pair[0], pair[1], call, Some(10 * pair[0])))
                .collect();
            let [viewed, launched @ ..] = chain;
            assert_eq!(
                launch_turns(session(viewed), &launched.map(session), &edges),
                launched
                    .iter()
                    .map(|&child| (session(child), TurnAllocation::Turn(event(10 * viewed))))
                    .collect(),
                "{chain:?}"
            );
        }
    }

    #[test]
    fn unique_resume_and_nested_unproved_launches_stay_unattributed() {
        let edges = [
            ChildAssociation {
                owner: session(1),
                child: session(2),
                evidence: AssociationEvidence::Association {
                    tool_call_id: event(101),
                },
            },
            launch(2, 3, 102, Some(22)),
        ];
        let missing = TurnAllocation::Unattributed(UnattributedReason::MissingLaunchEvidence);
        assert_eq!(
            launch_turns(session(1), &[session(2), session(3)], &edges),
            BTreeMap::from([(session(2), missing), (session(3), missing)])
        );
    }

    #[test]
    fn competing_calls_even_on_the_same_turn_and_outside_owners_are_not_hidden() {
        let expected = TurnAllocation::Unattributed(UnattributedReason::AmbiguousPath);
        for extra in [launch(1, 2, 102, Some(11)), launch(9, 2, 103, Some(99))] {
            let edges = [launch(1, 2, 101, Some(11)), extra];
            assert_eq!(
                launch_turns(session(1), &[session(2)], &edges),
                BTreeMap::from([(session(2), expected)])
            );
        }
    }

    #[test]
    fn turnless_edges_and_cycles_never_acquire_a_launch_turn() {
        let edges = [
            launch(1, 2, 101, None),
            ChildAssociation {
                owner: session(1),
                child: session(3),
                evidence: AssociationEvidence::Delegate,
            },
            launch(4, 5, 104, Some(44)),
            launch(5, 4, 105, Some(55)),
            launch(5, 6, 106, Some(55)),
        ];
        let actual = launch_turns(
            session(1),
            &(2..=6).map(session).collect::<Vec<_>>(),
            &edges,
        );
        for id in [2, 3] {
            assert_eq!(
                actual[&session(id)],
                TurnAllocation::Unattributed(UnattributedReason::MissingTurn)
            );
        }
        for id in [4, 5, 6] {
            assert_eq!(
                actual[&session(id)],
                TurnAllocation::Unattributed(UnattributedReason::Cycle)
            );
        }
        let root_cycle = [launch(1, 2, 101, Some(11)), launch(2, 1, 102, Some(22))];
        assert_eq!(
            launch_turns(session(1), &[session(2)], &root_cycle),
            BTreeMap::from([(
                session(2),
                TurnAllocation::Unattributed(UnattributedReason::Cycle)
            )])
        );
    }

    fn native(id: u32, root: u32, parent: Option<u32>) -> CostSessionRow {
        CostSessionRow {
            id: session(id),
            root_id: session(root),
            parent_id: parent.map(session),
            spawned_by: None,
        }
    }

    #[test]
    fn child_scope_keeps_recorded_descendants_without_ancestors_siblings_or_fork_roots() {
        let mut scope = CostScope {
            viewed: session(2),
            sessions: BTreeSet::from([session(2)]),
            // Every session the fixtures name has had its boundary read.
            boundary_read: (1..=99).map(session).collect(),
            native: [
                native(1, 1, None),
                native(2, 1, Some(1)),
                native(3, 1, Some(2)),
                native(4, 1, Some(1)),
                native(5, 5, Some(2)),
                native(6, 1, Some(99)),
                native(8, 7, None),
            ]
            .into_iter()
            .map(|row| (row.id, row))
            .collect(),
            associations: [
                ChildAssociation {
                    owner: session(1),
                    child: session(2),
                    evidence: AssociationEvidence::Delegate,
                },
                ChildAssociation {
                    owner: session(2),
                    child: session(1),
                    evidence: AssociationEvidence::Delegate,
                },
                ChildAssociation {
                    owner: session(2),
                    child: session(4),
                    evidence: AssociationEvidence::Delegate,
                },
                ChildAssociation {
                    owner: session(9),
                    child: session(2),
                    evidence: AssociationEvidence::Delegate,
                },
                ChildAssociation {
                    owner: session(2),
                    child: session(7),
                    evidence: AssociationEvidence::Delegate,
                },
            ]
            .into_iter()
            .collect(),
        };
        scope.expand().expect("the boundary is read");
        assert_eq!(scope.sessions, [2, 3, 7, 8].map(session).into());
        assert!(
            !scope.sessions.contains(&session(9)),
            "reverse owner only validates allocation"
        );

        scope.viewed = session(1);
        scope.sessions = BTreeSet::from([session(1)]);
        scope.expand().expect("the boundary is read");
        assert_eq!(
            scope.sessions,
            [1, 2, 3, 4, 6, 7, 8].map(session).into(),
            "a recorded root includes its native orphan, while the fork roots its own tree"
        );
    }

    #[test]
    fn fork_scope_rejects_ancestors_and_cousins_but_retains_associated_trees() {
        let mut scope = CostScope {
            viewed: session(5),
            sessions: BTreeSet::from([session(5)]),
            // Every session the fixtures name has had its boundary read.
            boundary_read: (1..=99).map(session).collect(),
            native: [
                native(1, 1, None),
                native(2, 1, Some(1)),
                native(3, 1, Some(1)),
                native(5, 5, Some(2)),
                native(6, 5, Some(5)),
                native(7, 7, None),
                native(8, 7, Some(7)),
                native(9, 9, Some(3)),
            ]
            .into_iter()
            .map(|row| (row.id, row))
            .collect(),
            associations: [1, 2, 3, 7, 9, 10]
                .map(|id| ChildAssociation {
                    owner: session(5),
                    child: session(id),
                    evidence: AssociationEvidence::Delegate,
                })
                .into(),
        };
        scope.expand().expect("the boundary is read");
        assert_eq!(
            scope.sessions,
            [5, 6, 7, 8, 10].map(session).into(),
            "a fork excludes its native ancestors and cousins, not associated trees or missing facts"
        );
    }

    #[test]
    fn a_scope_expands_only_once_its_boundary_is_read() {
        let mut scope = CostScope::new(session(5));
        scope.add_native(vec![native(5, 5, Some(2))]);
        assert_eq!(scope.native_frontier(), [session(2)]);
        assert_eq!(scope.expand(), Err(UnreadBoundaryError));
        scope.add_boundary(&[session(2)], Vec::new());
        assert_eq!(scope.native_frontier(), []);
        assert_eq!(scope.expand(), Ok(()));
    }

    #[test]
    fn fork_scope_rejects_its_recorded_parent_before_parent_metadata_is_available() {
        let mut scope = CostScope {
            viewed: session(5),
            sessions: BTreeSet::from([session(5)]),
            // Every session the fixtures name has had its boundary read.
            boundary_read: (1..=99).map(session).collect(),
            native: [(session(5), native(5, 5, Some(2)))].into(),
            associations: [ChildAssociation {
                owner: session(5),
                child: session(2),
                evidence: AssociationEvidence::Delegate,
            }]
            .into(),
        };
        scope.expand().expect("the boundary is read");
        assert_eq!(scope.sessions, [session(5)].into());
    }

    fn cost(
        owner: u32,
        turn: Option<u32>,
        model: Option<&str>,
        amounts: [u64; 4],
        prices: [u64; 2],
    ) -> TurnCostRow {
        TurnCostRow {
            session_id: session(owner),
            turn_id: turn.map(event),
            model: model.map(Box::from),
            included_nano_usd: amounts[0],
            overflow_nano_usd: amounts[1],
            metered_nano_usd: amounts[2],
            unknown_nano_usd: amounts[3],
            priced_line_count: prices[0],
            unpriced_line_count: prices[1],
            source: UsageSource::Recorded,
        }
    }

    #[test]
    fn what_a_running_total_counts_past_the_calls_says_so_instead_of_lacking_a_turn() {
        let of = |source: UsageSource| TurnCostRow {
            source,
            ..cost(1, None, Some("model"), [0, 0, 1, 0], [1, 0])
        };
        let groups = turn_cost_groups(
            session(1),
            UsageSource::ALL.iter().copied().map(of).collect(),
            &BTreeMap::new(),
        );
        assert_eq!(
            groups
                .iter()
                .map(|group| (group.allocation, group.priced_line_count))
                .collect::<Vec<_>>(),
            [
                (UnattributedReason::MissingTurn, 2),
                (UnattributedReason::Unlisted, 1),
                (UnattributedReason::Unexplained, 1),
            ]
            .map(|(reason, lines)| (TurnAllocation::Unattributed(reason), lines))
        );
    }

    #[test]
    fn allocation_conserves_billing_and_actual_line_coverage_including_unknown_and_zero() {
        let allocations = BTreeMap::from([
            (session(2), TurnAllocation::Turn(event(11))),
            (
                session(3),
                TurnAllocation::Unattributed(UnattributedReason::MissingLaunchEvidence),
            ),
            (
                session(4),
                TurnAllocation::Unattributed(UnattributedReason::AmbiguousPath),
            ),
        ]);
        let groups = turn_cost_groups(
            session(1),
            vec![
                cost(1, Some(11), Some("own-model"), [10, 20, 30, 40], [2, 1]),
                cost(1, None, None, [0, 0, 0, 0], [1, 0]),
                cost(2, Some(999), Some("iteration-a"), [1, 2, 3, 4], [1, 0]),
                cost(2, Some(1000), Some("iteration-b"), [0, 0, 0, 0], [0, 2]),
                cost(3, Some(12), Some("iteration-a"), [5, 6, 7, 8], [1, 1]),
                cost(4, Some(13), Some("iteration-a"), [9, 10, 11, 12], [1, 0]),
            ],
            &allocations,
        );
        let unattributed = TurnAllocation::Unattributed;
        assert_eq!(
            groups
                .iter()
                .map(|group| (group.allocation, group.origin, group.model.as_deref()))
                .collect::<Vec<_>>(),
            [
                (
                    unattributed(UnattributedReason::MissingTurn),
                    TurnCostOrigin::Own,
                    None
                ),
                (
                    unattributed(UnattributedReason::MissingLaunchEvidence),
                    TurnCostOrigin::Descendant,
                    Some("iteration-a")
                ),
                (
                    unattributed(UnattributedReason::AmbiguousPath),
                    TurnCostOrigin::Descendant,
                    Some("iteration-a")
                ),
                (
                    TurnAllocation::Turn(event(11)),
                    TurnCostOrigin::Descendant,
                    Some("iteration-a")
                ),
                (
                    TurnAllocation::Turn(event(11)),
                    TurnCostOrigin::Descendant,
                    Some("iteration-b")
                ),
                (
                    TurnAllocation::Turn(event(11)),
                    TurnCostOrigin::Own,
                    Some("own-model")
                ),
            ],
            "unattributed usage first, then by turn, model and origin"
        );
        let zero = groups
            .iter()
            .find(|group| {
                group.origin == TurnCostOrigin::Own
                    && group.allocation
                        == TurnAllocation::Unattributed(UnattributedReason::MissingTurn)
            })
            .expect("own unknown turn");
        assert_eq!((zero.priced_line_count, zero.unpriced_line_count), (1, 0));
        assert_eq!(zero.model, None);
        let allocated = groups
            .iter()
            .find(|group| group.model.as_deref() == Some("iteration-b"))
            .expect("actual iteration model");
        assert_eq!(allocated.allocation, TurnAllocation::Turn(event(11)));
        assert_eq!(
            (allocated.priced_line_count, allocated.unpriced_line_count),
            (0, 2)
        );
        assert_eq!(
            groups
                .iter()
                .filter(|group| group.origin == TurnCostOrigin::Descendant
                    && matches!(group.allocation, TurnAllocation::Unattributed(_)))
                .count(),
            2
        );
        let total = |amount: fn(&TurnCostGroup) -> u64| groups.iter().map(amount).sum::<u64>();
        assert_eq!(total(|group| group.included_nano_usd), 25);
        assert_eq!(total(|group| group.overflow_nano_usd), 38);
        assert_eq!(total(|group| group.metered_nano_usd), 51);
        assert_eq!(total(|group| group.unknown_nano_usd), 64);
        assert_eq!(total(|group| group.priced_line_count), 6);
        assert_eq!(total(|group| group.unpriced_line_count), 4);
    }
}
