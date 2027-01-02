//! What scry knows about the sessions of some trees: each one's header (who, where, when, how
//! it ended), its counts, its artifacts, its tokens and cost, and the normalizer versions that
//! wrote it.
//!
//! The link loop's `core.session_facts` consumer stores each session's header, counts,
//! artifacts, tokens and cost, priced at the prices in force, as one row with
//! [`session_facts_insert_sql`], and a tree's reads take its sessions' rows by their stored root,
//! as the session list takes its roots from them. A price edit stores the rows again
//! ([`stale_session_facts_sql`]); a read resolves the people, so a people edit needs no relink.

use chrono::{DateTime, Utc};
use scry_count::TokenBucket;
use scry_query::{
    AccountKind, BillingKind, CompiledQuery, LONG_PROMPT_ABOVE_SQL, NEWEST_ROW_ORDER, Param,
    ParamValue, PersonColumns, TENANT_PARAM_SQL, TenantCondition, antigravity_summary_order_sql,
    codex_tool_call_facets_sql, host_names_sql, is_call_sql, person_sql, price_digest_sql,
    priced_rows_sql, project_params, project_sql, session_titles_sql,
    stored_session_call_lines_sql, tool_call_status_sql, wait_ends_sql, wait_links_sql,
};
use scry_schema::{
    ANTIGRAVITY_WORKSPACE_EVENT_KIND, ARTIFACT_ROLE_ATTRIBUTE, Artifact, ArtifactKind,
    ArtifactRole, CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE, CoreTable, EventId,
    GIT_REPOSITORY_URL_EVENT_KIND, HarnessKind, PR_CREATE_STAGE, Relation, SESSION_FACT_COLUMNS,
    SESSION_FACT_TABLE, SessionId, StepStatus, TenantId,
};
use serde::Deserialize;

use crate::tree::{
    RESOLVED_ROOT_SQL, ROOT_IDS_SQL, linked_roots_sql, root_ids_param, session_rows_sql,
};

/// The core tables whose rows change a session's facts, as [`session_facts_insert_sql`] reads
/// them, the session's end fact included.
///
/// The rule also reads `core_link`, whose `root_session` and `end_of` batches queue their session
/// themselves.
pub const SESSION_FACTS_READS: [CoreTable; 22] = [
    CoreTable::Session,
    CoreTable::SessionBilling,
    CoreTable::SessionHook,
    CoreTable::SessionEnd,
    CoreTable::SessionOrchestrator,
    CoreTable::SessionEvent,
    CoreTable::Turn,
    CoreTable::LlmCall,
    CoreTable::LlmCallOtel,
    CoreTable::CodexTurnCost,
    CoreTable::ToolCall,
    CoreTable::ToolCallEnd,
    CoreTable::ToolCallShell,
    CoreTable::CodexToolCallItem,
    CoreTable::CodexToolCallCell,
    CoreTable::Error,
    CoreTable::Wait,
    CoreTable::WaitEnd,
    CoreTable::Compaction,
    CoreTable::HookRun,
    CoreTable::Message,
    CoreTable::Artifact,
];

/// The `INSERT` that stores the facts of each of `sessions` as one row of `core_session_fact`, of
/// the tenant the `tenant_id` parameter binds, versioned by the `generation` parameter under the
/// `linker_version` one.
///
/// `sessions` is an array of session ids, such as scry-query's `SESSIONS_PARAM_SQL`.
/// A row is the session's header, step counts, artifacts, and call facts with their tokens and
/// cost at the prices in force, over its whole life, and the digest of the price catalog that
/// priced it. A session with no session row, its harness's or a Codex billing facet standing in
/// for one, gets a deleted row, so a session whose rows are gone reads as absent.
pub fn session_facts_insert_sql(sessions: &str) -> String {
    let columns = SESSION_FACT_COLUMNS
        .iter()
        .map(|column| column.name)
        .collect::<Vec<_>>()
        .join(", ");
    let header_columns = [
        "root_session_id",
        "parent_session_id",
        "harness",
        "harness_version",
        "entrypoint",
        "cwd",
        "git_branch",
        "codex_git_commit",
        "git_repository_url",
        "relation",
        "spawned_by",
        "is_background",
        "start",
        "end",
        "end_status",
        "end_reason",
        "title",
        "orchestrator",
        "orchestrator_thread_title",
        "orchestrator_worktree",
        "orchestrator_branch",
    ]
    .map(|column| format!("header.{column} AS {column}"))
    .join(", ");
    let step_columns = [
        "turn_count",
        "harness_turn_count",
        "tool_call_count",
        "failed_tool_call_count",
        "denied_tool_call_count",
        "error_count",
        "retryable_error_count",
        "wait_count",
        "wait_ms",
        "compaction_count",
        "hook_run_count",
        "cost_reported_nano_usd",
        "account_emails",
        "last_activity_at",
    ]
    .map(|column| format!("steps.{column} AS {column}"))
    .join(", ");
    let priced_columns = TokenBucket::usage_columns()
        .map(str::to_owned)
        .chain(BillingKind::ALL.map(|kind| format!("{}_nano_usd", kind.as_str())))
        .chain([
            "unpriced_line_count".to_owned(),
            "context_window_tokens".to_owned(),
        ])
        .map(|column| format!("priced.{column} AS {column}"))
        .collect::<Vec<_>>()
        .join(", ");
    // The `INSERT` maps columns by position, so the outer `SELECT` lists them as the table's
    // columns, by name from the inner one. A join that finds no row leaves its columns' defaults.
    format!(
        "INSERT INTO {SESSION_FACT_TABLE} ({columns}) \
         SELECT {columns} FROM ( \
         SELECT {{tenant_id:UUID}} AS tenant_id, stored.event_id AS session_id, \
            {{linker_version:UInt32}} AS linker_version, {{generation:UInt64}} AS generation, \
            now64(9, 'UTC') AS settled_at, toUInt8(NOT header.has_row) AS is_deleted, \
            {header_columns}, {step_columns}, published.artifacts AS artifacts, \
            calls.llm_call_count AS llm_call_count, calls.models AS models, \
            calls.accounts AS accounts, calls.installs AS installs, \
            calls.identities AS identities, \
            calls.context_peak_tokens AS context_peak_tokens, {priced_columns}, \
            {price_digest} AS price_digest \
         FROM (SELECT arrayJoin({sessions}) AS event_id) AS stored \
         LEFT JOIN {header} AS header ON header.event_id = stored.event_id \
         LEFT JOIN {steps} AS steps ON steps.id = stored.event_id \
         LEFT JOIN {artifacts} AS published ON published.publisher = stored.event_id \
         LEFT JOIN {calls} AS calls ON calls.called_session = stored.event_id \
         LEFT JOIN {priced} AS priced ON priced.priced_session = stored.event_id)",
        header = header_sql(sessions),
        price_digest = price_digest_sql(),
        steps = steps_sql(sessions),
        artifacts = artifacts_sql(sessions),
        calls = call_facts_sql(sessions),
        priced = priced_costs_sql(sessions),
    )
}

/// The model calls of each of `sessions`, a subquery of `event_id`s, of the tenant the
/// `tenant_id` placeholder binds, keyed `called_session`, from their stored call lines: the calls,
/// the models they ran, the most-used first, the accounts they billed, apart from the harness
/// installs that ran them on no login, the identities that name whose they are, and the largest
/// input one call sent.
fn call_facts_sql(sessions: &str) -> String {
    // A call has a line per Claude Code iteration, each repeating its model, so the models rank by
    // their calls, then by name.
    format!(
        "(SELECT session_id AS called_session, \
            uniqExactIf(llm_call_id, {is_call}) AS llm_call_count, \
            arrayMap(model -> model.1, arraySort(model -> (-toInt64(model.2), model.1), \
                CAST(uniqExactMapIf(map(call_model, llm_call_id), {is_call}), \
                    'Array(Tuple(String, UInt64))'))) \
                AS models, \
            arraySort(groupUniqArrayIf(account, account_kind = '{login}')) AS accounts, \
            arraySort(groupUniqArrayIf(account, account_kind = '{install}')) AS installs, \
            arraySort(groupUniqArray((scry_person, account, user_email, toString(host)))) \
                AS identities, \
            toNullable(max(call_prompt_tokens)) AS context_peak_tokens \
         FROM {lines} GROUP BY called_session)",
        login = AccountKind::Login.as_str(),
        install = AccountKind::Install.as_str(),
        is_call = is_call_sql("source"),
        lines = stored_session_call_lines_sql(sessions),
    )
}

/// The stored call lines of each of `sessions`, a subquery of `event_id`s, of the tenant the
/// `tenant_id` placeholder binds, priced at the prices in force and summed per session, keyed
/// `priced_session`: their five token sums, estimated cost per billing kind, the lines missing all
/// counts or a required rate (`unpriced_line_count`), and the context window of the line with the
/// largest input.
///
/// The lines are priced in groups, one per price key: what a line's price depends on, its billing
/// kind, model, service tier, speed, region and day, its prompt band ([`prompt_band_sql`]), and
/// which of its buckets hold tokens, which decides whether a missing price leaves the line
/// unpriced. Each group's cost is rounded once to the nano-dollar.
fn priced_costs_sql(sessions: &str) -> String {
    let buckets = TokenBucket::ALL.map(TokenBucket::as_str);
    let mask = buckets
        .iter()
        .enumerate()
        .map(|(bit, bucket)| format!("(ifNull({bucket}, 0) > 0) * {}", 1 << bit))
        .collect::<Vec<_>>()
        .join(" + ");
    // A line's tokens are summed under a name of their own, since a `SELECT` alias shadows the
    // column it names in every expression that reads it.
    let tokens = buckets
        .map(|bucket| format!("{bucket} AS line_{bucket}"))
        .join(", ");
    // A line without any counts has the same bucket mask as a known zero. Price them apart.
    let group_sums = buckets
        .map(|bucket| format!("sumOrNull(line_{bucket}) AS {bucket}"))
        .join(", ");
    // A group's largest input is its lines' largest call's, so the session's largest input is in
    // the group with the largest.
    let groups = format!(
        "SELECT grouped_session, billing_kind, line_model AS model, service_tier, speed, region, \
            toDateTime64(day, 9, 'UTC') AS ts, prompt_band, count() AS line_count, {group_sums}, \
            sumOrNull(line_unspecified) AS cache_write_unspecified, max(call_prompt_tokens) AS peak_prompt_tokens \
         FROM (SELECT session_id AS grouped_session, billing_kind, line_model, service_tier, \
                speed, region, toDate(ts) AS day, {band} AS prompt_band, \
                {mask} AS bucket_mask, isNull(coalesce({counts})) AS missing_counts, \
                {tokens}, cache_write_unspecified AS line_unspecified, \
                ifNull(cache_write_unspecified, 0) > 0 AS unknown_lifetime, call_prompt_tokens \
            FROM {lines}) \
         GROUP BY grouped_session, billing_kind, line_model, service_tier, speed, region, day, \
            prompt_band, bucket_mask, missing_counts, unknown_lifetime",
        counts = buckets.join(", "),
        band = prompt_band_sql(),
        lines = stored_session_call_lines_sql(sessions),
    );
    let sums = TokenBucket::usage_columns()
        .map(|bucket| format!("sum(ifNull({bucket}, 0)) AS {bucket}"))
        .collect::<Vec<_>>()
        .join(", ");
    let costs = BillingKind::ALL
        .map(|kind| {
            let kind = kind.as_str();
            format!("sumIf(ifNull(cost_estimated_nano_usd, 0), billing_kind = '{kind}') AS {kind}_nano_usd")
        })
        .join(", ");
    // `argMax` skips a null value, so the window rides in a tuple. Groups whose largest inputs
    // tie keep the largest window, so a session of two models' equal peaks reads one window.
    format!(
        "(SELECT grouped_session AS priced_session, {sums}, {costs}, \
            sumIf(line_count, cost_estimated_nano_usd IS NULL) AS unpriced_line_count, \
            tupleElement(argMax(tuple(context_window_tokens), \
                (peak_prompt_tokens, ifNull(context_window_tokens, 0))), 1) \
                AS context_window_tokens \
         FROM {priced} GROUP BY priced_session)",
        priced = priced_rows_sql(&groups, &prompt_tier_sql()),
    )
}

/// A stored call line's prompt band: how many of the long-prompt thresholds the models hold
/// ([`PROMPT_THRESHOLDS_SQL`]) its input side passes, none for a line of more than one call. A cost group finds its prompt tier from its
/// band and its priced model's threshold ([`prompt_tier_sql`]), since the priced model, and so its
/// threshold, is known only once the group is priced.
fn prompt_band_sql() -> String {
    format!(
        "toUInt8({is_call} * arrayCount(threshold -> ifNull(input_uncached, 0) \
            + ifNull(cache_read, 0) + ifNull(cache_write_5m, 0) + ifNull(cache_write_1h, 0) \
            + ifNull(cache_write_unspecified, 0) > threshold, \
            {PROMPT_THRESHOLDS_SQL}))",
        is_call = is_call_sql("source"),
    )
}

/// The stored sessions priced at another price catalog than the dictionaries hold now
/// ([`price_digest_sql`]).
///
/// The consumer stores them again after a price edit and at startup. Columns `tenant` and
/// `session`, by tenant then session.
pub fn stale_session_facts_sql() -> String {
    format!(
        "SELECT toString(tenant_id) AS tenant, lower(hex(session_id)) AS session \
         FROM {SESSION_FACT_TABLE} FINAL WHERE price_digest != {price_digest} \
         ORDER BY tenant, session",
        price_digest = price_digest_sql(),
    )
}

/// Every long-prompt threshold the models hold, on any day, smallest first: the thresholds a
/// call line's prompt band counts.
const PROMPT_THRESHOLDS_SQL: &str = "(SELECT arraySort(groupUniqArray(\
    assumeNotNull(long_prompt_above_tokens))) FROM dictionary('dict_models') \
    WHERE long_prompt_above_tokens IS NOT NULL)";

/// The prompt tier of a priced cost group: `long` when its band passes its priced model's
/// threshold, as a line's input side would ([`priced_rows_sql`]'s `prompt_tier`), else `base`.
fn prompt_tier_sql() -> String {
    format!(
        "if(indexOf({PROMPT_THRESHOLDS_SQL}, ifNull({LONG_PROMPT_ABOVE_SQL}, 0)) \
            BETWEEN 1 AND prompt_band, 'long', 'base')"
    )
}

/// The header of each of `sessions`, a subquery of `event_id`s, of the tenant the `tenant_id`
/// placeholder binds, keyed `event_id`, with `has_row`: one row per session with a session row.
fn header_sql(sessions: &str) -> String {
    let of_sessions = format!("event_id IN {sessions}");
    // A marked copy can date a fork's session row to the original. Use the first new
    // message in file order, even if the clock went back, else the earliest known time.
    // Each joined column is nullable, so a session with no fact reads null, not a default.
    format!(
        "(SELECT session.event_id AS event_id, true AS has_row, session.harness AS harness, \
            nullIf(session.harness_version, '') AS harness_version, \
            session.entrypoint AS entrypoint, coalesce(session.cwd, workspace.folder) AS cwd, \
            session.git_branch AS git_branch, session.codex_git_commit AS codex_git_commit, \
            coalesce(session.git_repository_url, remote.remote_url) AS git_repository_url, \
            session.parent_session_id AS parent_session_id, \
            {RESOLVED_ROOT_SQL} AS root_session_id, \
            session.relation AS relation, \
            coalesce(session.spawned_by, launch.launch_call) AS spawned_by, \
            session.is_background AS is_background, \
            coalesce(fork.first_message, session.start) AS start, \
            ending.ended_at AS end, ending.status AS end_status, ending.reason AS end_reason, \
            named.ranked_title AS title, \
            orchestrated.orchestrator AS orchestrator, \
            orchestrated.thread_title AS orchestrator_thread_title, \
            orchestrated.worktree AS orchestrator_worktree, \
            orchestrated.branch AS orchestrator_branch \
         FROM (SELECT event_id, min(ts) AS start, any(harness) AS harness, \
                argMin(harness_version, ts) AS harness_version, any(entrypoint) AS entrypoint, \
                any(cwd) AS cwd, any(git_branch) AS git_branch, \
                any(codex_git_commit) AS codex_git_commit, \
                any(git_repository_url) AS git_repository_url, \
                any(parent_session_id) AS parent_session_id, any(root_session_id) AS named_root, \
                any(relation) AS relation, \
                any(spawned_by) AS spawned_by, min(is_background) AS is_background \
            FROM {rows} GROUP BY event_id) AS session \
         LEFT JOIN {linked} AS linked ON linked.linked_session = session.event_id \
         LEFT JOIN (SELECT session_id AS fork_id, \
            toNullable(argMin(ts, (isNull(source_offset), ifNull(source_offset, 0), ts))) AS first_message \
            FROM core_message WHERE {TENANT_PARAM_SQL} AND session_id IN (\
                SELECT event_id FROM core_session WHERE {TENANT_PARAM_SQL} AND {of_sessions} \
                AND stream = 'claude-code.transcript' AND relation = '{fork}') \
            GROUP BY fork_id) AS fork ON fork.fork_id = session.event_id \
         LEFT JOIN {ends} AS ending ON ending.ended_id = session.event_id \
         LEFT JOIN {launches} AS launch ON launch.launched_id = session.event_id \
         LEFT JOIN {titles} AS named ON named.titled_session_id = session.event_id \
         LEFT JOIN {remotes} AS remote ON remote.remote_session_id = session.event_id \
         LEFT JOIN (SELECT session_id AS workspace_id, \
                tupleElement(argMax(tuple(title), {summary_order}), 1) AS folder \
            {events} AND kind = '{ANTIGRAVITY_WORKSPACE_EVENT_KIND}' GROUP BY workspace_id) AS workspace \
            ON workspace.workspace_id = session.event_id \
         LEFT JOIN (SELECT session_id AS orchestrated_id, \
                toNullable({orchestrator}) AS orchestrator, {thread_title} AS thread_title, \
                {worktree} AS worktree, {branch} AS branch \
            {orchestrators} GROUP BY orchestrated_id) AS orchestrated \
            ON orchestrated.orchestrated_id = session.event_id)",
        rows = session_rows_sql(TenantCondition::Bound, &of_sessions),
        fork = Relation::Fork.as_str(),
        linked = linked_roots_sql(TenantCondition::Bound, &of_sessions),
        ends = session_ends_sql(sessions),
        launches = workflow_launches_sql(sessions),
        titles = session_titles_sql(TenantCondition::Bound, &format!("session_id IN {sessions}")),
        remotes = remotes_sql(sessions),
        events = of_sessions_sql("core_session_event", sessions),
        summary_order = antigravity_summary_order_sql(),
        orchestrators = of_sessions_sql("core_session_orchestrator", sessions),
        orchestrator = newest_sql("orchestrator"),
        thread_title = newest_sql("thread_title"),
        worktree = newest_sql("worktree"),
        branch = newest_sql("git_branch"),
    )
}

/// The tool call that started the Workflow run each of `sessions`, an array of ids, of the tenant
/// the `tenant_id` placeholder binds is an agent of, keyed `launched_id`: the one call of its parent
/// session whose end names the run ([`CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE`]). A run that no call or
/// several name has none, never a guess.
fn workflow_launches_sql(sessions: &str) -> String {
    let run = format!("attributes['{CLAUDE_CODE_WORKFLOW_RUN_ID_ATTRIBUTE}']");
    let agents = format!(
        "FROM core_session WHERE {TENANT_PARAM_SQL} AND event_id IN {sessions} AND {run} != ''"
    );
    format!(
        "(SELECT agent.agent_id AS launched_id, toNullable(any(launch.call_id)) AS launch_call \
         FROM (SELECT event_id AS agent_id, parent_session_id AS parent_id, {run} AS run_id \
            {agents}) AS agent \
         INNER JOIN (SELECT event_id AS call_id, session_id AS owner_id, {run} AS run_id \
            FROM core_tool_call_end WHERE {TENANT_PARAM_SQL} \
            AND session_id IN (SELECT parent_session_id {agents}) AND {run} != '') AS launch \
            ON launch.owner_id = agent.parent_id AND launch.run_id = agent.run_id \
         GROUP BY launched_id HAVING uniqExact(launch.call_id) = 1)"
    )
}

/// The repository remote each of `sessions`, a subquery of `event_id`s, of the tenant the
/// `tenant_id` placeholder binds states in its [`GIT_REPOSITORY_URL_EVENT_KIND`] events, keyed
/// `remote_session_id`: the first one stated, the smallest of those stated at once.
fn remotes_sql(sessions: &str) -> String {
    format!(
        "(SELECT session_id AS remote_session_id, \
            toNullable(argMin(assumeNotNull(title), (ts, assumeNotNull(title)))) AS remote_url \
         {events} AND kind = '{GIT_REPOSITORY_URL_EVENT_KIND}' AND title IS NOT NULL \
         GROUP BY remote_session_id)",
        events = of_sessions_sql("core_session_event", sessions),
    )
}

/// The value of `column` on the newest of a group's rows: an orchestrator writes a row per change
/// to its thread (a title, a rename, an archive), each later in time or in its raw stream. Null
/// when that row's is.
fn newest_sql(column: &str) -> String {
    // `argMax` skips a null, so the newest value rides in a tuple.
    format!("tupleElement(argMax(tuple({column}), ({NEWEST_ROW_ORDER})), 1)")
}

/// The step counts of each of `sessions`, a subquery of `event_id`s, of the tenant the
/// `tenant_id` placeholder binds, keyed `id`, over each one's whole life.
fn steps_sql(sessions: &str) -> String {
    let session_rows = |table: &str| of_sessions_sql(table, sessions);
    format!(
        "(SELECT session.id AS id, turns.turn_count AS turn_count, \
            turns.harness_turn_count AS harness_turn_count, \
            tools.tool_call_count AS tool_call_count, \
            tools.failed_tool_call_count AS failed_tool_call_count, \
            tools.denied_tool_call_count AS denied_tool_call_count, \
            errors.error_count AS error_count, errors.retryable_error_count AS retryable_error_count, \
            waits.wait_count AS wait_count, waits.wait_ms AS wait_ms, \
            compactions.compaction_count AS compaction_count, hooks.hook_run_count AS hook_run_count, \
            if(reported.has_reported OR turn_costs.has_reported, \
               toNullable(reported.reported_nano_usd + turn_costs.reported_nano_usd), NULL) \
                AS cost_reported_nano_usd, \
            reported.account_emails AS account_emails, \
            activity.last_activity_at AS last_activity_at \
         FROM (SELECT arrayJoin({sessions}) AS id) AS session \
         LEFT JOIN (SELECT session_id AS turn_session, count() AS turn_count, \
                countIf(started_by = 'harness') AS harness_turn_count \
            {turns} GROUP BY turn_session) AS turns ON turns.turn_session = session.id \
         LEFT JOIN (SELECT call.session_id AS tool_session, count() AS tool_call_count, \
                countIf({tool_status} = 'error') AS failed_tool_call_count, \
                countIf({tool_status} = 'denied') AS denied_tool_call_count \
            FROM (SELECT session_id, event_id, status {tool_calls}) AS call \
            LEFT JOIN (SELECT event_id AS ended_call, toNullable(argMax(status, end_time)) AS status \
                {tool_ends} GROUP BY ended_call) AS ending ON ending.ended_call = call.event_id \
            LEFT JOIN {tool_facets} AS codex_facets ON codex_facets.facet_call = call.event_id \
            GROUP BY tool_session) AS tools ON tools.tool_session = session.id \
         LEFT JOIN (SELECT session_id AS errored_session, count() AS error_count, \
                countIf(is_retryable) AS retryable_error_count \
            {errors} GROUP BY errored_session) AS errors ON errors.errored_session = session.id \
         LEFT JOIN (SELECT wait.session_id AS waited_session, count() AS wait_count, \
                sum(greatest(ifNull(dateDiff('millisecond', wait.start_time, \
                    coalesce(ending.ended_at, wait.end_time)), 0), 0)) AS wait_ms \
            FROM (SELECT session_id, event_id, start_time, end_time {waits}) AS wait \
            LEFT JOIN (SELECT ended_id, toNullable(max(end_time)) AS ended_at \
                FROM ({wait_ends}) GROUP BY ended_id) AS ending ON ending.ended_id = wait.event_id \
            GROUP BY waited_session) AS waits ON waits.waited_session = session.id \
         LEFT JOIN (SELECT session_id AS compacted_session, count() AS compaction_count \
            {compactions} GROUP BY compacted_session) AS compactions \
            ON compactions.compacted_session = session.id \
         LEFT JOIN (SELECT session_id AS hooked_session, count() AS hook_run_count \
            {hooks} GROUP BY hooked_session) AS hooks ON hooks.hooked_session = session.id \
         LEFT JOIN (SELECT session_id AS reported_session, \
                count(cost_reported_nano_usd) > 0 AS has_reported, \
                sum(ifNull(cost_reported_nano_usd, 0)) AS reported_nano_usd, \
                groupUniqArrayIf(assumeNotNull(user_email), user_email IS NOT NULL) AS account_emails \
            {otel} GROUP BY reported_session) AS reported ON reported.reported_session = session.id \
         LEFT JOIN (SELECT session_id AS turn_cost_session, true AS has_reported, \
                sum(ifNull(cost_reported_nano_usd, 0)) AS reported_nano_usd \
            {turn_costs} GROUP BY turn_cost_session) AS turn_costs \
            ON turn_costs.turn_cost_session = session.id \
         LEFT JOIN {activity} AS activity ON activity.active_session = session.id)",
        turns = session_rows("core_turn"),
        activity = activity_sql(sessions),
        tool_calls = session_rows("core_tool_call"),
        tool_ends = session_rows("core_tool_call_end"),
        tool_facets = codex_tool_call_facets_sql(
            TenantCondition::Bound,
            &format!("session_id IN {sessions}")
        ),
        tool_status = tool_call_status_sql("codex_facets", "ending.status", "call.status"),
        errors = session_rows("core_error"),
        waits = session_rows("core_wait"),
        wait_ends = wait_ends_sql(
            &session_rows("core_wait_end"),
            &wait_links_sql(sessions),
            &["end_time"],
        ),
        compactions = session_rows("core_compaction"),
        hooks = session_rows("core_hook_run"),
        otel = session_rows("core_llm_call_otel"),
        turn_costs = session_rows("core_codex_turn_cost"),
    )
}

/// The artifacts each of `sessions`, a subquery of `event_id`s, of the tenant the `tenant_id`
/// placeholder binds published or named, keyed `publisher`: one array per session that has any,
/// of one tuple per URL with its [`ArtifactRole`].
///
/// Within a session come its frames by URL, then its pull requests: the repository it last named
/// one of first, each repository's highest number first.
fn artifacts_sql(sessions: &str) -> String {
    let opened = ArtifactRole::Opened.as_str();
    let stated = format!("mapContains(attributes, '{ARTIFACT_ROLE_ATTRIBUTE}')");
    // One row per URL; `first_linked_at` is when a row that states no role first named it.
    let named = format!(
        "(SELECT session_id AS publisher, kind, url, any(repository) AS repository, \
            any(number) AS number, argMax(title, ({NEWEST_ROW_ORDER})) AS title, \
            min(ts) AS first_seen_at, max(ts) AS last_seen_at, \
            countIf(attributes['{ARTIFACT_ROLE_ATTRIBUTE}'] = '{opened}') > 0 AS is_stated_opened, \
            minIfOrNull(ts, NOT {stated}) AS first_linked_at \
         {published} GROUP BY publisher, kind, url)",
        published = of_sessions_sql("core_artifact", sessions),
    );
    format!(
        "(SELECT publisher, arrayMap(artifact -> artifact.2, arraySort(artifact -> artifact.1, \
                groupArray((position, (kind, url, repository, number, title, first_seen_at, \
                    last_seen_at, role))))) AS artifacts \
         FROM (SELECT publisher, kind, url, repository, number, title, first_seen_at, \
                last_seen_at, role, row_number() OVER (PARTITION BY publisher ORDER BY kind, \
                    repository_last_seen_at DESC, repository, number DESC, url) AS position \
            FROM (SELECT publisher, kind, url, repository, number, title, first_seen_at, \
                    last_seen_at, role, max(last_seen_at) OVER (PARTITION BY publisher, kind, \
                        repository) AS repository_last_seen_at \
                FROM (SELECT publisher, kind, url, repository, number, title, first_seen_at, \
                        last_seen_at, if(kind = '{frame}' OR is_stated_opened OR paired.is_paired, \
                            '{opened}', '{referenced}') AS role \
                    FROM {named} AS named \
                    LEFT JOIN {paired} AS paired \
                        ON paired.opener = named.publisher AND paired.opened_url = named.url))) \
         GROUP BY publisher)",
        frame = ArtifactKind::Frame.as_str(),
        referenced = ArtifactRole::Referenced.as_str(),
        paired = opened_by_create_sql(sessions, &named),
    )
}

/// The pull requests each of `sessions`, a subquery of `event_id`s, opened with `gh pr create`,
/// keyed `opener` and `opened_url`, from `named`, [`artifacts_sql`]'s rows per URL.
///
/// shortcut: a `gh pr create` call that ended `ok` opens the pull request whose first row that
/// states no role (Claude Code's `pr-link` line) is the session's first at or after the call's
/// start. It misses a pull request the session opened through another tool or a subagent, and
/// takes the wrong one when another pull request's first line comes between the create and its
/// own; reading the number from the call's output would settle both.
fn opened_by_create_sql(sessions: &str, named: &str) -> String {
    let ends = format!(
        "SELECT event_id, status, end_time {}",
        of_sessions_sql("core_tool_call_end", sessions)
    );
    format!(
        "(SELECT DISTINCT linked.publisher AS opener, linked.url AS opened_url, true AS is_paired \
         FROM (SELECT shell.session_id AS creator, shell.ts AS created_at \
            FROM (SELECT session_id, event_id, ts {shells} \
                AND arrayExists(stage -> ifNull(stage.program = '{create_program}' \
                    AND stage.subcommand = '{create_subcommand}', false), stages)) AS shell \
            INNER JOIN (SELECT event_id AS ended_call FROM ({ends}) GROUP BY ended_call \
                HAVING argMax(status, end_time) = '{ok}') AS ending \
                ON ending.ended_call = shell.event_id) AS created \
         ASOF INNER JOIN (SELECT publisher, url, assumeNotNull(first_linked_at) AS linked_at \
            FROM {named} WHERE kind = '{pull_request}' AND first_linked_at IS NOT NULL) AS linked \
            ON linked.publisher = created.creator AND linked.linked_at >= created.created_at)",
        shells = of_sessions_sql("core_tool_call_shell", sessions),
        create_program = PR_CREATE_STAGE.0,
        create_subcommand = PR_CREATE_STAGE.1,
        ok = StepStatus::Ok.as_str(),
        pull_request = ArtifactKind::PullRequest.as_str(),
    )
}

/// `FROM` and `WHERE` reading `table`'s rows of the tenant the `tenant_id` placeholder binds whose
/// `session_id` names one of `sessions`, a subquery of `event_id`s.
fn of_sessions_sql(table: &str, sessions: &str) -> String {
    format!("FROM {table} WHERE {TENANT_PARAM_SQL} AND session_id IN {sessions}")
}

/// One artifact a session published or named, such as a pull request, with its role.
// No `deny_unknown_fields`: serde can't combine it with `flatten`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct StoredArtifact {
    /// What it is, from its `kind`, `repository` and `number` fields.
    #[serde(flatten)]
    pub artifact: Artifact,
    /// Where it lives.
    pub url: String,
    /// Its title, when the harness gave one.
    pub title: Option<String>,
    /// When the session first named it.
    pub first_seen_at: DateTime<Utc>,
    /// When the session last named it.
    pub last_seen_at: DateTime<Utc>,
    /// Whether the session made it or only named it.
    pub role: ArtifactRole,
}

/// A session's stored facts, attributed when read.
///
/// Its header, step counts, artifacts, calls, models, accounts, tokens, costs, unpriced lines and
/// context window are as of the link loop's last store of it, at `settled_at`, which a price edit
/// repeats; its people are as the people settings stand, and its install hosts' names as their
/// agents last reported them, when it is read.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoredSessionRow {
    /// The session.
    pub id: SessionId,
    /// The harness that ran it.
    pub harness: HarnessKind,
    /// The harness version its first row recorded; null when unknown.
    pub harness_version: Option<String>,
    /// The wrapper that ran it (`cli`, `sdk-ts`, `T3 Code`); null when unknown.
    pub entrypoint: Option<String>,
    /// Its working folder.
    pub cwd: Option<String>,
    /// Its git branch at the start.
    pub git_branch: Option<String>,
    /// Codex's commit at the start.
    pub codex_git_commit: Option<String>,
    /// Codex's repository URL.
    pub git_repository_url: Option<String>,
    /// The canonical repository identity from the captured remote; null without a supported remote.
    pub project: Option<String>,
    /// The session it sits below.
    pub parent_session_id: Option<SessionId>,
    /// Its tree's root; itself for a root.
    pub root_session_id: SessionId,
    /// How it relates to its parent.
    pub relation: Option<Relation>,
    /// The tool call of its parent that started it, when the session's own records lead to one; a
    /// call that names its child holds it as its step's spawned session instead.
    pub spawned_by_tool_call_id: Option<EventId>,
    /// Whether its harness never persisted it: a run a program started.
    pub is_background: bool,
    /// When it started.
    pub start: DateTime<Utc>,
    /// When its latest end fact says it ended; null without one, or when the session was active
    /// after that end.
    pub end: Option<DateTime<Utc>>,
    /// That end's status.
    pub end_status: Option<StepStatus>,
    /// That end's reason, as the harness gave it.
    pub end_reason: Option<String>,
    /// Its title, by the one title rule ([`session_titles_sql`]).
    pub title: Option<String>,
    /// The orchestrator that ran it, such as `t3code`.
    pub orchestrator: Option<String>,
    /// The orchestrator thread's title.
    pub orchestrator_thread_title: Option<String>,
    /// The orchestrator's worktree.
    pub orchestrator_worktree: Option<String>,
    /// The orchestrator's branch.
    pub orchestrator_branch: Option<String>,
    /// Its turns.
    pub turn_count: u64,
    /// Its turns the harness started.
    pub harness_turn_count: u64,
    /// Its tool calls.
    pub tool_call_count: u64,
    /// Its tool calls that ended in an error.
    pub failed_tool_call_count: u64,
    /// Its tool calls a person or a permission rule denied.
    pub denied_tool_call_count: u64,
    /// Its errors.
    pub error_count: u64,
    /// Its errors the harness marked retryable.
    pub retryable_error_count: u64,
    /// Its waits on a person.
    pub wait_count: u64,
    /// The time its ended waits took, in milliseconds.
    pub wait_ms: u64,
    /// Its compactions.
    pub compaction_count: u64,
    /// Its hook runs.
    pub hook_run_count: u64,
    /// The cost its harness reported (Claude Code per call, Codex per turn), in nano-dollars;
    /// null when it reported none.
    pub cost_reported_nano_usd: Option<u64>,
    /// The emails its calls' telemetry carried.
    pub account_emails: Vec<String>,
    /// When its latest turn, call, tool call or message started, or a call's OTel facet was
    /// recorded (when its request completed); null when none did.
    pub last_activity_at: Option<DateTime<Utc>>,
    /// The artifacts it published or named: its frames by URL, then its pull requests, the
    /// repository it last named one of first, each repository's highest number first.
    pub artifacts: Vec<StoredArtifact>,
    /// When the link loop last stored these facts, by ClickHouse's clock.
    pub settled_at: DateTime<Utc>,
    /// Its model calls.
    pub llm_call_count: u64,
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
    /// Estimated cost of its `included` calls, in nano-dollars, at the prices in force when it
    /// was stored, each price group rounded once.
    pub included_nano_usd: u64,
    /// Estimated cost of its `overflow` calls.
    pub overflow_nano_usd: u64,
    /// Estimated cost of its `metered` calls.
    pub metered_nano_usd: u64,
    /// Estimated cost of its `unknown` calls.
    pub unknown_nano_usd: u64,
    /// Lines excluded from the estimate because all counts or a required rate were missing.
    pub unpriced_line_count: u64,
    /// The models its calls ran, the most-used first.
    pub models: Vec<String>,
    /// The accounts its calls' harness logins named, in order; never a harness install.
    pub accounts: Vec<String>,
    /// The harness installs that ran its calls on no login (an API key or a cloud provider), by
    /// id, in order.
    pub installs: Vec<String>,
    /// The names of the hosts that ran its install calls, each host's newest, in order; a host
    /// whose agent has reported no name is left out.
    pub install_host_names: Vec<String>,
    /// The people its calls are attributed to, by person id, in order.
    pub person_ids: Vec<String>,
    /// The largest input one call sent, in tokens; null without a call.
    pub context_peak_tokens: Option<u64>,
    /// That call's model's context window, in tokens; null when unknown.
    pub context_window_tokens: Option<u64>,
}

/// The stored sessions of `tenant`'s trees `roots` root, the roots included, one row each, by id.
///
/// Each is attributed to the people settings name now. `roots` is at most a page, 1,000 ids.
pub fn stored_sessions(tenant: TenantId, roots: &[SessionId]) -> CompiledQuery<StoredSessionRow> {
    let mut params = Vec::from(project_params());
    params.extend([TenantCondition::param(tenant), root_ids_param(roots)]);
    CompiledQuery::new(stored_sessions_sql(ROOT_IDS_SQL), params)
}

/// The stored sessions of the tree `tenant`'s session `session` belongs to by its own stored row.
///
/// One row each, by id, attributed as [`stored_sessions`] does; no row when `session`
/// has no stored row, or a deleted one.
///
/// The session's row and its tree's are read in one statement, so a session that moved to another
/// tree since it was stored reads in the tree its row names. Each read of the table takes its own
/// parts, so a settle that moves the session can land between them; that one read then has no row
/// for the session, and the next read has.
pub fn stored_tree(tenant: TenantId, session: SessionId) -> CompiledQuery<StoredSessionRow> {
    let mut params = Vec::from(project_params());
    params.extend([
        TenantCondition::param(tenant),
        Param::new("session_id", ParamValue::Text(session.to_string())),
    ]);
    CompiledQuery::new(
        stored_sessions_sql(&format!(
            "(SELECT root_session_id FROM {SESSION_FACT_TABLE} FINAL \
             WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL})"
        )),
        params,
    )
}

/// The stored sessions of the trees `roots`, a subquery of root ids, root, of the tenant the
/// `tenant_id` placeholder binds, one row each, by id, attributed now.
fn stored_sessions_sql(roots: &str) -> String {
    let project = project_sql("git_repository_url");
    let tokens = TokenBucket::usage_columns().collect::<Vec<_>>().join(", ");
    let costs = BillingKind::ALL
        .map(|kind| format!("{}_nano_usd", kind.as_str()))
        .join(", ");
    let trees = tree_sessions_sql(roots);
    format!(
        "SELECT lower(hex(session_id)) AS id, harness, harness_version, entrypoint, cwd, \
            git_branch, codex_git_commit, git_repository_url, {project} AS project, \
            lower(hex(parent_session_id)) AS parent_session_id, \
            lower(hex(root_session_id)) AS root_session_id, relation, \
            lower(hex(spawned_by)) AS spawned_by_tool_call_id, is_background, start, end, \
            end_status, end_reason, title, orchestrator, orchestrator_thread_title, \
            orchestrator_worktree, orchestrator_branch, turn_count, harness_turn_count, \
            tool_call_count, failed_tool_call_count, denied_tool_call_count, error_count, \
            retryable_error_count, wait_count, wait_ms, compaction_count, hook_run_count, \
            cost_reported_nano_usd, account_emails, last_activity_at, artifacts, settled_at, \
            llm_call_count, {tokens}, {costs}, unpriced_line_count, models, accounts, \
            installs, {install_host_names} AS install_host_names, \
            people.person_ids AS person_ids, context_peak_tokens, context_window_tokens \
         FROM {trees} AS facts \
         LEFT JOIN {people} AS people ON people.person_session = facts.session_id \
         ORDER BY id",
        install_host_names = install_host_names_sql(),
        people = people_sql(&trees),
    )
}

/// A stored session's `install_host_names`, from its row's `identities` and `installs`: the newest
/// name of each host that ran its install calls, in order, leaving out a host whose agent has
/// reported no name. Host names are read now, so a session stored before its host's agent reported
/// a name reads it.
fn install_host_names_sql() -> String {
    // An install call's account is its install id, so its identity names its host.
    let names = host_names_sql(TenantCondition::Bound);
    format!(
        "arraySort(arrayDistinct(arrayFilter(host_name -> host_name != '', \
            arrayMap(identity -> if(has(installs, identity.account), {names}[identity.host], ''), \
                identities))))"
    )
}

/// The people the identities of `trees`, stored sessions, name, keyed `person_session`, as
/// `person_ids`: each identity's person by the one rule ([`person_sql`]), in order. People are
/// settings, so they are read now.
fn people_sql(trees: &str) -> String {
    let person = person_sql(
        TenantCondition::Bound,
        PersonColumns {
            scry_person: Some("identified.scry_person"),
            account: "identified.account",
            email: "identified.user_email",
            host_row: "identified",
        },
    );
    format!(
        "(SELECT session_id AS person_session, \
            arraySort(groupUniqArrayIf(person_id, person_id != '')) AS person_ids \
         FROM (SELECT identified.session_id AS session_id, \
                ifNull(toString({person_id}), '') AS person_id \
            FROM (SELECT session_id, identity.scry_person AS scry_person, \
                    identity.account AS account, identity.user_email AS user_email, \
                    identity.host AS host \
                FROM {trees} ARRAY JOIN identities AS identity) AS identified \
            {joins}) \
         GROUP BY person_session)",
        person_id = person.person_id,
        joins = person.joins,
    )
}

/// The stored sessions of the trees `roots`, a subquery of root ids, root, of the tenant the
/// `tenant_id` placeholder binds, each by its newest version.
// `FINAL` keeps each session's newest version before the root filter, which only a sort key
// column would be pushed under, so a session that moved to another tree never reads as in its
// old one.
fn tree_sessions_sql(roots: &str) -> String {
    format!(
        "(SELECT * FROM {SESSION_FACT_TABLE} FINAL \
         WHERE {TENANT_PARAM_SQL} AND root_session_id IN {roots})"
    )
}

/// When each of `sessions`, a subquery of session ids, of the tenant the `tenant_id` placeholder binds
/// was last active, as `active_session` and `last_activity_at`: when its latest turn, call, tool
/// call or message started, or a call's OTel facet was recorded (when its request completed), the
/// facet in its call's session, wherever the call is, else its own. A session with none of those
/// has no row.
fn activity_sql(sessions: &str) -> String {
    let starts = |table: &str| {
        format!(
            "SELECT session_id, ts FROM {table} \
             WHERE {TENANT_PARAM_SQL} AND session_id IN {sessions}"
        )
    };
    // Both call tables, not `calls_sql`, whose facet checks read each of them twice more for a time
    // alone. A facet of a call that landed counts nothing but still marks a time, in the session of
    // its call. A Claude Code facet names the session that made its call, subagents included; the
    // join keeps a facet in its call's session should the two ever differ, since the transcript
    // call ends only after its request completes. A Claude Code facet matches its call by
    // `event_id`, as `calls_sql` matches it; a Codex facet keeps its own session, since no OTel
    // event names the `response_id` that keys a rollout call. `ANY` keeps one row of a call stored
    // twice before a merge, and holds less memory than a plain join.
    // Reaching a call wherever it is reads the facets of the sessions' calls and the calls of the
    // sessions' facets by `event_id`, the facets' key and the calls' bloom index.
    let claude_calls =
        format!("core_llm_call WHERE {TENANT_PARAM_SQL} AND startsWith(stream, 'claude-code.')");
    let facet_condition = format!(
        "(session_id IN {sessions} OR event_id IN (SELECT event_id FROM {claude_calls} \
         AND session_id IN {sessions}))"
    );
    let call_condition = format!(
        "(session_id IN {sessions} OR event_id IN (SELECT event_id \
         FROM core_llm_call_otel WHERE {TENANT_PARAM_SQL} AND session_id IN {sessions}))"
    );
    let facets = format!(
        "SELECT ifNull(call.call_session, facet.session_id) AS session_id, facet.ts AS ts \
         FROM (SELECT event_id, session_id, ts FROM core_llm_call_otel \
            WHERE {TENANT_PARAM_SQL} AND {facet_condition}) AS facet \
         ANY LEFT JOIN (SELECT event_id, toNullable(session_id) AS call_session \
            FROM {claude_calls} AND {call_condition}) AS call ON call.event_id = facet.event_id"
    );
    format!(
        "(SELECT session_id AS active_session, toNullable(max(ts)) AS last_activity_at \
         FROM ({turns} UNION ALL {calls} UNION ALL {facets} \
            UNION ALL {tool_calls} UNION ALL {messages}) \
         GROUP BY active_session)",
        turns = starts("core_turn"),
        calls = starts("core_llm_call"),
        tool_calls = starts("core_tool_call"),
        messages = starts("core_message"),
    )
}

/// How each of `sessions`, a subquery of session ids, of the tenant the `tenant_id` placeholder binds
/// last ended: one row per ended session, as `ended_id` and the nullable `ended_at`, `status` and
/// `reason` of its latest end fact. A resumed session ends once per run, one row each.
///
/// A session active after its latest end, one resumed after it ended, has no row: that end isn't
/// the session's, so it reads no end and an `unknown` status, as one still running does. The
/// stored session facts read a session's end here, and the list reads it from them.
fn session_ends_sql(sessions: &str) -> String {
    // A cancellation can share the previous SDK run's end time. Break that tie
    // by turn number, then by stable id, keeping even a null reason with its status.
    format!(
        "(SELECT ending.ended_id AS ended_id, ending.ended_at AS ended_at, \
            toNullable(tupleElement(ending.report, 1)) AS status, tupleElement(ending.report, 2) AS reason \
         FROM (SELECT session_id AS ended_id, toNullable(max(end_time)) AS ended_at, \
                argMax(tuple(status, reason), tuple(end_time, \
                    toUInt64OrZero(attributes['grok-build.turn_number']), event_id)) AS report \
            FROM core_session_end WHERE {TENANT_PARAM_SQL} AND session_id IN {sessions} \
            GROUP BY ended_id) AS ending \
         LEFT JOIN {activity} AS activity ON activity.active_session = ending.ended_id \
         WHERE NOT ifNull(activity.last_activity_at > ending.ended_at, false))",
        activity = activity_sql(sessions),
    )
}

/// The session the `session_id` placeholder names, as a `FixedString(16)`.
pub(crate) const SESSION_SQL: &str = "toFixedString(unhex({session_id:String}), 16)";

/// A session's current name, read without its tree.
#[derive(Debug, Deserialize)]
pub struct SessionTitleRow {
    /// None for a session without a title.
    pub title: Option<String>,
}

/// The title of one stored session, with no row for a missing or deleted session.
pub fn stored_title(tenant: TenantId, session: SessionId) -> CompiledQuery<SessionTitleRow> {
    CompiledQuery::new(
        format!(
            "SELECT title FROM {SESSION_FACT_TABLE} FINAL \
             WHERE {TENANT_PARAM_SQL} AND session_id = {SESSION_SQL}"
        ),
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
        ],
    )
}

/// A normalizer version that wrote some of a session's rows, read from one stream.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NormalizerVersionRow {
    /// The stream its rows were read from, such as `claude-code.transcript`.
    pub stream: String,
    /// The version.
    pub normalizer_version: u32,
}

/// Each (stream, version) that wrote `tenant`'s session `session`'s session, billing, turn, call,
/// call facet, tool call or message rows.
///
/// A Codex run a program started may hold only billing and call facet rows.
pub fn normalizer_versions(
    tenant: TenantId,
    session: SessionId,
) -> CompiledQuery<NormalizerVersionRow> {
    let rows = |table: &str, key: &str| {
        format!(
            "SELECT stream, normalizer_version FROM {table} \
             WHERE {TENANT_PARAM_SQL} AND {key} = {SESSION_SQL}"
        )
    };
    CompiledQuery::new(
        format!(
            "SELECT DISTINCT toString(stream) AS stream, normalizer_version \
             FROM ({} UNION ALL {} UNION ALL {} UNION ALL {} UNION ALL {} UNION ALL {} \
                UNION ALL {}) \
             ORDER BY stream, normalizer_version",
            rows("core_session", "event_id"),
            rows("core_session_billing", "event_id"),
            rows("core_turn", "session_id"),
            rows("core_llm_call", "session_id"),
            rows("core_llm_call_otel", "session_id"),
            rows("core_tool_call", "session_id"),
            rows("core_message", "session_id"),
        ),
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
        ],
    )
}

/// How a session's provider bills it, from its harness's billing facet.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BillingRow {
    /// The provider, such as `openai`.
    pub provider: Option<String>,
    /// How it signed in, such as `ApiKey`.
    pub auth_mode: Option<String>,
    /// Claude Code's fast-mode state.
    pub claude_code_fast_mode_state: Option<String>,
    /// Why Claude Code's fast mode was off.
    pub claude_code_fast_mode_disabled_reason: Option<String>,
}

/// `tenant`'s session `session`'s billing facet; no row when its harness wrote none.
pub fn session_billing(tenant: TenantId, session: SessionId) -> CompiledQuery<BillingRow> {
    CompiledQuery::new(
        format!(
            "SELECT any(provider) AS provider, any(auth_mode) AS auth_mode, \
                any(claude_code_fast_mode_state) AS claude_code_fast_mode_state, \
                any(claude_code_fast_mode_disabled_reason) AS claude_code_fast_mode_disabled_reason \
             FROM core_session_billing \
             WHERE {TENANT_PARAM_SQL} AND event_id = {SESSION_SQL} \
             GROUP BY event_id"
        ),
        vec![
            TenantCondition::param(tenant),
            Param::new("session_id", ParamValue::Text(session.to_string())),
        ],
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use scry_query::SESSIONS_PARAM_SQL;
    use scry_query::test_util::assert_digest_covers_the_dictionaries_read;
    use scry_schema::CALL_LINE_TABLE;

    use super::*;

    // A table the rule reads whose rows no cursor watches would leave a session's row stale until
    // another record queued it. The links and the call lines queue their sessions themselves.
    #[test]
    fn the_rule_reads_exactly_the_tables_whose_rows_queue_a_session() {
        let sql = session_facts_insert_sql(SESSIONS_PARAM_SQL);
        let read: BTreeSet<&str> = sql
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|word| word.starts_with("core_"))
            .collect();
        let queued: BTreeSet<&str> = SESSION_FACTS_READS
            .iter()
            .map(|table| table.as_str())
            .chain(["core_link", CALL_LINE_TABLE, SESSION_FACT_TABLE])
            .collect();
        assert_eq!(read, queued);
    }

    #[test]
    fn the_price_digest_covers_every_dictionary_the_rule_prices_with() {
        assert_digest_covers_the_dictionaries_read(&session_facts_insert_sql(SESSIONS_PARAM_SQL));
    }
}
