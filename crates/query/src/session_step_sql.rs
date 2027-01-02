//! The stored timeline steps' write rule, which the link loop's `core.session_steps` consumer
//! runs, and their read contract, which the sessions and tools features read them by.

use std::fmt::Write as _;

use scry_schema::{
    CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE, CoreTable, SESSION_STEP_COLUMNS, SESSION_STEP_TABLE,
};

use crate::call_sql::{EFFECTIVE_TURN_SQL, priced_session_call_lines_sql, rewind_join_sql};
use crate::metric::{TENANT_PARAM_SQL, TenantCondition};
use crate::tool_call_sql::tool_call_result_size_sql;
use crate::{
    BillingKind, calls_sql, claude_code_tool_call_spans_sql, codex_tool_call_facets_sql,
    current_links_sql, links_from_scalar_sql, links_scalar_sql, price_digest_sql,
    tool_call_exit_code_sql, tool_call_spawned_session_sql, tool_call_status_sql, wait_ends_sql,
    wait_links_sql,
};
use scry_count::TokenBucket;

const NEWEST_SESSION_STEP_BATCH_SQL: &str = "max((linker_version, generation))";

/// The stored steps ([`SESSION_STEP_TABLE`]) of the tenant `tenant_condition` keeps and of the
/// sessions `sessions` names, from each session's newest batch only, as a subquery with the
/// table's columns.
///
/// `sessions` is the right side of an `IN`: a subquery or a tuple of session ids, such as
/// `(toFixedString(unhex({session:String}), 16))`. A session's newest batch is its newest header
/// in `core_link`, so a session whose newest batch stored no steps has none, a session the
/// consumer hasn't stored yet has none, and a step an older batch stored waits for the
/// consumer's delete without showing.
pub fn stored_session_steps_sql(tenant_condition: TenantCondition, sessions: &str) -> String {
    format!(
        "(SELECT * FROM {SESSION_STEP_TABLE} \
         WHERE {tenant_condition} AND session_id IN {sessions} \
            AND (session_id, linker_version, generation) IN ( \
                SELECT unit, newest.1, newest.2 FROM ( \
                    SELECT unit, {NEWEST_SESSION_STEP_BATCH_SQL} AS newest FROM core_link \
                    WHERE {tenant_condition} AND linker = '{SESSION_STEPS_CONSUMER}' \
                    AND kind = 'batch' AND unit IN {sessions} GROUP BY unit)))"
    )
}

/// The type of a step fact that is a row's id: its 16 bytes, as the step's own ids are stored.
const STEP_ID_FACT_TYPE: &str = "Nullable(FixedString(16))";

/// How the timeline shows a stored step fact.
#[derive(Clone, Copy, Debug)]
enum Shown {
    /// As it is stored.
    AsStored,
    /// As lowercase hex, as the step's own ids show: a row's id.
    Hex,
    /// Only a shell call's stages that name a program, the programs it ran.
    NamedStages,
}

/// The columns the timeline shows, each step kind's own, with their stored types and how the
/// timeline shows each.
const TIMELINE_COLUMNS: [(&str, &str, Shown); 28] = [
    ("started_by", "Nullable(String)", Shown::AsStored),
    ("codex_ttft_ms", "Nullable(UInt64)", Shown::AsStored),
    ("reported_input_tokens", "Nullable(UInt64)", Shown::AsStored),
    (
        "reported_output_tokens",
        "Nullable(UInt64)",
        Shown::AsStored,
    ),
    ("requested_model", "Nullable(String)", Shown::AsStored),
    ("served_model", "Nullable(String)", Shown::AsStored),
    (
        "cost_reported_nano_usd",
        "Nullable(UInt64)",
        Shown::AsStored,
    ),
    ("ttft_ms", "Nullable(UInt64)", Shown::AsStored),
    ("stop_reason", "Nullable(String)", Shown::AsStored),
    ("failed_attempt_count", "Nullable(UInt64)", Shown::AsStored),
    ("name", "Nullable(String)", Shown::AsStored),
    ("tool_kind", "Nullable(String)", Shown::AsStored),
    ("category", "Nullable(String)", Shown::AsStored),
    ("server", "Nullable(String)", Shown::AsStored),
    ("permission_decision", "Nullable(String)", Shown::AsStored),
    ("decision_source", "Nullable(String)", Shown::AsStored),
    ("exit_code", "Nullable(Int64)", Shown::AsStored),
    ("result_size_bytes", "Nullable(UInt64)", Shown::AsStored),
    ("spawned_session_id", STEP_ID_FACT_TYPE, Shown::Hex),
    ("codex_has_run", "Nullable(Bool)", Shown::AsStored),
    (
        "shell_stages",
        "Array(Tuple(program Nullable(String), subcommand Nullable(String)))",
        Shown::NamedStages,
    ),
    ("wait_kind", "Nullable(String)", Shown::AsStored),
    ("event", "Nullable(String)", Shown::AsStored),
    ("command", "Nullable(String)", Shown::AsStored),
    ("trigger", "Nullable(String)", Shown::AsStored),
    ("tokens_before", "Nullable(UInt64)", Shown::AsStored),
    ("tokens_after", "Nullable(UInt64)", Shown::AsStored),
    (
        "is_tokens_after_estimated",
        "Nullable(Bool)",
        Shown::AsStored,
    ),
];

/// The stored steps' columns the timeline doesn't show, and their types: a tool call's facts and
/// context tokens, which the Tools page reads; its result's first reader and a model call's place
/// in its session's chain ([`context_chain_sql`]), which no page reads yet and are stored for the
/// timeline to show; then a tool call's priced context cost ([`tool_context_sql`]), which the
/// Tools page reads.
///
/// On a model call, `has_shrunk` is null exactly when the call is outside the chain: a compaction's
/// own request, which `is_compaction_request` marks, or a call only OTel saw.
/// `prompt_growth_tokens` is null for a call outside the chain, a session's first chained call, and
/// a call on another model than the chained call before it.
const UNSHOWN_COLUMNS: [(&str, &str); 12] = [
    ("skill_name", "Nullable(String)"),
    ("subagent_type", "Nullable(String)"),
    ("error_type", "Nullable(String)"),
    ("bash_command_class", "Nullable(String)"),
    ("permission_check_ms", "Nullable(UInt64)"),
    ("shell_parse_status", "Nullable(String)"),
    ("context_tokens", "Nullable(Float64)"),
    ("first_reader_id", STEP_ID_FACT_TYPE),
    ("prompt_growth_tokens", "Nullable(Int64)"),
    ("has_shrunk", "Nullable(Bool)"),
    ("is_compaction_request", "Nullable(Bool)"),
    (
        "context_costs",
        "Array(Tuple(billing_kind String, nano_usd Nullable(Float64)))",
    ),
];

/// The stored columns of each step kind's own facts, and their types: the timeline's, then those
/// it doesn't show. Each branch of the steps' union fills its kind's and pads the rest.
fn fact_columns() -> impl Iterator<Item = (&'static str, &'static str)> {
    TIMELINE_COLUMNS
        .iter()
        .map(|&(column, column_type, _)| (column, column_type))
        .chain(UNSHOWN_COLUMNS)
}

/// The step facts the timeline shows, as two `SELECT` lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownStepFactsSql {
    /// Each fact read from the stored steps ([`stored_session_steps_sql`]): under its own name when
    /// it shows as stored, else under its name prefixed with `step_`.
    pub stored: String,
    /// Each fact as the timeline shows it, under its own name, from the `stored` list's columns.
    pub shown: String,
}

/// The step facts the timeline shows, read from the stored steps.
pub fn shown_step_facts_sql() -> ShownStepFactsSql {
    let (stored, shown): (Vec<_>, Vec<_>) = TIMELINE_COLUMNS
        .iter()
        .map(|&(column, _, shown)| {
            let shown = match shown {
                Shown::AsStored => return (column.to_owned(), column.to_owned()),
                Shown::Hex => format!("lower(hex(step_{column}))"),
                Shown::NamedStages => format!(
                    "arrayMap(stage -> CAST((assumeNotNull(stage.program), stage.subcommand), \
                        'Tuple(program String, subcommand Nullable(String))'), \
                        arrayFilter(stage -> stage.program IS NOT NULL, step_{column}))"
                ),
            };
            (
                format!("{column} AS step_{column}"),
                format!("{shown} AS {column}"),
            )
        })
        .unzip();
    ShownStepFactsSql {
        stored: stored.join(", "),
        shown: shown.join(", "),
    }
}

/// One branch of the timeline's union: the rows of `from` as step kind `kind`, with the step
/// header `header` and its kind's `facts`, each a (column, SQL expression) pair.
fn branch(kind: &str, header: &str, facts: &[(&str, &str)], from: &str) -> String {
    let columns = fact_columns()
        .map(|(column, column_type)| {
            // A missing column is its type's default: null, or an empty array for the stages.
            let sql = facts.iter().find(|(name, _)| *name == column).map_or_else(
                || format!("defaultValueOfTypeName('{column_type}')"),
                |(_, sql)| (*sql).to_owned(),
            );
            format!("CAST({sql}, '{column_type}') AS {column}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    format!("SELECT '{kind}' AS kind, {header}, {columns} FROM {from}")
}

/// The step header with the latest end fact joined as `ending`. An execution
/// start reported there overrides both the timeline start and the metric bucket.
fn ended_header(step: &str, execution_start: Option<&str>, parent: &str, status: &str) -> String {
    let time = |column: &str| match execution_start {
        Some(start) => format!("coalesce({start}, {step}.{column})"),
        None => format!("{step}.{column}"),
    };
    format!(
        "{step}.event_id AS event_id, {step}.session_id AS step_session, {source}, \
         {step}.turn_id AS step_turn_id, {parent} AS step_parent_id, \
         {start} AS step_start, coalesce(ending.ended_at, {step}.end_time) AS step_end, \
         {status} AS step_status",
        source = row_source(step, &time("ts")),
        start = time("start_time"),
    )
}

/// The step header of the step table read as `step`, which has no end fact.
fn own_header(step: &str) -> String {
    format!(
        "{step}.event_id AS event_id, {step}.session_id AS step_session, {source}, \
         {step}.turn_id AS step_turn_id, {step}.parent_event_id AS step_parent_id, \
         {step}.start_time AS step_start, {step}.end_time AS step_end, \
         {step}.status AS step_status",
        source = row_source(step, &format!("{step}.ts")),
    )
}

/// The time the Tools page ranges and buckets by, the stream and the host.
fn row_source(step: &str, ts: &str) -> String {
    format!(
        "{ts} AS step_ts, toString({step}.stream) AS step_stream, \
         toString({step}.host) AS step_host"
    )
}

/// `table`'s rows of the sessions `sessions` names, as `FROM` and `WHERE`.
fn of_sessions(table: &str, sessions: &str) -> String {
    format!("FROM {table} WHERE {TENANT_PARAM_SQL} AND session_id IN {sessions}")
}

/// `table`'s rows of the sessions `sessions` names, and its rows in other sessions whose
/// `call_column` names one of their rows of `calls_table`, as `FROM`.
///
/// Claude Code's OTel records of a subagent's calls name the root's session, and a subagent
/// call's end can sit in the subagent's session, so a call's facts can sit in another session than
/// the call; a step reads them wherever they are.
fn of_sessions_calls(table: &str, call_column: &str, calls_table: &str, sessions: &str) -> String {
    // Two reads rather than an `OR`, so each prunes by its own key or bloom index.
    format!(
        "FROM (SELECT * {own} UNION ALL SELECT * FROM {table} \
            WHERE {TENANT_PARAM_SQL} AND session_id NOT IN {sessions} \
            AND {call_column} IN (SELECT event_id {calls}))",
        own = of_sessions(table, sessions),
        calls = of_sessions(calls_table, sessions),
    )
}

/// The tool call each step `links` gives a current `parent_tool_call` edge sits under, as
/// `linked_child` and `linked_parent`, one edge per step.
fn parent_links(links: &str) -> String {
    format!(
        "(SELECT child_event_id AS linked_child, any(parent_event_id) AS linked_parent \
         FROM ({links}) WHERE kind = 'parent_tool_call' GROUP BY linked_child)"
    )
}

/// The latest end fact of the end facts `from` reads, as `FROM` and `WHERE`, by `end_time`, per
/// entity it ends, which the SQL expression `ended` names: `ended_id`, `ended_at` and
/// `ended_status`, plus each of `columns`' latest value under its alias ([`latest_by_end_sql`]).
fn latest_ends(from: &str, ended: &str, columns: &[(&str, &str)]) -> String {
    let latest = columns
        .iter()
        .fold(String::new(), |mut latest, &(column, alias)| {
            write!(latest, ", {}", latest_by_end_sql(column, alias)).expect("writes to a String");
            latest
        });
    format!(
        "(SELECT {ended} AS ended_id, toNullable(max(end_time)) AS ended_at, \
            toNullable(argMax(status, end_time)) AS ended_status{latest} \
         {from} GROUP BY ended_id)"
    )
}

/// The value of `column` on the row with the latest `end_time`, as `alias`; null when that row's
/// is.
pub fn latest_by_end_sql(column: &str, alias: &str) -> String {
    // `argMax` skips a null, so the latest value rides in a tuple.
    format!("tupleElement(argMax(tuple({column}), end_time), 1) AS {alias}")
}

/// When the request an OTel facet reports at `ts` began, `duration_ms` before it, as SQL: the
/// facet's record is sent once the request ends.
fn request_start(ts: &str, duration_ms: &str) -> String {
    format!("{ts} - toIntervalMillisecond({duration_ms})")
}

/// The status of the request a `core_llm_call_otel` facet timed: `ok`, unless a Claude Code facet
/// says its reply ended early.
fn request_status_sql() -> String {
    format!("coalesce(nullIf(attributes['{CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE}'], ''), 'ok')")
}

/// The `WITH` clause's scalar holding the session's current links: attempt and tier links run on
/// the session unit.
const SESSION_LINKS: &str = "session_link_rows";

/// The `WITH` clause's scalar holding the current links of the units the session's waits sit in
/// ([`wait_links_sql`]).
const WAIT_LINKS: &str = "wait_link_rows";

/// The `WITH` clause [`steps_sql`] reads for the sessions `sessions` names: [`SESSION_LINKS`] and
/// [`WAIT_LINKS`].
fn steps_with_sql(sessions: &str) -> String {
    // The steps name each set of links two or three times.
    format!(
        "WITH {}, {} ",
        links_scalar_sql(
            &current_links_sql(TenantCondition::Bound, &format!("unit IN {sessions}")),
            SESSION_LINKS,
        ),
        links_scalar_sql(&wait_links_sql(sessions), WAIT_LINKS),
    )
}

/// The model calls of the sessions `sessions` names that are a compaction's own request, as a
/// subquery of their ids: the call a compaction's row names, and every Claude Code call from
/// OTel, which is only ever a compaction's. Such a request summarizes the context rather than
/// reading what was added to it.
fn compaction_requests_sql(sessions: &str) -> String {
    format!(
        "SELECT assumeNotNull(llm_call_id) {compactions} AND llm_call_id IS NOT NULL \
         UNION ALL SELECT event_id {calls} AND stream = 'claude-code.otel'",
        compactions = of_sessions("core_compaction", sessions),
        calls = of_sessions("core_llm_call", sessions),
    )
}

/// The chain of each session `sessions` names that its tool results' context is measured against:
/// its model calls but the compactions' requests `requests` lists, as `chained_session`,
/// `chained_ts`, `chained_call`, `growth` and `has_shrunk`.
///
/// `growth` is what a call's prompt (its input, cache-read and cache-write tokens) grew by since
/// the call before it, less that call's output (its row's, else its Claude Code end fact's):
/// null for a first call, and for a call on another model than the call before it (served, else
/// requested), since another tokenizer counts the same context in other tokens. `has_shrunk` is
/// whether its prompt is smaller than that call's, whatever their models.
fn context_chain_sql(sessions: &str, requests: &str) -> String {
    let chain = format!(
        "SELECT call.session_id AS session_id, call.ts AS ts, call.event_id AS event_id, \
            toNullable({model}) AS model, \
            toNullable(toInt64(ifNull(call.input_uncached, 0) + ifNull(call.cache_read, 0) \
                + ifNull(call.cache_write_5m, 0) + ifNull(call.cache_write_1h, 0) \
                + toUInt64OrZero(call.attributes['grok-build.cache_creation_tokens']))) AS prompt, \
            toNullable(toInt64(coalesce(call.output, call_end.output, 0))) AS output \
         FROM (SELECT * {calls}) AS call \
         {generation} \
         LEFT JOIN (SELECT event_id, any(output) AS output {ends} GROUP BY event_id) \
            AS call_end ON call_end.event_id = call.event_id \
         WHERE call.event_id NOT IN ({requests})",
        calls = of_sessions("core_llm_call", sessions),
        model = crate::call_sql::EFFECTIVE_MODEL_SQL,
        generation = crate::call_sql::generation_join_sql(TenantCondition::Bound, sessions),
        ends = of_sessions_calls(
            "core_claude_code_llm_call_end",
            "event_id",
            "core_llm_call",
            sessions
        ),
    );
    // A smaller prompt on another model shrank too: a compaction followed by a call on another
    // model looks the same, and sizes counted by two tokenizers can't tell them apart.
    format!(
        "SELECT session_id AS chained_session, ts AS chained_ts, event_id AS chained_call, \
            if(model = lagInFrame(model) OVER chain, \
               prompt - lagInFrame(prompt) OVER chain - lagInFrame(output) OVER chain, NULL) \
               AS growth, \
            ifNull(prompt < lagInFrame(prompt) OVER chain, 0) AS has_shrunk \
         FROM ({chain}) \
         WINDOW chain AS (PARTITION BY session_id ORDER BY ts, event_id \
            ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)"
    )
}

/// Each tool call of the sessions `sessions` names whose latest end fact of `ends`
/// ([`latest_ends`]) has a result size, as `measured_call`; `first_reader_id`, the first call of
/// its session's chain from the result's end on, of the chain's priced reads `reads`
/// ([`context_reads_sql`]); `context_tokens`, the tokens the result added to that call's prompt:
/// that call's growth is what the results that ended since the call before it share by their size,
/// unrounded, so the shares add up to the growth, and it is null when the growth is null or
/// negative (a compaction dropped context), or no call followed; and `context_costs`, per billing
/// kind of the calls that read the result, what those tokens cost them, unrounded, empty when
/// `context_tokens` is null.
///
/// A result whose latest end has no size takes no share and is left out, so a Codex inner command,
/// whose size only its item facet holds, adds nothing twice.
fn tool_context_sql(sessions: &str, ends: &str, reads: &str) -> String {
    let results = format!(
        "SELECT tool.event_id AS result_call, tool.session_id AS result_session, \
            assumeNotNull(ending.ended_at) AS ended, ending.ended_result_size_bytes AS bytes \
         FROM (SELECT event_id, session_id {tools}) AS tool \
         INNER JOIN {ends} AS ending ON ending.ended_id = tool.event_id \
         WHERE bytes IS NOT NULL",
        tools = of_sessions("core_tool_call", sessions),
    );
    format!(
        "SELECT measured_call, reader AS first_reader_id, \
            if(growth >= 0 AND gap_bytes > 0, growth * bytes / gap_bytes, NULL) AS context_tokens, \
            arrayMap(kind -> (kind.1, context_tokens * kind.2), \
                if(context_tokens IS NULL, [], kinds)) AS context_costs \
         FROM (SELECT result.result_call AS measured_call, result.bytes AS bytes, \
                gap.growth AS growth, gap.reader AS reader, gap.kinds AS kinds, \
                sum(result.bytes) OVER (PARTITION BY result.result_session, gap.chained_ts) \
                   AS gap_bytes \
               FROM ({results}) AS result \
               ASOF LEFT JOIN (SELECT *, toNullable(chained_call) AS reader FROM ({reads})) AS gap \
                  ON gap.chained_session = result.result_session AND gap.chained_ts >= result.ended)"
    )
}

/// The buckets a model call fills with context it didn't read from cache, which is where a
/// result's tokens arrive.
const NEW_CONTEXT_BUCKETS: [TokenBucket; 3] = [
    TokenBucket::InputUncached,
    TokenBucket::CacheWrite5m,
    TokenBucket::CacheWrite1h,
];

/// `term` of each of `buckets`, as SQL added up; `term` takes the bucket's column and its price's
/// ([`TokenBucket::price_column`]).
fn bucket_sum_sql(buckets: &[TokenBucket], term: impl Fn(&str, &str) -> String) -> String {
    buckets
        .iter()
        .map(|bucket| term(bucket.as_str(), &bucket.price_column()))
        .collect::<Vec<_>>()
        .join(" + ")
}

/// The calls of the chain `chain` ([`context_chain_sql`]) of the sessions `sessions` names, as
/// `chained_session`, `chained_ts`, `chained_call`, `growth` and `kinds`: for a result this call
/// reads first, one tuple per billing kind of the calls that read it, holding the kind and what
/// one of the result's tokens costs those calls in nano-dollars, null when one of them has no
/// price, then whether any of them bills so.
///
/// The calls that read it are this call and the later ones in its context: this call charges its
/// new rate, what it charges new context, which no call reads from cache (the cost of its
/// uncached input and cache writes over their tokens); each later call its carried rate, what it
/// charges the context it carried (the cost of its cache reads and of the uncached input and cache
/// writes its growth didn't fill, over those tokens), until a call's prompt shrank, on any model,
/// since a compaction or a cleared result dropped context, which may have been this result. A
/// call with no growth, such as one on another model than the call before it whose prompt isn't
/// smaller, carries all of its tokens. A prompt that grew by less than the output before it, as
/// when a turn drops the reasoning a harness counts in output, keeps its context. Every price is
/// that of the sessions' stored call lines at the prices in force, so a rate is null when the call
/// has a bucket with tokens and no price, or no stored line.
fn context_reads_sql(sessions: &str, chain: &str) -> String {
    let tokens = |buckets: &[TokenBucket]| {
        bucket_sum_sql(buckets, |bucket, _| format!("ifNull({bucket}, 0)"))
    };
    let costs = |buckets: &[TokenBucket]| {
        bucket_sum_sql(buckets, |bucket, price| {
            format!("toFloat64(ifNull({bucket}, 0)) * ifNull({price}, 0) / 1000000")
        })
    };
    let read_buckets = [TokenBucket::CacheRead];
    let unpriced_buckets = bucket_sum_sql(
        &[NEW_CONTEXT_BUCKETS.as_slice(), &read_buckets].concat(),
        |bucket, price| format!("(ifNull({bucket}, 0) > 0) * isNull({price})"),
    );
    let lines = priced_session_call_lines_sql(sessions);
    // Each model call's new and carried context, from its lines, which a call with a Claude Code
    // iteration has one of per iteration. `unpriced_buckets` is nullable so a call with no lines
    // has none.
    let rates = format!(
        "SELECT llm_call_id, any(billing_kind) AS billing_kind, \
            toFloat64(sum({new_tokens})) AS new_tokens, sum({new_cost}) AS new_cost, \
            toFloat64(sum({read_tokens})) AS read_tokens, sum({read_cost}) AS read_cost, \
            toNullable(sum({unpriced_buckets})) AS unpriced_buckets \
         FROM {lines} GROUP BY llm_call_id",
        new_tokens = tokens(&NEW_CONTEXT_BUCKETS),
        new_cost = costs(&NEW_CONTEXT_BUCKETS),
        read_tokens = tokens(&read_buckets),
        read_cost = costs(&read_buckets),
    );
    // ClickHouse builds a join's hash table from its right side, so the chain goes there: the
    // rates also hold the calls only OTel saw and the compactions' requests, which it leaves out.
    let chained_rates = format!(
        "SELECT chained.chained_session AS session_id, chained.chained_ts AS ts, \
            chained.chained_call AS event_id, \
            ifNull(nullIf(rate.billing_kind, ''), 'unknown') AS billing_kind, \
            ifNull(rate.unpriced_buckets = 0, 0) AS is_priced, rate.new_tokens AS new_tokens, \
            rate.new_cost AS new_cost, rate.read_tokens AS read_tokens, \
            rate.read_cost AS read_cost, chained.growth AS growth, chained.has_shrunk AS has_shrunk \
         FROM ({rates}) AS rate \
         RIGHT JOIN ({chain}) AS chained ON rate.llm_call_id = chained.chained_call"
    );
    // A call's new tokens are its growth, at most what it didn't read from cache.
    let rated = format!(
        "SELECT session_id, ts, event_id, growth, billing_kind, \
            if(is_priced, if(new_tokens > 0, new_cost / new_tokens, 0), NULL) \
               AS new_nano_usd_per_token, \
            if(is_priced, \
               if(carried > 0, (read_cost + if(new_tokens > 0, \
                  new_cost * (new_tokens - grown) / new_tokens, 0)) / carried, 0), NULL) \
               AS carried_nano_usd_per_token, \
            sum(has_shrunk) OVER (PARTITION BY session_id \
                ORDER BY ts, event_id ROWS UNBOUNDED PRECEDING) AS context_id \
         FROM (SELECT *, greatest(least(toFloat64(ifNull(growth, 0)), new_tokens), 0) AS grown, \
                read_tokens + new_tokens - grown AS carried \
               FROM ({chained_rates}))"
    );
    let kinds = BillingKind::ALL.map(BillingKind::as_str);
    let later_totals: String = kinds
        .map(|kind| {
            format!(
                ", ifNull(sumIf(carried_nano_usd_per_token, billing_kind = '{kind}') \
                    OVER later, 0) AS carried_{kind}, \
                 countIf(billing_kind = '{kind}') OVER later AS readers_{kind}, \
                 countIf(carried_nano_usd_per_token IS NULL AND billing_kind = '{kind}') \
                    OVER later AS unpriced_{kind}"
            )
        })
        .concat();
    // Per billing kind, what one token of a result read first by this call costs: this call's new
    // rate when it bills so, and the carried rates of the later calls that bill so.
    let per_kind = kinds
        .map(|kind| {
            format!(
                "('{kind}', \
                  if(unpriced_{kind} > 0 \
                        OR (billing_kind = '{kind}' AND new_nano_usd_per_token IS NULL), NULL, \
                     carried_{kind} + if(billing_kind = '{kind}', new_nano_usd_per_token, 0)), \
                  billing_kind = '{kind}' OR readers_{kind} > 0)"
            )
        })
        .join(", ");
    // `later` is the calls after this one in its context, ordered latest first so each frame
    // starts at the same row: ClickHouse aggregates a frame whose start moves over again in full.
    format!(
        "SELECT session_id AS chained_session, ts AS chained_ts, event_id AS chained_call, \
            growth, arrayFilter(kind -> kind.3, [{per_kind}]) AS kinds \
         FROM (SELECT *{later_totals} FROM ({rated}) \
               WINDOW later AS (PARTITION BY session_id, context_id \
                  ORDER BY ts DESC, event_id DESC \
                  ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING))"
    )
}

/// The timeline's union: every step of the sessions `sessions` names, of the bound tenant, one
/// branch per step table, each the step header and its kind's columns; the query's `WITH` clause
/// is [`steps_with_sql`].
#[expect(
    clippy::too_many_lines,
    reason = "one branch per step table, each with its own end facts"
)]
fn steps_sql(sessions: &str) -> String {
    let session_links = links_from_scalar_sql(SESSION_LINKS);
    let requests = compaction_requests_sql(sessions);
    let request_status = request_status_sql();
    // A facet with neither a duration nor a status, as Codex's, says nothing of an end.
    let ended_status = format!(
        "if(duration_ms IS NULL AND attributes['{CLAUDE_CODE_REQUEST_STATUS_ATTRIBUTE}'] = '', \
            NULL, {request_status})"
    );
    let chain = context_chain_sql(sessions, &requests);
    // A Codex `response.completed` facet reaches its rollout call through its current `tier_of`
    // link; a Claude Code facet, and a facet counted as a call, share their call's `event_id`.
    // `any` keeps a non-null value, so each fact comes from whichever facet holds one; the
    // request's end is the `ts` of the facet that timed it or says how it ended.
    let otel = format!(
        "(SELECT facet_call AS otel_call, any(facet_ttft_ms) AS otel_ttft_ms, \
            any(facet_cost) AS otel_cost, any(facet_duration_ms) AS otel_duration_ms, \
            anyIf(facet_ts, facet_status IS NOT NULL) AS otel_ts, \
            any(facet_status) AS otel_status \
         FROM (SELECT event_id AS facet_call, ttft_ms AS facet_ttft_ms, \
                cost_reported_nano_usd AS facet_cost, duration_ms AS facet_duration_ms, \
                ts AS facet_ts, {ended_status} AS facet_status {facets} \
            UNION ALL SELECT assumeNotNull(link.parent_event_id), facet.ttft_ms, \
                facet.cost_reported_nano_usd, facet.duration_ms, facet.ts, {ended_status} \
            FROM core_llm_call_otel AS facet \
            INNER JOIN ({session_links}) AS link ON link.child_event_id = facet.event_id \
            WHERE {TENANT_PARAM_SQL} AND facet.session_id IN {sessions} \
                AND link.kind = 'tier_of') \
         GROUP BY otel_call)",
        facets = of_sessions_calls("core_llm_call_otel", "event_id", "core_llm_call", sessions),
    );
    // A facet counted as a call has no step header of its own. Its record is sent when the
    // request ends, so the call ends at its `ts` with the request's status and starts
    // `duration_ms` before it, or at `ts` when that is unknown, as the Claude Code normalizer's
    // header for a facet it promotes to a call does.
    let calls = format!(
        "(SELECT event_id, session_id, ts, stream, host, turn_id, parent_event_id, start_time, \
            end_time, status, requested_model, served_model, \
            nullIf(attributes['grok-build.stop_reason'], '') AS request_stop {calls} \
         UNION ALL SELECT facet.event_id, facet.session_id, facet.ts, facet.stream, facet.host, \
            facet.turn_id, NULL, \
            {facet_start}, facet.ts, timing.request_status, facet.requested_model, NULL, NULL \
         FROM ({facet_calls}) AS facet \
         LEFT JOIN (SELECT event_id AS timed_facet, any(duration_ms) AS duration_ms, \
                any({request_status}) AS request_status {facets} \
            GROUP BY timed_facet) AS timing ON timing.timed_facet = facet.event_id \
         WHERE facet.start_time IS NULL)",
        calls = of_sessions("core_llm_call", sessions),
        facet_calls = calls_sql(TenantCondition::Bound, &format!("session_id IN {sessions}")),
        facets = of_sessions("core_llm_call_otel", sessions),
        facet_start = request_start("facet.ts", "ifNull(timing.duration_ms, 0)"),
    );
    // A call with no end of its own, as a Claude Code transcript's, ended with the request its
    // facet reports, and started with it when the facet timed it.
    let ended = "call.end_time IS NULL AND otel.otel_status IS NOT NULL";
    let call_header = format!(
        "call.event_id AS event_id, call.session_id AS step_session, {source}, \
         {EFFECTIVE_TURN_SQL} AS step_turn_id, call.parent_event_id AS step_parent_id, \
         if({ended} AND otel.otel_duration_ms IS NOT NULL, {otel_start}, \
            coalesce(generation.generation_start, call.start_time)) AS step_start, \
         if({ended}, otel.otel_ts, coalesce(generation.generation_end, call.end_time)) AS step_end, \
         if({ended}, otel.otel_status, call.status) AS step_status",
        source = row_source("call", "call.ts"),
        otel_start = request_start("otel.otel_ts", "assumeNotNull(otel.otel_duration_ms)"),
    );
    let llm_calls = branch(
        "llm_call",
        &call_header,
        &[
            ("requested_model", "call.requested_model"),
            (
                "served_model",
                "coalesce(call.served_model, generation.response_model)",
            ),
            ("cost_reported_nano_usd", "otel.otel_cost"),
            ("ttft_ms", "coalesce(otel.otel_ttft_ms, generation.ttft_ms)"),
            (
                "stop_reason",
                "coalesce(stop.stop_reason, call.request_stop)",
            ),
            ("failed_attempt_count", "attempts.attempt_count"),
            ("prompt_growth_tokens", "chained.chained_growth"),
            ("has_shrunk", "chained.chained_has_shrunk"),
            (
                "is_compaction_request",
                &format!("call.event_id IN ({requests})"),
            ),
        ],
        &format!(
            "{calls} AS call {rewind} \
             {generation} \
             LEFT JOIN {otel} AS otel ON otel.otel_call = call.event_id \
             LEFT JOIN (SELECT event_id AS stopped_call, \
                    toNullable(argMax(stop_reason, ts)) AS stop_reason \
                {stops} GROUP BY stopped_call) AS stop ON stop.stopped_call = call.event_id \
             LEFT JOIN (SELECT assumeNotNull(parent_event_id) AS attempted_call, \
                    uniqExact(child_event_id) AS attempt_count \
                FROM ({session_links}) WHERE kind = 'attempt_of' GROUP BY attempted_call) \
                AS attempts ON attempts.attempted_call = call.event_id \
             LEFT JOIN (SELECT chained_call, growth AS chained_growth, \
                    toNullable(has_shrunk) AS chained_has_shrunk FROM ({chain})) \
                AS chained ON chained.chained_call = call.event_id",
            rewind = rewind_join_sql(TenantCondition::Bound, sessions),
            generation = crate::call_sql::generation_join_sql(TenantCondition::Bound, sessions),
            stops = of_sessions_calls(
                "core_claude_code_llm_call_end",
                "event_id",
                "core_llm_call",
                sessions
            ),
        ),
    );
    let turns = branch(
        "turn",
        &ended_header(
            "turn",
            None,
            "turn.parent_event_id",
            "coalesce(ending.ended_status, turn.status)",
        ),
        &[
            ("started_by", "turn.started_by"),
            ("codex_ttft_ms", "ending.ended_ttft_ms"),
            (
                "requested_model",
                "coalesce(nullIf(turn.attributes['grok-build.model'], ''), ending.run_model)",
            ),
            ("reported_input_tokens", "ending.ended_input"),
            ("reported_output_tokens", "ending.ended_output"),
        ],
        // A later prompt supersedes a turn missing its end report. Antigravity never reports turn
        // ends, so a follow-up prompt there says nothing about the earlier outcome.
        &format!(
            "(SELECT * REPLACE (coalesce(end_time, next_start) AS end_time, \
                if(end_time IS NULL AND next_start IS NOT NULL, 'superseded', status) AS status) \
             FROM (SELECT *, if(stream = 'antigravity.transcript', NULL, \
                    leadInFrame(toNullable(start_time)) OVER (PARTITION BY session_id \
                    ORDER BY start_time, event_id ROWS BETWEEN CURRENT ROW AND 1 FOLLOWING)) \
                    AS next_start {turns})) AS turn \
             LEFT JOIN {ends} AS ending ON ending.ended_id = turn.event_id",
            turns = of_sessions("core_turn", sessions),
            // A turn's end report names the turn in `turn_id` under an id of its own, as Claude
            // Code's are, or reuses the turn's id (`TurnEndRow`).
            ends = latest_ends(
                &of_sessions("core_turn_end", sessions),
                "ifNull(turn_id, event_id)",
                &[
                    ("codex_ttft_ms", "ended_ttft_ms"),
                    ("nullIf(attributes['grok-build.model'], '')", "run_model"),
                    // A partial ledger can omit entire subagents. Preserve it on the end
                    // fact but don't present its counters as totals for the turn.
                    (
                        "if(attributes['grok-build.usage_is_incomplete'] = 'true', NULL, \
                        toUInt64OrNull(attributes['grok-build.input_tokens']))",
                        "ended_input"
                    ),
                    (
                        "if(attributes['grok-build.usage_is_incomplete'] = 'true', NULL, \
                        toUInt64OrNull(attributes['grok-build.output_tokens']))",
                        "ended_output"
                    ),
                ],
            ),
        ),
    );
    // The stored tool slow thresholds (`slow_thresholds_insert_sql`) read the tool calls' end from
    // these steps, so a change to which end wins also bumps `SLOW_THRESHOLDS_VERSION`.
    let ends = latest_ends(
        &of_sessions_calls("core_tool_call_end", "event_id", "core_tool_call", sessions),
        "event_id",
        &[
            // Antigravity records execution start on the result step. The planner's
            // timestamp precedes dispatch and can cover several sequential tools.
            (
                "if(stream = 'antigravity.transcript', ts, NULL)",
                "execution_start",
            ),
            ("exit_code", "ended_exit_code"),
            ("result_size_bytes", "ended_result_size_bytes"),
            ("spawned_session_id", "ended_spawned_session_id"),
            ("spawned_agent_type", "ended_spawned_agent_type"),
        ],
    );
    let tool_calls = branch(
        "tool_call",
        // A tool call's parent is its row's, else its current `parent_tool_call` link's, which
        // Codex writes for an inner command in its session.
        &ended_header(
            "tool",
            Some("ending.execution_start"),
            "coalesce(tool.parent_event_id, parent_link.linked_parent)",
            &tool_call_status_sql("codex_facets", "ending.ended_status", "tool.status"),
        ),
        &[
            ("name", "tool.name"),
            ("tool_kind", "tool.kind"),
            ("category", "tool.category"),
            ("server", "tool.server"),
            // A Codex approval can live only on the wait end, which names the call directly.
            // Keep the decision row authoritative and never infer permission from a wait link.
            (
                "permission_decision",
                "coalesce(decided.decided_permission, approval.wait_permission)",
            ),
            (
                "decision_source",
                "coalesce(decided.decided_source, approval.wait_source)",
            ),
            (
                "exit_code",
                &tool_call_exit_code_sql("codex_facets", "ending.ended_exit_code"),
            ),
            (
                "result_size_bytes",
                &tool_call_result_size_sql("codex_facets", "ending.ended_result_size_bytes"),
            ),
            (
                "spawned_session_id",
                &tool_call_spawned_session_sql("codex_facets", "ending.ended_spawned_session_id"),
            ),
            ("codex_has_run", "otel.otel_has_run"),
            ("shell_stages", "shell.stages"),
            ("skill_name", "tool.skill_name"),
            // What ran, which Claude Code's result names, else what the call asked for.
            (
                "subagent_type",
                "coalesce(ending.ended_spawned_agent_type, tool.requested_agent_type)",
            ),
            ("error_type", "otel.otel_error_type"),
            ("bash_command_class", "span.span_bash_command_class"),
            ("permission_check_ms", "span.span_permission_check_ms"),
            ("shell_parse_status", "shell.parse_status"),
            ("context_tokens", "context.context_tokens"),
            ("first_reader_id", "context.first_reader_id"),
            ("context_costs", "context.context_costs"),
        ],
        &format!(
            "(SELECT * {tools}) AS tool \
             LEFT JOIN {ends} AS ending ON ending.ended_id = tool.event_id \
             LEFT JOIN {codex_facets} AS codex_facets ON codex_facets.facet_call = tool.event_id \
             LEFT JOIN {parents} AS parent_link ON parent_link.linked_child = tool.event_id \
             LEFT JOIN (SELECT event_id AS shell_call, any(stages) AS stages, \
                toNullable(any(parse_status)) AS parse_status {shells} \
                GROUP BY shell_call) AS shell ON shell.shell_call = tool.event_id \
             LEFT JOIN (SELECT tool_call_id AS decided_call, \
                toNullable(argMax(permission_decision, ts)) AS decided_permission, \
                toNullable(argMax(decision_source, ts)) AS decided_source {decisions} \
                GROUP BY decided_call \
                HAVING countIf(stream = 'claude-code.otel') = 0 \
                    OR uniqExact(permission_decision, decision_source) = 1) AS decided \
                ON decided.decided_call = tool.event_id \
             LEFT JOIN (SELECT session_id AS wait_session, attributes['codex.call_id'] AS wait_call, \
                any(permission_decision) AS wait_permission, any(decision_source) AS wait_source \
                {wait_ends} AND stream = 'codex.otel' AND notEmpty(attributes['codex.call_id']) \
                GROUP BY wait_session, wait_call \
                HAVING count() = 1 AND notEmpty(wait_permission) AND notEmpty(wait_source)) AS approval \
                ON approval.wait_session = tool.session_id AND approval.wait_call = tool.native_id \
                AND startsWith(tool.stream, 'codex.') \
             LEFT JOIN (SELECT event_id AS otel_call, any(codex_has_run) AS otel_has_run, \
                any(claude_code_error_type) AS otel_error_type {otel} \
                GROUP BY otel_call) AS otel ON otel.otel_call = tool.event_id \
             LEFT JOIN (SELECT tool_call_id AS span_call, \
                any(bash_command_class) AS span_bash_command_class, \
                any(permission_check_ms) AS span_permission_check_ms FROM ({spans}) \
                GROUP BY span_call) AS span ON span.span_call = tool.event_id \
             LEFT JOIN ({context}) AS context ON context.measured_call = tool.event_id",
            tools = of_sessions("core_tool_call", sessions),
            context = tool_context_sql(sessions, &ends, &context_reads_sql(sessions, &chain)),
            codex_facets = codex_tool_call_facets_sql(
                TenantCondition::Bound,
                &format!("session_id IN {sessions}")
            ),
            shells = of_sessions_calls(
                "core_tool_call_shell",
                "event_id",
                "core_tool_call",
                sessions
            ),
            decisions = of_sessions_calls(
                "core_tool_call_decision",
                "tool_call_id",
                "core_tool_call",
                sessions
            ),
            wait_ends = of_sessions("core_wait_end", sessions),
            otel = of_sessions_calls(
                "core_tool_call_otel",
                "event_id",
                "core_tool_call",
                sessions
            ),
            // The spans of the sessions' tool calls, wherever they are, by their bloom index.
            spans = claude_code_tool_call_spans_sql(
                TenantCondition::Bound,
                &format!(
                    "step_event_id IN (SELECT event_id {})",
                    of_sessions("core_tool_call", sessions)
                )
            ),
            parents = parent_links(&session_links),
        ),
    );
    let wait_links = links_from_scalar_sql(WAIT_LINKS);
    let waits = branch(
        "wait",
        // A wait's parent is its row's, else its current `parent_tool_call` link's, which
        // Claude Code writes in the wait's turn and Codex in its session.
        &ended_header(
            "wait",
            None,
            "coalesce(wait.parent_event_id, parent_link.linked_parent)",
            "coalesce(ending.ended_status, wait.status)",
        ),
        &[
            ("wait_kind", "wait.kind"),
            ("permission_decision", "ending.ended_decision"),
            ("decision_source", "ending.ended_source"),
        ],
        &format!(
            "(SELECT * {waits}) AS wait \
             LEFT JOIN {ends} AS ending ON ending.ended_id = wait.event_id \
             LEFT JOIN {parents} AS parent_link ON parent_link.linked_child = wait.event_id",
            waits = of_sessions("core_wait", sessions),
            ends = latest_ends(
                &format!(
                    "FROM ({})",
                    wait_ends_sql(
                        &of_sessions("core_wait_end", sessions),
                        &wait_links,
                        &[
                            "end_time",
                            "status",
                            "permission_decision",
                            "decision_source"
                        ],
                    )
                ),
                "ended_id",
                &[
                    ("permission_decision", "ended_decision"),
                    ("decision_source", "ended_source"),
                ],
            ),
            parents = parent_links(&wait_links),
        ),
    );
    let hook_runs = branch(
        "hook_run",
        &own_header("hook"),
        &[
            ("event", "hook.event"),
            ("command", "hook.command"),
            ("exit_code", "hook.exit_code"),
        ],
        &format!(
            "(SELECT * {}) AS hook",
            of_sessions("core_hook_run", sessions)
        ),
    );
    let compactions = branch(
        "compaction",
        &own_header("compaction"),
        &[
            ("trigger", "compaction.trigger"),
            ("tokens_before", "compaction.tokens_before"),
            (
                "tokens_after",
                "coalesce(compaction.tokens_after, compaction.tokens_after_estimated)",
            ),
            (
                "is_tokens_after_estimated",
                "compaction.tokens_after IS NULL AND compaction.tokens_after_estimated IS NOT NULL",
            ),
        ],
        &format!(
            "(SELECT * {}) AS compaction",
            of_sessions("core_compaction", sessions)
        ),
    );
    [turns, llm_calls, tool_calls, waits, hook_runs, compactions].join(" UNION ALL ")
}

/// The link queue's consumer that stores each session's timeline steps.
///
/// With [`SESSION_STEPS_VERSION`], it keys the consumer's batches in `core_link` and
/// [`SESSION_STEP_TABLE`].
pub const SESSION_STEPS_CONSUMER: &str = "core.session_steps";

/// The version of [`session_steps_insert_sql`]'s rule. A change to the rule, or to anything it
/// reads, bumps it, which stores every session again.
pub const SESSION_STEPS_VERSION: u32 = 13;

/// The core tables whose rows change a session's steps, as [`session_steps_insert_sql`] reads
/// them, and the session's end fact, which settles it at once.
///
/// The rule also reads `core_link`, whose batches queue their session themselves, and the
/// session's stored call lines, whose consumer queues it when it stores them.
pub const SESSION_STEPS_READS: [CoreTable; 19] = [
    CoreTable::SessionEnd,
    CoreTable::Turn,
    CoreTable::TurnEnd,
    CoreTable::LlmCall,
    CoreTable::LlmCallOtel,
    CoreTable::AntigravityGeneration,
    CoreTable::ClaudeCodeLlmCallEnd,
    CoreTable::ToolCall,
    CoreTable::ToolCallEnd,
    CoreTable::CodexToolCallItem,
    CoreTable::CodexToolCallCell,
    CoreTable::ToolCallShell,
    CoreTable::ToolCallDecision,
    CoreTable::ToolCallOtel,
    CoreTable::ClaudeCodeSpan,
    CoreTable::Wait,
    CoreTable::WaitEnd,
    CoreTable::HookRun,
    CoreTable::Compaction,
];

/// The sessions whose newest stored batch has a tool call whose context cost was priced at
/// another price catalog than the dictionaries hold now ([`price_digest_sql`]).
///
/// The consumer stores them again after a price edit and at startup. Columns `tenant` and
/// `session`, by tenant then session.
pub fn stale_session_steps_sql() -> String {
    format!(
        "SELECT DISTINCT toString(tenant_id) AS tenant, lower(hex(session_id)) AS session \
         FROM {SESSION_STEP_TABLE} \
         WHERE kind = 'tool_call' AND context_tokens IS NOT NULL \
            AND price_digest != {price_digest} \
            AND (tenant_id, session_id, linker_version, generation) IN ( \
                SELECT tenant_id, unit, newest.1, newest.2 FROM ( \
                    SELECT tenant_id, unit, {NEWEST_SESSION_STEP_BATCH_SQL} AS newest \
                    FROM core_link WHERE linker = '{SESSION_STEPS_CONSUMER}' \
                        AND kind = 'batch' GROUP BY tenant_id, unit)) \
         ORDER BY tenant, session",
        price_digest = price_digest_sql(),
    )
}

/// The `INSERT` that stores every step of the sessions `sessions` names as one batch, in session
/// then timeline order.
///
/// `sessions` is the right side of an `IN`: a subquery or a tuple of session ids, such as
/// `(toFixedString(unhex({session:String}), 16))` for the one session a settle stores. Each
/// session's steps are the same whichever sessions share the statement. The tenant is the one the
/// `tenant_id` parameter binds, and the batch the one the `linker_version` and `generation`
/// parameters name. Each row is a step with its core row's `ts` (execution start for an
/// Antigravity tool with a result), `stream` and `host`, its
/// timeline facts as stored (a shell call's stages include those that name no program, which the
/// timeline's read leaves out), the columns only the Tools page reads: a tool call's facts,
/// context and its context's cost at the prices in force, and a model call's place in its
/// session's chain, then the digest of the price catalog that priced it ([`price_digest_sql`]).
pub fn session_steps_insert_sql(sessions: &str) -> String {
    let columns = SESSION_STEP_COLUMNS
        .iter()
        .map(|column| column.name)
        .collect::<Vec<_>>()
        .join(", ");
    let facts = fact_columns()
        .map(|(column, _)| column)
        .collect::<Vec<_>>()
        .join(", ");
    // The `INSERT` maps columns by position, so the outer `SELECT` lists them as the table's
    // columns, by name from the inner one.
    format!(
        "INSERT INTO {SESSION_STEP_TABLE} ({columns}) {with}SELECT {columns} FROM ( \
         SELECT {{tenant_id:UUID}} AS tenant_id, step_session AS session_id, \
            {{linker_version:UInt32}} AS linker_version, {{generation:UInt64}} AS generation, \
            event_id, step_ts AS ts, step_stream AS stream, step_host AS host, kind, \
            step_turn_id AS turn_id, step_parent_id AS parent_id, step_start AS start, \
            step_end AS end, step_status AS status, {facts}, {price_digest} AS price_digest \
         FROM ({steps})) \
         ORDER BY session_id, start, event_id",
        with = steps_with_sql(sessions),
        price_digest = price_digest_sql(),
        steps = steps_sql(sessions),
    )
}

#[cfg(test)]
mod tests {
    use scry_schema::SESSION_STEP_COLUMNS;

    use super::*;
    use crate::SESSIONS_PARAM_SQL;
    use crate::test_util::assert_digest_covers_the_dictionaries_read;

    #[test]
    fn the_steps_rule_reads_exactly_the_tables_that_queue_a_session() {
        let sql = session_steps_insert_sql(SESSIONS_PARAM_SQL);
        // A table's name followed by a character no table name holds, so `core_tool_call` doesn't
        // match inside `core_tool_call_end`.
        let names = |table: &str| {
            sql.match_indices(table).any(|(at, _)| {
                sql[at + table.len()..]
                    .chars()
                    .next()
                    .is_none_or(|next| !(next.is_ascii_alphanumeric() || next == '_'))
            })
        };
        let read: Vec<CoreTable> = CoreTable::ALL
            .iter()
            .copied()
            .filter(|table| names(table.as_str()))
            .collect();
        // The session's end fact queues it too, though the rule doesn't read it.
        let queued: Vec<CoreTable> = CoreTable::ALL
            .iter()
            .copied()
            .filter(|table| SESSION_STEPS_READS.contains(table))
            .collect();
        let expected: Vec<CoreTable> = CoreTable::ALL
            .iter()
            .copied()
            .filter(|table| read.contains(table) || *table == CoreTable::SessionEnd)
            .collect();
        assert_eq!(queued, expected);
    }

    #[test]
    fn the_price_digest_covers_every_dictionary_the_steps_rule_prices_with() {
        assert_digest_covers_the_dictionaries_read(&session_steps_insert_sql(SESSIONS_PARAM_SQL));
    }

    #[test]
    fn the_steps_rule_fills_every_stored_column_in_table_order() {
        // The batch's key and the step header the rule's inner `SELECT` names before the facts,
        // and the price digest after them.
        let header = [
            "tenant_id",
            "session_id",
            "linker_version",
            "generation",
            "event_id",
            "ts",
            "stream",
            "host",
            "kind",
            "turn_id",
            "parent_id",
            "start",
            "end",
            "status",
        ];
        let filled: Vec<&str> = header
            .into_iter()
            .chain(fact_columns().map(|(column, _)| column))
            .chain(["price_digest"])
            .collect();
        let stored: Vec<&str> = SESSION_STEP_COLUMNS
            .iter()
            .map(|column| column.name)
            .collect();
        assert_eq!(stored, filled);
    }
}
