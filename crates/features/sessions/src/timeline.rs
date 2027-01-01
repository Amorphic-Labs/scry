//! A session's timeline: its steps from every step table, by start, and what each of its model
//! calls cost.

use chrono::{DateTime, Utc};
use scry_count::TokenBucket;
use scry_query::{
    BillingKind, CompiledQuery, Param, ParamValue, TenantCondition, priced_session_call_lines_sql,
    shown_step_facts_sql, stored_session_steps_sql,
};
use scry_schema::{
    CompactionTrigger, DecisionSource, EventId, HookEvent, PermissionDecision, ServiceTier,
    SessionId, Speed, StepStatus, TenantId, ToolCategory, ToolKind, TurnStarter, WaitKind,
};
use serde::Deserialize;

use crate::cursor::Cursor;
use crate::facts::SESSION_SQL;

/// One step of a session: the step header every step table shares, and its kind's facts.
// No `deny_unknown_fields`: serde can't combine it with `flatten`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct StepRow {
    /// The step.
    pub id: EventId,
    /// Its native record's timestamp, independent of the displayed start/end span.
    pub ts: DateTime<Utc>,
    /// Its turn; null for a turn and for a step outside every turn.
    pub turn_id: Option<EventId>,
    /// The step containing it, when its record or the linking stage names one.
    pub parent_id: Option<EventId>,
    /// When it started.
    pub start: DateTime<Utc>,
    /// When it ended: its latest end fact's end, else its own row's, or for a superseded turn the
    /// next turn's start; null when no record says.
    pub end: Option<DateTime<Utc>>,
    /// How it ended: its latest end fact's status, else its own row's, or `superseded` for a turn
    /// with no end of its own that a later turn of its session followed.
    pub status: StepStatus,
    /// What kind of step it is, with that kind's facts.
    #[serde(flatten)]
    pub facts: StepFacts,
}

/// A step's kind, with the facts only that kind has.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StepFacts {
    /// A turn.
    Turn {
        /// Who started it; null when the harness doesn't say.
        started_by: Option<TurnStarter>,
        /// Codex's time to first token from its latest end fact, in milliseconds.
        codex_ttft_ms: Option<u64>,
        /// The model selected at turn start, even when individual calls aren't available.
        requested_model: Option<String>,
        /// The turn ledger's full input, including cache reads and writes.
        reported_input_tokens: Option<u64>,
        /// The turn ledger's output, including reasoning.
        reported_output_tokens: Option<u64>,
    },
    /// A model call, or an OTel facet counted as one (`calls_sql`).
    LlmCall {
        /// The model asked for.
        requested_model: Option<String>,
        /// The model that answered; null for a facet.
        served_model: Option<String>,
        /// The cost its OTel facet reported, in nano-dollars.
        cost_reported_nano_usd: Option<u64>,
        /// Its OTel facet's time to first token, in milliseconds.
        ttft_ms: Option<u64>,
        /// Why the model stopped, from its latest Claude Code end fact.
        stop_reason: Option<String>,
        /// Its failed attempts: the attempts an `attempt_of` link names it the call of.
        failed_attempt_count: u64,
    },
    /// A tool call.
    ToolCall {
        /// The tool's name.
        name: String,
        /// What runs it.
        tool_kind: ToolKind,
        /// What it does; null when its harness doesn't declare the tool.
        category: Option<ToolCategory>,
        /// Its MCP server.
        server: Option<String>,
        /// How its permission was decided, as the harness wrote it, from its decision facet's
        /// latest row.
        permission_decision: Option<PermissionDecision>,
        /// Who decided it.
        decision_source: Option<DecisionSource>,
        /// A shell command's exit code: its Codex item facet's, else its latest end fact's.
        exit_code: Option<i64>,
        /// Its result's size in bytes: its latest end fact's, else its Codex item facet's.
        result_size_bytes: Option<u64>,
        /// The session it started: its Codex item facet's, else its latest end fact's.
        spawned_session_id: Option<SessionId>,
        /// Whether Codex reports the tool ran, from its OTel facet; null for an inner command.
        codex_has_run: Option<bool>,
        /// A shell command's stages that name a program, in source order.
        shell_stages: Vec<ShellStageRow>,
    },
    /// A wait on a person.
    Wait {
        /// What it waited for.
        wait_kind: WaitKind,
        /// The decision its latest end fact records.
        permission_decision: Option<PermissionDecision>,
        /// Who made that decision.
        decision_source: Option<DecisionSource>,
    },
    /// A hook run.
    HookRun {
        /// The hook event.
        event: HookEvent,
        /// The command it ran.
        command: Option<String>,
        /// Its exit code.
        exit_code: Option<i64>,
    },
    /// A compaction.
    Compaction {
        /// What started it; null when the harness doesn't say (Codex).
        trigger: Option<CompactionTrigger>,
        /// The context's tokens before it.
        tokens_before: Option<u64>,
        /// The context's tokens after it: the harness's count, else its estimate.
        tokens_after: Option<u64>,
        /// Whether `tokens_after` is the harness's estimate.
        is_tokens_after_estimated: bool,
    },
}

/// One stage of a shell pipeline.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellStageRow {
    /// The program.
    pub program: String,
    /// Its subcommand, for a program on the declared list.
    pub subcommand: Option<String>,
}

/// One page of `tenant`'s session `session`'s own steps, its child sessions' apart, by start
/// then id, starting after `after`, at most `limit` of them.
///
/// The steps are those the session's newest batch stored, and none before its first.
pub fn step_page(
    tenant: TenantId,
    session: SessionId,
    after: Option<Cursor>,
    limit: u32,
) -> CompiledQuery<StepRow> {
    let facts = shown_step_facts_sql();
    let sql = format!(
        "SELECT kind, lower(hex(event_id)) AS id, step_ts AS ts, lower(hex(step_turn_id)) AS turn_id, \
            lower(hex(step_parent_id)) AS parent_id, step_start AS start, step_end AS end, \
            step_status AS status, {shown_facts} \
         FROM (SELECT kind, event_id, ts AS step_ts, turn_id AS step_turn_id, parent_id AS step_parent_id, \
                start AS step_start, end AS step_end, status AS step_status, {stored_facts} \
            FROM {steps}) \
         WHERE NOT {{has_after:Bool}} OR (step_start, event_id) > \
            (fromUnixTimestamp64Nano({{after_start:Int64}}, 'UTC'), \
             toFixedString(unhex({{after_id:String}}), 16)) \
         ORDER BY step_start, event_id LIMIT {{limit:UInt32}}",
        shown_facts = facts.shown,
        stored_facts = facts.stored,
        steps = stored_session_steps_sql(TenantCondition::Bound, &format!("({SESSION_SQL})")),
    );
    CompiledQuery::new(
        sql,
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
            Param::new("has_after", ParamValue::Bool(after.is_some())),
            Param::new(
                "after_start",
                ParamValue::Instant(after.map_or(DateTime::UNIX_EPOCH, |cursor| cursor.at)),
            ),
            Param::new(
                "after_id",
                ParamValue::Text(after.map_or_default(|cursor| cursor.id.to_string())),
            ),
            Param::new("limit", ParamValue::UInt32(limit)),
        ],
    )
}

/// One model call's priced lines summed.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallCostRow {
    /// The call.
    pub id: EventId,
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
    /// Its estimated cost when it bills as `included`, in nano-dollars.
    pub included_nano_usd: u64,
    /// When it bills as `overflow`.
    pub overflow_nano_usd: u64,
    /// When it bills as `metered`.
    pub metered_nano_usd: u64,
    /// When it bills as `unknown`.
    pub unknown_nano_usd: u64,
    /// Lines excluded from the estimate because all counts or a required rate are missing.
    /// Counts one when the pricing read missed the call.
    pub unpriced_line_count: u64,
    /// The call's measured duration from its OTel facet or sampling span, in milliseconds.
    /// Absent without a measurement or when the pricing read missed the call.
    pub duration_ms: Option<u64>,
    /// The speed it ran at, else the one it requested; null when unknown.
    pub speed: Option<Speed>,
    /// Its service tier; null when unknown.
    pub service_tier: Option<ServiceTier>,
}

impl CallCostRow {
    /// A call the pricing read didn't see, such as one stored after it ran: no tokens, and its
    /// one line counted unpriced, so its cost reads as unknown rather than zero.
    pub const fn unpriced(id: EventId) -> Self {
        Self {
            id,
            input_uncached: 0,
            cache_read: 0,
            cache_write_5m: 0,
            cache_write_1h: 0,
            cache_write_unspecified: 0,
            output: 0,
            included_nano_usd: 0,
            overflow_nano_usd: 0,
            metered_nano_usd: 0,
            unknown_nano_usd: 0,
            unpriced_line_count: 1,
            duration_ms: None,
            speed: None,
            service_tier: None,
        }
    }
}

/// The priced lines of each model call of `tenant`'s session `session`, its child sessions'
/// apart, summed per call, by call; a call counted from its OTel facet included.
pub fn call_costs(tenant: TenantId, session: SessionId) -> CompiledQuery<CallCostRow> {
    let tokens = TokenBucket::usage_columns()
        .map(|bucket| format!("sum(ifNull({bucket}, 0)) AS {bucket}"))
        .collect::<Vec<_>>()
        .join(", ");
    let costs = BillingKind::ALL
        .map(|kind| {
            let kind = kind.as_str();
            format!(
                "sumIf(ifNull(cost_estimated_nano_usd, 0), billing_kind = '{kind}') AS {kind}_nano_usd"
            )
        })
        .join(", ");
    let sums = TokenBucket::usage_columns()
        .map(str::to_owned)
        .chain(BillingKind::ALL.map(|kind| format!("{}_nano_usd", kind.as_str())))
        .collect::<Vec<_>>()
        .join(", ");
    // Each token sum takes its column's own name, which would shadow the lines' column, so the
    // lines group first. No person: each person read is a round trip to Postgres's people.
    let sql = format!(
        "SELECT lower(hex(priced_call)) AS id, {sums}, unpriced_line_count, call_duration AS duration_ms, \
            nullIf(call_speed, '') AS speed, nullIf(call_service_tier, '') AS service_tier \
         FROM (SELECT llm_call_id AS priced_call, {tokens}, {costs}, \
                countIf(cost_estimated_nano_usd IS NULL) AS unpriced_line_count, \
                any(duration_ms) AS call_duration, \
                any(speed) AS call_speed, any(service_tier) AS call_service_tier \
            FROM {lines} GROUP BY priced_call) \
         ORDER BY id",
        lines = priced_session_call_lines_sql(&format!("({SESSION_SQL})")),
    );
    CompiledQuery::new(
        sql,
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
        ],
    )
}
