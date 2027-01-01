-- Where a stored call line's tokens come from, and the rows of tokens that no one call used: what
-- Claude Code's running total of a session holds past the calls it lists, and what a Codex
-- rollout's total holds that no reply explains. They count as tokens and cost, and llm_calls, which
-- lists calls, leaves them out.
ALTER TABLE core_llm_call_line ADD COLUMN IF NOT EXISTS source LowCardinality(String) DEFAULT 'recorded' AFTER attempts;

CREATE OR REPLACE VIEW llm_calls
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
WHERE line = 1 AND source IN ('recorded', 'worked_out')
COMMENT 'One row per model call in the range, with who and what it is attributed to, and how long it took. It reads its sessions'' newest batch headers at any time.';

CREATE OR REPLACE VIEW llm_usage_lines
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
    source                                  LowCardinality(String) COMMENT 'Where the line''s tokens come from: `recorded`, a reply the harness wrote down with its usage, `worked_out`, the rise of a running total that no written reply explains, `unexplained`, what such a total holds of no known model or day, or `unlisted`, what Claude Code''s running total of a session holds past the calls it lists. Only the first two are calls, so count calls among those.',
    line_count                              UInt64 COMMENT 'How many lines the call has. Each repeats the call''s facts, so count calls with `uniqExact(llm_call_id)`.',
    call_prompt_tokens                      UInt64 COMMENT 'The call''s own input-side tokens: uncached input, cache read and cache write.',
    iteration                               Nullable(UInt32) COMMENT 'The line''s position among its call''s Claude Code iterations, from 0, or null for a call''s own usage.',
    line_model                              String COMMENT 'The line''s model: its iteration''s, else the call''s, or empty when unknown.',
    priced_model                            String COMMENT 'The model whose prices apply: the model''s alias (`model_aliases`) first, then the model itself when prices hold its own rows, else the price list''s model of that name, as written or without its provider''s marks and its day (`us.anthropic.claude-sonnet-4-5-20250929-v1:0`), else the model itself, which has no price.',
    is_aliased                              Bool COMMENT 'Whether the priced model isn''t the line''s model.',
    input_uncached                          Nullable(UInt64) COMMENT 'The line''s uncached input tokens, or null when unknown.',
    cache_read                              Nullable(UInt64) COMMENT 'The line''s cache read tokens, or null when unknown.',
    cache_write_5m                          Nullable(UInt64) COMMENT 'The line''s five-minute cache write tokens, or null when unknown.',
    cache_write_1h                          Nullable(UInt64) COMMENT 'The line''s one-hour cache write tokens, or null when unknown.',
    cache_write_unspecified                 Nullable(UInt64) COMMENT 'Cache write tokens whose lifetime the harness did not report. A nonzero count leaves the line unpriced.',
    output                                  Nullable(UInt64) COMMENT 'The line''s output tokens, or null when unknown.',
    prompt_tokens                           UInt64 COMMENT 'The line''s input-side tokens.',
    prompt_tier                             String COMMENT '`long` when the prompt of a call passes its priced model''s long-prompt size, else `base`.',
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
    source, line_count, call_prompt_tokens, iteration, line_model, priced_model, is_aliased, input_uncached,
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
            -- A line of more than one call takes the base prices, since nothing tells its prompts' sizes.
            if(source IN ('recorded', 'worked_out')
                AND ifNull(prompt_tokens > dictGetOrNull('dict_models', 'long_prompt_above_tokens',
                    tuple(priced_model), toDate(ts)), 0), 'long', 'base') AS prompt_tier,
            dictGetOrNull('dict_models', 'context_window_tokens', tuple(priced_model), toDate(ts))
                AS context_window_tokens
        FROM (
            -- The model's alias (model_aliases) first, then the model itself when prices hold its
            -- own rows, else the catalog model a rule names by the whole id, else the model of the
            -- name the id spells, when prices hold that one's rows or a rule names it, else the
            -- model itself, as scry-query's priced lines resolve it.
            SELECT * EXCEPT (spelled_model),
                if(dictGetOrNull('dict_prices', 'nano_usd_per_mtok',
                        (named_model, 'input_uncached', '', 'standard', '', 'base'), toDate(ts))
                        IS NOT NULL,
                    named_model,
                    coalesce(
                        nullIf(arrayFirst(rule -> rule.2 = named_model,
                            (SELECT arraySort(rule -> rule.1, groupArray((position,
                                trim(TRAILING '-@' FROM pattern), model))) FROM dict_model_rules)).3, ''),
                        if(dictGetOrNull('dict_prices', 'nano_usd_per_mtok',
                                (spelled_model, 'input_uncached', '', 'standard', '', 'base'), toDate(ts))
                                IS NOT NULL,
                            spelled_model,
                            nullIf(arrayFirst(rule -> rule.2 = spelled_model,
                                (SELECT arraySort(rule -> rule.1, groupArray((position,
                                    trim(TRAILING '-@' FROM pattern), model))) FROM dict_model_rules)).3, '')),
                        named_model))
                    AS priced_model,
                ifNull(input_uncached, 0) + ifNull(cache_read, 0) + ifNull(cache_write_5m, 0)
                    + ifNull(cache_write_1h, 0) + ifNull(cache_write_unspecified, 0) AS prompt_tokens
            FROM (
                -- The name the id spells, without its provider's marks and its day
                -- (scry-query's MODEL_SPELLING).
                SELECT *, replaceRegexpOne(named_model,
                    '^(?:(?:arn:aws[a-z-]*:bedrock:[^/]*/)?(?:[a-z]+(?:-[a-z]+)*\\.)?anthropic\\.(claude-.+?)(?:-20[0-9]{2}-?(?:0[1-9]|1[0-2])-?(?:0[1-9]|[12][0-9]|3[01]))?(?:-v[0-9]+(?::[0-9]+)?)?|(claude-[^@]+?)(?:-v[0-9]+)?@(?:20[0-9]{2}-?(?:0[1-9]|1[0-2])-?(?:0[1-9]|[12][0-9]|3[01])|default|latest)|(ft:gpt-4o(?:-mini)?)-2024-[0-9]{2}-[0-9]{2}(?::[^:]+:[^:]*:[^:]+)?|(ft:gpt-3\\.5-turbo-)[0-9]{4}(?::[^:]+:[^:]*:[^:]+)?|(gpt-4o-mini-2024-07-18\\.ft-)[a-zA-Z0-9_-]+|(.+?)(?:-20[0-9]{2}-?(?:0[1-9]|1[0-2])-?(?:0[1-9]|[12][0-9]|3[01]))?)(?:\\[1m\\])?$',
                    '\\1\\2\\3\\4\\5\\6') AS spelled_model
                FROM (
                SELECT *, ifNull(dictGetOrNull('dict_model_aliases', 'model', tuple(line_model),
                    toDate(ts)), line_model) AS named_model
                FROM (
                SELECT tenant_id, llm_call_id, ts, session_id, turn_id, host, harness,
                    call_model AS model, requested_model, speed, service_tier, region, account,
                    account_kind, started_by, person_id, turn_start, billing_kind, source, line_count,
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
                ) AS call_line)))))
) AS priced_line
COMMENT 'One row per priced line of a model call in the range: the call''s own usage, or each Claude Code usage.iterations entry at its own model, priced at the prices in force on its day. It reads its sessions'' newest batch headers at any time.';
