-- Core's records views: what `query_sql`, monitors and the features read. Each runs as its reader
-- (SQL SECURITY INVOKER), so every table it reads applies that table's row policy, and each read in
-- it filters by the tenant and the range from the settings a query sends, SQL_scry_tenant, and
-- SQL_scry_from and SQL_scry_to in nanoseconds since the epoch, or by a bound its comment names.
-- Each is named by its grain and declares its columns, so CREATE VIEW doesn't analyze its body and
-- the runner sends no settings.

-- core_link has no ts, so the links are bounded by their units: the sessions and turns of the
-- model calls in the range. A unit's current links are its newest batch: the highest
-- (linker_version, generation), ties broken by the higher _block_number.
CREATE VIEW IF NOT EXISTS links
(
    tenant_id       UUID COMMENT 'The tenant whose link it is.',
    linker          LowCardinality(String) COMMENT 'The linker that wrote the link, such as `codex.tier`.',
    unit            FixedString(16) COMMENT 'The session or turn the linker linked as one unit.',
    kind            LowCardinality(String) COMMENT 'The edge kind, such as `tier_of`, or `batch` for the batch header row.',
    child_event_id  FixedString(16) COMMENT 'The `event_id` of the child row.',
    parent_event_id Nullable(FixedString(16)) COMMENT 'The `event_id` of the parent row, or null on a batch header row.'
)
SQL SECURITY INVOKER
AS WITH units AS (
    SELECT session_id FROM core_llm_call
    WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
      AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
      AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
    UNION ALL
    SELECT assumeNotNull(turn_id) FROM core_llm_call
    WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
      AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
      AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
      AND turn_id IS NOT NULL)
SELECT tenant_id, linker, unit, kind, child_event_id, parent_event_id
FROM core_link
WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
  AND unit IN units
  AND (linker, unit, linker_version, generation, _block_number) IN (
      SELECT linker, unit, newest.1, newest.2, newest.3 FROM (
          SELECT linker, unit, max((linker_version, generation, _block_number)) AS newest
          FROM core_link
          WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
            AND unit IN units
            AND kind = 'batch'
          GROUP BY linker, unit))
COMMENT 'One row per current link of a session or turn that has a model call in the range.';

CREATE VIEW IF NOT EXISTS errors
(
    tenant_id       UUID COMMENT 'The tenant whose error it is.',
    error_id        FixedString(16) COMMENT 'The error''s `event_id`.',
    ts              DateTime64(9, 'UTC') COMMENT 'When the request failed.',
    session_id      FixedString(16) COMMENT 'The session of the failed request.',
    turn_id         Nullable(FixedString(16)) COMMENT 'Its turn, or null when the harness doesn''t record one.',
    llm_call_id     Nullable(FixedString(16)) COMMENT 'The model call the request was for, or null when none is known.',
    harness         String COMMENT 'The harness that wrote the error, from its stream''s owner, such as `codex`.',
    class           LowCardinality(Nullable(String)) COMMENT 'The error''s class as the harness or provider names it, such as `overloaded_error`, or null when unknown.',
    http_status     Nullable(UInt16) COMMENT 'The HTTP status of the failed response, or null when none.',
    provider        LowCardinality(Nullable(String)) COMMENT 'The model provider that refused the request, or null when unknown.',
    is_retryable    Nullable(Bool) COMMENT 'Whether the harness retries the request, or null when unknown.',
    is_cost_unknown Bool COMMENT 'Whether the request failed for good at a cost no surface reports.'
)
SQL SECURITY INVOKER
AS SELECT tenant_id, event_id AS error_id, ts, session_id, turn_id, llm_call_id,
    toString(splitByChar('.', stream)[1]) AS harness, class, http_status, provider, is_retryable,
    is_cost_unknown
FROM core_error
WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
  AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
  AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
COMMENT 'One row per failed model request in the range.';

-- The range bounds when a run was due, which the table's key holds.
CREATE VIEW IF NOT EXISTS monitor_runs
(
    tenant_id       UUID COMMENT 'The tenant whose monitor ran.',
    run_id          UUID COMMENT 'The run''s id.',
    monitor_id      UUID COMMENT 'The monitor that ran. A built-in monitor has one id in every tenant.',
    scheduled_at    DateTime64(9, 'UTC') COMMENT 'When the run was due, which keys it with the tenant and the monitor.',
    ran_at          DateTime64(9, 'UTC') COMMENT 'When the run finished.',
    range_start     DateTime64(9, 'UTC') COMMENT 'The start of the range the run read, included.',
    range_end       DateTime64(9, 'UTC') COMMENT 'The end of the range the run read, excluded.',
    status          LowCardinality(String) COMMENT 'How the run went: `ok`, `query_failed`, `rows_unfit` or `write_failed`.',
    groups_returned UInt32 COMMENT 'The groups the query returned, or a match monitor''s rows by key.',
    crossing        String COMMENT 'The groups that crossed, with their values, as a JSON list of `{group, severity, value}`.',
    alert_ids       Array(UUID) COMMENT 'The monitor''s firing alerts after the run.',
    elapsed_ms      Nullable(UInt64) COMMENT 'How long ClickHouse reported the run''s query took, or null when it reported nothing.',
    rows_read       Nullable(UInt64) COMMENT 'The rows ClickHouse reported the run''s query read, or null when it reported nothing.',
    bytes_read      Nullable(UInt64) COMMENT 'The bytes ClickHouse reported the run''s query read, or null when it reported nothing.',
    error           String COMMENT 'ClickHouse''s message on `query_failed`, why the rows didn''t fit on `rows_unfit`, and empty otherwise.'
)
SQL SECURITY INVOKER
AS SELECT tenant_id, run_id, monitor_id, scheduled_at, ran_at, range_start, range_end, status,
    groups_returned, crossing, alert_ids, elapsed_ms, rows_read, bytes_read, error
FROM core_monitor_run
WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
  AND scheduled_at >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
  AND scheduled_at < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
COMMENT 'One row per run of a monitor due in the range: when it ran, the range it read, how it went, the groups that crossed, its firing alerts after it, and what ClickHouse read for it. Runs are kept 7 days.';

CREATE VIEW IF NOT EXISTS tool_calls
(
    tenant_id        UUID COMMENT 'The tenant whose call it is.',
    tool_call_id     FixedString(16) COMMENT 'The tool call''s `event_id`.',
    ts               DateTime64(9, 'UTC') COMMENT 'When the call started.',
    session_id       FixedString(16) COMMENT 'The call''s session.',
    turn_id          Nullable(FixedString(16)) COMMENT 'The call''s turn, or null when the harness records none.',
    harness          String COMMENT 'The harness that wrote the call, such as `claude-code`.',
    tool             LowCardinality(String) COMMENT 'The tool''s name as its harness spells it, such as `Bash`.',
    kind             LowCardinality(String) COMMENT 'What runs the tool: `builtin`, `mcp`, `skill` or `subagent`.',
    category         LowCardinality(String) COMMENT 'What the tool does, such as `shell`, or empty when its harness doesn''t say.',
    arguments_digest Nullable(String) COMMENT 'The first 8 bytes of the arguments'' SHA-256, in hex, or null with no arguments.',
    end_time         Nullable(DateTime64(9, 'UTC')) COMMENT 'When the call ended, from its end record at any time, else its own row, or null.',
    status           String COMMENT 'How it ended, such as `ok` or `error`: its Codex item''s status, else its cell''s, else its end''s, else its row''s.'
)
SQL SECURITY INVOKER
AS WITH
    calls AS (
        SELECT tenant_id, event_id, ts, stream, session_id, turn_id, name, kind, category,
            arguments_digest, end_time, status
        FROM core_tool_call
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')),
    -- An end is read whenever it arrived, so a call's end doesn't depend on the range.
    call_end AS (
        SELECT event_id, 1 AS has_end, any(end_time) AS end_time, any(status) AS status FROM core_tool_call_end
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND event_id IN (SELECT event_id FROM calls)
        GROUP BY event_id),
    -- A Codex call's item, else its cell, holds its status, which its end record doesn't. The
    -- status rule is scry-query's tool_call_status_sql over codex_tool_call_facets_sql
    -- (crates/query/src/tool_call_sql.rs), written out here, so a change to one changes the other.
    facets AS (
        SELECT event_id, coalesce(anyIf(status, is_item), anyIf(status, NOT is_item)) AS status
        FROM (SELECT event_id, status, true AS is_item FROM core_codex_tool_call_item
              WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND event_id IN (SELECT event_id FROM calls)
              UNION ALL
              SELECT event_id, status, false FROM core_codex_tool_call_cell
              WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND event_id IN (SELECT event_id FROM calls))
        GROUP BY event_id)
-- A left join's missing row reads as defaults, so has_end tells a call with no end record.
SELECT call.tenant_id AS tenant_id, call.event_id AS tool_call_id, call.ts AS ts,
    call.session_id AS session_id, call.turn_id AS turn_id,
    toString(splitByChar('.', call.stream)[1]) AS harness, call.name AS tool,
    call.kind AS kind, ifNull(call.category, '') AS category,
    leftPad(lower(hex(call.arguments_digest)), 16, '0') AS arguments_digest,
    if(call_end.has_end = 1, toNullable(call_end.end_time), call.end_time) AS end_time,
    toString(coalesce(facets.status, if(call_end.has_end = 1, toNullable(call_end.status), NULL), call.status)) AS status
FROM calls AS call
LEFT JOIN call_end ON call_end.event_id = call.event_id
LEFT JOIN facets ON facets.event_id = call.event_id
COMMENT 'One row per tool call that started in the range, with its arguments'' digest, its end and how it ended.';

-- The model calls and their priced lines read the stored lines in the range, from each session's
-- newest batch, with whose usage each is. Both copy scry-query's stored_call_lines_sql, and
-- llm_usage_lines its priced_rows_sql, so a change to one goes into the others.
CREATE VIEW IF NOT EXISTS llm_calls
(
    tenant_id                 UUID COMMENT 'The tenant whose call it is.',
    llm_call_id               FixedString(16) COMMENT 'The call''s `event_id`.',
    ts                        DateTime64(9, 'UTC') COMMENT 'When the call''s record places it: a transcript call''s start, an OTel-reported call''s end.',
    session_id                FixedString(16) COMMENT 'The call''s session.',
    turn_id                   Nullable(FixedString(16)) COMMENT 'The call''s turn, or null when the harness records none.',
    host                      LowCardinality(String) COMMENT 'The host the call ran on.',
    harness                   String COMMENT 'The harness that wrote the call, from its stream''s owner, such as `claude-code`.',
    model                     String COMMENT 'The served model, else the requested, or empty when unknown.',
    requested_model           LowCardinality(String) COMMENT 'The model the call asked for, or empty when unknown.',
    speed                     String COMMENT 'The call''s speed, such as `fast`: Codex''s from its tier facet, Claude Code''s served speed, else its attempt''s requested one, or empty when unknown.',
    service_tier              String COMMENT 'The call''s service tier, Codex''s from its tier facet, or empty when unknown.',
    region                    String COMMENT 'Claude Code''s inference region, or empty when unknown.',
    account                   String COMMENT 'The account the call ran on, from its OTel record, or for a call on no login its harness install''s id, or empty when unknown.',
    account_kind              LowCardinality(String) COMMENT 'What `account` is: `login` for an account a harness login names, `install` for a harness install''s id when the call ran on no login (an API key or a cloud provider), or empty when the account is unknown.',
    started_by                LowCardinality(String) COMMENT 'Who started the call''s turn, `person` or `harness`, or empty when the harness doesn''t record it.',
    person_id                 String COMMENT 'Whose usage it is, as the person''s id: the person of the `scry.person` its OTel record''s sender named, else, unless its account is shared, its account''s person, else its email''s, else its host''s, or empty when no identity names one.',
    turn_start                DateTime64(9, 'UTC') COMMENT 'When the call''s turn started, else the call''s `ts`.',
    input_uncached            Nullable(UInt64) COMMENT 'The call''s uncached input tokens, or null when unknown.',
    cache_read                Nullable(UInt64) COMMENT 'The call''s cache read tokens, or null when unknown.',
    cache_write_5m            Nullable(UInt64) COMMENT 'The call''s five-minute cache write tokens, or null when unknown.',
    cache_write_1h            Nullable(UInt64) COMMENT 'The call''s one-hour cache write tokens, or null when unknown.',
    cache_write_unspecified   Nullable(UInt64) COMMENT 'Cache write tokens whose lifetime the harness did not report, or null when unknown.',
    output                    Nullable(UInt64) COMMENT 'The call''s output tokens: its row''s, else its Claude Code end fact''s, or null when unknown.',
    duration_ms               Nullable(UInt64) COMMENT 'How long the request took, in milliseconds: Claude Code''s and Grok Build''s from OTel request records, Codex''s from its `codex.sampling` span, which holds its HTTP retries and the whole stream, or null when unknown or when the span ends before it starts.',
    ttft_ms                   Nullable(UInt64) COMMENT 'Milliseconds to the first token: Claude Code''s from its OTel `api_request`, Codex''s from its `response.completed` facet, or null when unknown.',
    attempts                  Nullable(UInt64) COMMENT 'The HTTP attempts the call took: 1 plus the failed attempts retried before it, for a call that names its own attempt (Claude Code), else null, as Codex retries inside its sampling span and records none.'
)
SQL SECURITY INVOKER
AS SELECT tenant_id, llm_call_id, ts, session_id, turn_id, host, harness, call_model AS model,
    requested_model, speed, service_tier, region, account, account_kind, started_by, person_id, turn_start,
    call_input_uncached AS input_uncached, call_cache_read AS cache_read,
    call_cache_write_5m AS cache_write_5m, call_cache_write_1h AS cache_write_1h,
    cache_write_unspecified, call_output AS output, duration_ms, ttft_ms, attempts
FROM (
    SELECT stored.*,
        -- Whose usage it is: the person of the scry.person its OTel record's sender named, else,
        -- unless its account is shared, its account's person, else its email's, else its host's.
        -- People are settings, so they are read here.
        ifNull(toString(coalesce(scry_person_person_id,
            if(is_shared_account, NULL, coalesce(account_person_id, email_person_id)), host_person_id)), '')
            AS person_id
    FROM (
        SELECT * FROM core_llm_call_line
        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
          -- A session's newest batch is its newest header, so a line an older batch stored never
          -- counts, merged or not.
          AND (session_id, linker_version, generation) IN (
              SELECT unit, newest.1, newest.2 FROM (
                  SELECT unit, max((linker_version, generation)) AS newest FROM core_link
                  WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND linker = 'core.call_lines' AND kind = 'batch'
                    AND unit IN (
                        SELECT session_id FROM core_llm_call_line
                        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
                          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC'))
                  GROUP BY unit))) AS stored
    -- Joins on core_people, never a dictionary: the readers' row policy binds a table, while a
    -- dictionary lookup takes any tenant's key.
    LEFT JOIN (
        SELECT identity AS scry_person_identity, person_id AS scry_person_person_id
        FROM core_people WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND identity_kind = 'scry_person') AS scry_person_people
        ON scry_person_people.scry_person_identity = stored.scry_person
    LEFT JOIN (
        SELECT identity AS account_identity, person_id AS account_person_id, is_shared AS is_shared_account
        FROM core_people WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND identity_kind = 'account') AS account_people
        ON account_people.account_identity = stored.account
    LEFT JOIN (
        SELECT identity AS email_identity, person_id AS email_person_id
        FROM core_people WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND identity_kind = 'email') AS email_people
        ON email_people.email_identity = stored.user_email
    LEFT JOIN (
        SELECT identity AS host_identity, person_id AS host_person_id
        FROM core_people WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND identity_kind = 'host') AS host_people
        ON host_people.host_identity = toString(stored.host)
) AS call_line
WHERE line = 1
COMMENT 'One row per model call in the range, with who and what it is attributed to, and how long it took. It reads its sessions'' newest batch headers at any time.';

CREATE VIEW IF NOT EXISTS llm_usage_lines
(
    tenant_id                               UUID COMMENT 'The tenant whose call it is.',
    llm_call_id                             FixedString(16) COMMENT 'The call''s `event_id`.',
    ts                                      DateTime64(9, 'UTC') COMMENT 'When the call''s record places it: a transcript call''s start, an OTel-reported call''s end.',
    session_id                              FixedString(16) COMMENT 'The call''s session.',
    turn_id                                 Nullable(FixedString(16)) COMMENT 'The call''s turn, or null when the harness records none.',
    host                                    LowCardinality(String) COMMENT 'The host the call ran on.',
    harness                                 String COMMENT 'The harness that wrote the call, from its stream''s owner, such as `claude-code`.',
    model                                   String COMMENT 'The call''s served model, else its requested, the same on each of its lines, or empty when unknown.',
    requested_model                         LowCardinality(String) COMMENT 'The model the call asked for, or empty when unknown.',
    speed                                   String COMMENT 'The call''s speed, such as `fast`: Codex''s from its tier facet, Claude Code''s served speed, else its attempt''s requested one, or empty when unknown.',
    service_tier                            String COMMENT 'The call''s service tier, Codex''s from its tier facet, or empty when unknown.',
    region                                  String COMMENT 'Claude Code''s inference region, or empty when unknown.',
    account                                 String COMMENT 'The account the call ran on, from its OTel record, or for a call on no login its harness install''s id, or empty when unknown.',
    account_kind                            LowCardinality(String) COMMENT 'What `account` is: `login` for an account a harness login names, `install` for a harness install''s id when the call ran on no login (an API key or a cloud provider), or empty when the account is unknown.',
    started_by                              LowCardinality(String) COMMENT 'Who started the call''s turn, `person` or `harness`, or empty when the harness doesn''t record it.',
    person_id                               String COMMENT 'Whose usage it is, as `llm_calls` names it, or empty when no identity names one.',
    turn_start                              DateTime64(9, 'UTC') COMMENT 'When the call''s turn started, else the call''s `ts`.',
    billing_kind                            String COMMENT 'How the call bills: `included`, `overflow`, `metered` or `unknown`.',
    line_count                              UInt64 COMMENT 'How many lines the call has. Each repeats the call''s facts, so count calls with `uniqExact(llm_call_id)`.',
    call_prompt_tokens                      UInt64 COMMENT 'The call''s own input-side tokens: uncached input, cache read and cache write.',
    iteration                               Nullable(UInt32) COMMENT 'The line''s position among its call''s Claude Code iterations, from 0, or null for a call''s own usage.',
    line_model                              String COMMENT 'The line''s model: its iteration''s, else the call''s, or empty when unknown.',
    priced_model                            String COMMENT 'The model whose prices apply: the model''s alias (`model_aliases`) first, then the model itself when prices hold its own rows, else the catalog model of its first matching rule, else the model itself.',
    is_aliased                              Bool COMMENT 'Whether the priced model isn''t the line''s model.',
    input_uncached                          Nullable(UInt64) COMMENT 'The line''s uncached input tokens, or null when unknown.',
    cache_read                              Nullable(UInt64) COMMENT 'The line''s cache read tokens, or null when unknown.',
    cache_write_5m                          Nullable(UInt64) COMMENT 'The line''s five-minute cache write tokens, or null when unknown.',
    cache_write_1h                          Nullable(UInt64) COMMENT 'The line''s one-hour cache write tokens, or null when unknown.',
    cache_write_unspecified                 Nullable(UInt64) COMMENT 'Cache write tokens whose lifetime the harness did not report. A nonzero count leaves the line unpriced.',
    output                                  Nullable(UInt64) COMMENT 'The line''s output tokens, or null when unknown.',
    prompt_tokens                           UInt64 COMMENT 'The line''s input-side tokens.',
    prompt_tier                             String COMMENT '`long` when the prompt passes its priced model''s long-prompt size, else `base`.',
    context_window_tokens                   Nullable(UInt64) COMMENT 'The priced model''s context window, or null when unknown.',
    cost_estimated_nano_usd                 Nullable(UInt64) COMMENT 'The line''s tokens at the prices in force, in billionths of a dollar, or null when every count is missing or a bucket with tokens has no price.',
    price_input_uncached_nano_usd_per_mtok  Nullable(UInt64) COMMENT 'The price in force for the line''s priced model''s uncached input, in billionths of a dollar per million tokens, or null when none is.',
    price_cache_read_nano_usd_per_mtok      Nullable(UInt64) COMMENT 'The price in force for the line''s priced model''s cache reads, in billionths of a dollar per million tokens, or null when none is.',
    price_cache_write_5m_nano_usd_per_mtok  Nullable(UInt64) COMMENT 'The price in force for the line''s priced model''s five-minute cache writes, in billionths of a dollar per million tokens, or null when none is.',
    price_cache_write_1h_nano_usd_per_mtok  Nullable(UInt64) COMMENT 'The price in force for the line''s priced model''s one-hour cache writes, in billionths of a dollar per million tokens, or null when none is.',
    price_output_nano_usd_per_mtok          Nullable(UInt64) COMMENT 'The price in force for the line''s priced model''s output, in billionths of a dollar per million tokens, or null when none is.'
)
SQL SECURITY INVOKER
AS SELECT tenant_id, llm_call_id, ts, session_id, turn_id, host, harness, model,
    requested_model,
    speed, service_tier, region, account, account_kind, started_by, person_id, turn_start, billing_kind,
    line_count, call_prompt_tokens, iteration, line_model, priced_model, is_aliased, input_uncached,
    cache_read, cache_write_5m, cache_write_1h, cache_write_unspecified, output, prompt_tokens, prompt_tier,
    context_window_tokens,
    -- Unpriced when it has writes of unknown lifetime, no counts at all, or a bucket with tokens
    -- and no price, as in priced_rows_sql. Short-circuit AND and OR over these lookups took 2 GiB
    -- on a day of real calls, 54 MiB this way.
    if((ifNull(cache_write_unspecified, 0) > 0) + isNull(coalesce(input_uncached, cache_read, cache_write_5m, cache_write_1h, output))
        + (ifNull(input_uncached, 0) > 0) * isNull(price_input_uncached_nano_usd_per_mtok) + (ifNull(cache_read, 0) > 0) * isNull(price_cache_read_nano_usd_per_mtok) + (ifNull(cache_write_5m, 0) > 0) * isNull(price_cache_write_5m_nano_usd_per_mtok) + (ifNull(cache_write_1h, 0) > 0) * isNull(price_cache_write_1h_nano_usd_per_mtok) + (ifNull(output, 0) > 0) * isNull(price_output_nano_usd_per_mtok) > 0, NULL,
        toUInt64(intDiv(toUInt128(ifNull(input_uncached, 0)) * toUInt128(ifNull(price_input_uncached_nano_usd_per_mtok, 0)) + toUInt128(ifNull(cache_read, 0)) * toUInt128(ifNull(price_cache_read_nano_usd_per_mtok, 0)) + toUInt128(ifNull(cache_write_5m, 0)) * toUInt128(ifNull(price_cache_write_5m_nano_usd_per_mtok, 0)) + toUInt128(ifNull(cache_write_1h, 0)) * toUInt128(ifNull(price_cache_write_1h_nano_usd_per_mtok, 0)) + toUInt128(ifNull(output, 0)) * toUInt128(ifNull(price_output_nano_usd_per_mtok, 0)) + 500000, 1000000))) AS cost_estimated_nano_usd,
    -- Every bucket's price on each line, whichever buckets it used, so a reader can price other
    -- tokens at the line's rates.
    price_input_uncached_nano_usd_per_mtok, price_cache_read_nano_usd_per_mtok, price_cache_write_5m_nano_usd_per_mtok, price_cache_write_1h_nano_usd_per_mtok,
    price_output_nano_usd_per_mtok
FROM (
    -- The price in force for each bucket: the exact service tier and region first, then a price
    -- that names neither.
    SELECT *, coalesce(
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'input_uncached', service_tier, if(speed = '', 'standard', speed), region, prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'input_uncached', '', if(speed = '', 'standard', speed), region, prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'input_uncached', service_tier, if(speed = '', 'standard', speed), '', prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'input_uncached', '', if(speed = '', 'standard', speed), '', prompt_tier), toDate(ts))) AS price_input_uncached_nano_usd_per_mtok,
        coalesce(
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_read', service_tier, if(speed = '', 'standard', speed), region, prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_read', '', if(speed = '', 'standard', speed), region, prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_read', service_tier, if(speed = '', 'standard', speed), '', prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_read', '', if(speed = '', 'standard', speed), '', prompt_tier), toDate(ts))) AS price_cache_read_nano_usd_per_mtok,
        coalesce(
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_write_5m', service_tier, if(speed = '', 'standard', speed), region, prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_write_5m', '', if(speed = '', 'standard', speed), region, prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_write_5m', service_tier, if(speed = '', 'standard', speed), '', prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_write_5m', '', if(speed = '', 'standard', speed), '', prompt_tier), toDate(ts))) AS price_cache_write_5m_nano_usd_per_mtok,
        coalesce(
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_write_1h', service_tier, if(speed = '', 'standard', speed), region, prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_write_1h', '', if(speed = '', 'standard', speed), region, prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_write_1h', service_tier, if(speed = '', 'standard', speed), '', prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'cache_write_1h', '', if(speed = '', 'standard', speed), '', prompt_tier), toDate(ts))) AS price_cache_write_1h_nano_usd_per_mtok,
        coalesce(
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'output', service_tier, if(speed = '', 'standard', speed), region, prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'output', '', if(speed = '', 'standard', speed), region, prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'output', service_tier, if(speed = '', 'standard', speed), '', prompt_tier), toDate(ts)),
            dictGetOrNull('dict_prices', 'nano_usd_per_mtok', (priced_model, 'output', '', if(speed = '', 'standard', speed), '', prompt_tier), toDate(ts))) AS price_output_nano_usd_per_mtok
    FROM (
        SELECT *, toBool(priced_model != line_model) AS is_aliased,
            if(ifNull(prompt_tokens > dictGetOrNull('dict_models', 'long_prompt_above_tokens',
                tuple(priced_model), toDate(ts)), 0), 'long', 'base') AS prompt_tier,
            dictGetOrNull('dict_models', 'context_window_tokens', tuple(priced_model), toDate(ts))
                AS context_window_tokens
        FROM (
            -- The model's alias (model_aliases) first, then the model itself when prices hold its
            -- own rows, else the catalog model of its first matching rule by position, else the
            -- model itself, as scry-query's priced lines resolve it.
            SELECT *,
                if(dictGetOrNull('dict_prices', 'nano_usd_per_mtok',
                        (named_model, 'input_uncached', '', 'standard', '', 'base'), toDate(ts))
                        IS NOT NULL,
                    named_model,
                    ifNull(nullIf(arrayFirst(rule -> multiIf(
                            rule.2 = 'equals', named_model = rule.3,
                            rule.2 = 'starts_with', startsWith(named_model, rule.3),
                            position(named_model, rule.3) > 0),
                        (SELECT arraySort(rule -> rule.1, groupArray((position, kind, pattern, model)))
                            FROM dict_model_rules)).4, ''), named_model))
                    AS priced_model,
                ifNull(input_uncached, 0) + ifNull(cache_read, 0) + ifNull(cache_write_5m, 0)
                    + ifNull(cache_write_1h, 0) + ifNull(cache_write_unspecified, 0) AS prompt_tokens
            FROM (
                SELECT *, ifNull(dictGetOrNull('dict_model_aliases', 'model', tuple(line_model),
                    toDate(ts)), line_model) AS named_model
                FROM (
                SELECT tenant_id, llm_call_id, ts, session_id, turn_id, host, harness,
                    call_model AS model, requested_model, speed, service_tier, region, account,
                    account_kind, started_by, person_id, turn_start, billing_kind, line_count,
                    call_prompt_tokens, iteration, line_model, input_uncached, cache_read,
                    cache_write_5m, cache_write_1h, cache_write_unspecified, output
                FROM (
                    SELECT stored.*,
                        -- Whose usage it is, as llm_calls reads it.
                        ifNull(toString(coalesce(scry_person_person_id,
                            if(is_shared_account, NULL, coalesce(account_person_id, email_person_id)), host_person_id)), '')
                            AS person_id
                    FROM (
                        SELECT * FROM core_llm_call_line
                        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
                          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
                          -- A session's newest batch is its newest header, so a line an older batch stored never
                          -- counts, merged or not.
                          AND (session_id, linker_version, generation) IN (
                              SELECT unit, newest.1, newest.2 FROM (
                                  SELECT unit, max((linker_version, generation)) AS newest FROM core_link
                                  WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND linker = 'core.call_lines' AND kind = 'batch'
                                    AND unit IN (
                                        SELECT session_id FROM core_llm_call_line
                                        WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                                          AND ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC')
                                          AND ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC'))
                                  GROUP BY unit))) AS stored
                    -- Joins on core_people, never a dictionary: the readers' row policy binds a table, while a
                    -- dictionary lookup takes any tenant's key.
                    LEFT JOIN (
                        SELECT identity AS scry_person_identity, person_id AS scry_person_person_id
                        FROM core_people WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND identity_kind = 'scry_person') AS scry_person_people
                        ON scry_person_people.scry_person_identity = stored.scry_person
                    LEFT JOIN (
                        SELECT identity AS account_identity, person_id AS account_person_id, is_shared AS is_shared_account
                        FROM core_people WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND identity_kind = 'account') AS account_people
                        ON account_people.account_identity = stored.account
                    LEFT JOIN (
                        SELECT identity AS email_identity, person_id AS email_person_id
                        FROM core_people WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND identity_kind = 'email') AS email_people
                        ON email_people.email_identity = stored.user_email
                    LEFT JOIN (
                        SELECT identity AS host_identity, person_id AS host_person_id
                        FROM core_people WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND identity_kind = 'host') AS host_people
                        ON host_people.host_identity = toString(stored.host)
                ) AS call_line))))
) AS priced_line
COMMENT 'One row per priced line of a model call in the range: the call''s own usage, or each Claude Code usage.iterations entry at its own model, priced at the prices in force on its day. It reads its sessions'' newest batch headers at any time.';

-- The slow tag's thresholds, from the stored days the range touches, through each day's newest
-- header. A day with too few timed calls has no row, so a LEFT JOIN fills its p95_ms with 0: a
-- reader tests samples > 0 before p95_ms (scry_query::SlowTag).
CREATE VIEW IF NOT EXISTS model_slow_thresholds
(
    tenant_id UUID COMMENT 'The tenant whose calls they are.',
    day       Date COMMENT 'The UTC day the threshold holds for: a timed model call of the model that day is slow above it.',
    model     String COMMENT 'The model, as `llm_calls` names a call''s: the served model, else the requested, or empty when unknown.',
    p95_ms    Float64 COMMENT 'The p95 of the model''s timed calls'' durations over the 7 UTC days before the day, in milliseconds, interpolated between the nearest calls.',
    samples   UInt64 COMMENT 'The timed calls behind the p95, at least 20.'
)
SQL SECURITY INVOKER
AS SELECT tenant_id, day, CAST(name AS String) AS model, p95_ms, samples
FROM core_slow_threshold
WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
  AND day >= toDate(fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC'), 'UTC')
  AND toDateTime(day, 'UTC') < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
  AND kind = 'model'
  AND (toFixedString(toString(day), 16), linker_version, generation) IN (
      SELECT unit, newest.1, newest.2 FROM (
          SELECT unit, max((linker_version, generation)) AS newest FROM core_link
          WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND linker = 'core.slow_thresholds'
            AND kind = 'batch'
            AND unit IN (
                SELECT toFixedString(toString(day), 16) FROM core_slow_threshold
                WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                  AND day >= toDate(fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC'), 'UTC')
                  AND toDateTime(day, 'UTC') < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC'))
          GROUP BY unit))
COMMENT 'One row per model and UTC day the range touches whose 7 prior UTC days hold at least 20 timed calls: their p95 duration, as the core.slow_thresholds consumer last stored it.';

CREATE VIEW IF NOT EXISTS tool_slow_thresholds
(
    tenant_id UUID COMMENT 'The tenant whose tool calls they are.',
    day       Date COMMENT 'The UTC day the threshold holds for: a timed call of the tool that day is slow above it.',
    harness   String COMMENT 'The harness that wrote the calls, from their stream''s owner, such as `claude-code`: one tool name in two harnesses is two tools.',
    tool      LowCardinality(String) COMMENT 'The tool''s name as its harness spells it, such as `Bash`.',
    p95_ms    Float64 COMMENT 'The p95 of the tool''s timed calls'' durations over the 7 UTC days before the day, in milliseconds, interpolated between the nearest calls, a Claude Code call''s wait for a permission decision included.',
    samples   UInt64 COMMENT 'The timed calls behind the p95, at least 20.'
)
SQL SECURITY INVOKER
AS SELECT tenant_id, day, CAST(harness AS String) AS harness, name AS tool, p95_ms, samples
FROM core_slow_threshold
WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
  AND day >= toDate(fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC'), 'UTC')
  AND toDateTime(day, 'UTC') < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')
  AND kind = 'tool'
  AND (toFixedString(toString(day), 16), linker_version, generation) IN (
      SELECT unit, newest.1, newest.2 FROM (
          SELECT unit, max((linker_version, generation)) AS newest FROM core_link
          WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant')) AND linker = 'core.slow_thresholds'
            AND kind = 'batch'
            AND unit IN (
                SELECT toFixedString(toString(day), 16) FROM core_slow_threshold
                WHERE tenant_id = toUUID(getSetting('SQL_scry_tenant'))
                  AND day >= toDate(fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from')), 'UTC'), 'UTC')
                  AND toDateTime(day, 'UTC') < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC'))
          GROUP BY unit))
COMMENT 'One row per harness, tool and UTC day the range touches whose 7 prior UTC days hold at least 20 timed calls: their p95 duration, as the core.slow_thresholds consumer last stored it.';
