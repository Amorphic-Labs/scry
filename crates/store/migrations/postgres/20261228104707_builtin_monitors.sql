-- The built-in monitors, seeded for every tenant as it is added.
--
-- They are threshold monitors over registry metrics, and the loop, stuck and cache-miss match
-- monitors over SQL. Agent behaviour, data loss, resources and setups that hide data are on; the
-- spend, latency and cache-miss ones are templates, off until a person sets their threshold or turns
-- them on. Each tenant gets the tenant-scope ones; the install-scope ones, over the pipeline loops,
-- the agents, the collector, the disks and ClickHouse, go once to the first tenant seeded, the
-- install's operator, so two tenants raise one install alert. Money is nano-dollars, sizes bytes,
-- ratios 0 to 1. A monitor whose metric isn't registered waits. A silent source isn't a monitor:
-- pipeline health shows it. A monitor over a count or a rate resolves when its rows stop, since a
-- group with nothing to count returns no row; a monitor over a reading (a queue, a quota, memory, a
-- disk) keeps its alert, since no row there means the reading stopped. The request-bodies monitor
-- counts the requests of sessions that log no body at all: a partial deficit can't tell a person
-- whether to change a setting.
--
-- The two monitors that hold for five minutes fire after 5 of their last 5 runs, a minute apart.
-- The server and the agent report every 30 s, so those two read 120 s: one lost report never empties
-- their range, which would resolve an alert whose cause remains. A behaviour or setup monitor over
-- 15 minutes or more runs every 5 minutes, since a run moves little of its range.
--
-- A release that changes a definition replaces this function in a new migration and calls it for
-- each tenant, oldest first, so the install-scope monitors stay with the first tenant. A name is
-- unique in its tenant, so when the release adds or renames a monitor, the migration first renames
-- a person's own monitor that holds the new name, or the seed would fail.
CREATE FUNCTION seed_monitors(tenant uuid) RETURNS void LANGUAGE sql AS $$
    INSERT INTO monitors (tenant_id, monitor_id, name, kind, metric, value_name, filters, group_by,
                          range_seconds, every_seconds, comparison, thresholds, min_count,
                          trigger_after_runs,
                          trigger_from_runs, on_no_data, category, scope, setting_key,
                          description, is_enabled, is_builtin)
    SELECT tenant, monitor_id::uuid, name, 'threshold', metric, value_name, filters::jsonb,
           group_by::jsonb, range_seconds,
           -- A monitor of lost records keeps the shortest period, whatever its range.
           CASE WHEN range_seconds >= 900 AND category <> 'data_loss' THEN 300 ELSE 60 END,
           comparison,
           -- A setup monitor warns: a harness setting that hides data is worth a look, not a
           -- page. Any other is critical at `threshold`, and warns first at `warning_threshold`
           -- when the seed sets one.
           CASE WHEN category = 'setup'
               THEN jsonb_build_object('critical', NULL, 'warning',
                                       jsonb_build_object('value', threshold, 'resolve_at', NULL))
               ELSE jsonb_build_object('critical',
                                       jsonb_build_object('value', threshold, 'resolve_at', NULL),
                                       'warning',
                                       CASE WHEN warning_threshold IS NOT NULL
                                           THEN jsonb_build_object('value', warning_threshold,
                                                                   'resolve_at', NULL)
                                       END)
           END,
           min_count, runs, runs, on_no_data, category, scope, setting_key, description,
           is_enabled, true
    FROM (VALUES
        -- Agent behaviour.
        ('00000000-0000-4000-8000-000000000002', 'Quota window nearly used', 'quota.used_percent',
         NULL, '[]', '["harness", "account", "window"]', 900, 'at_least', 90, 0, 1, 'keep', 'behaviour', NULL,
         'A quota window of one account is 90% used.', true, 'tenant', NULL),
        ('00000000-0000-4000-8000-000000000003', 'Quota runs out before it resets',
         'quota.runway_margin_seconds', NULL, '[]', '["harness", "account", "window"]', 900,
         'at_most', 0, 0, 1, 'keep', 'behaviour', NULL,
         'At the recent rate, a quota window runs out before it resets.', true, 'tenant', NULL),
        ('00000000-0000-4000-8000-000000000004', 'Rate-limit burst', 'latency.errors', NULL,
         '[{"dimension": "class", "value": "rate_limit"}]', '["harness"]', 600, 'at_least', 5, 0,
         1, 'resolve', 'behaviour', NULL, 'Five or more rate-limit errors in ten minutes.', true, 'tenant', NULL),
        -- `tools.calls` and `tools.hook_runs` hold the failures.
        ('00000000-0000-4000-8000-000000000005', 'Tool failing', 'tools.calls', 'failure_rate',
         '[]', '["tool"]', 3600, 'at_least', 0.25, 20, 1, 'resolve', 'behaviour', NULL,
         'A tool failed on a quarter or more of its calls in the last hour, over 20 or more calls.',
         true, 'tenant', NULL),
        -- Only an MCP tool's calls: any other call's `mcp_server` is the empty group.
        ('00000000-0000-4000-8000-000000000006', 'MCP server failing', 'tools.calls',
         'failure_rate', '[{"dimension": "kind", "value": "mcp"}]', '["harness", "mcp_server"]', 3600, 'at_least', 0.25, 20, 1,
         'resolve', 'behaviour', NULL,
         'An MCP server''s tools failed on a quarter or more of their calls in the last hour, over 20 or more calls.',
         true, 'tenant', NULL),
        ('00000000-0000-4000-8000-000000000007', 'Hook failing', 'tools.hook_runs',
         'failure_count', '[]', '["harness", "command"]', 3600, 'at_least', 3, 0, 1, 'resolve',
         'behaviour', NULL, 'A hook command failed three or more times in the last hour.', true,
         'tenant', NULL),

        -- Templates, off until a person sets their threshold.
        ('00000000-0000-4000-8000-000000000008', 'Daily spend', 'usage.cost_estimated', NULL, '[]',
         '["billing_kind"]', 86400, 'at_least', 50000000000, 0, 1, 'resolve', 'behaviour', NULL,
         'Estimated spend of one billing kind over the last 24 hours reached $50.', false, 'tenant', NULL),
        ('00000000-0000-4000-8000-000000000009', 'Session spend', 'usage.session_cost_estimated',
         NULL, '[]', '["session_id", "billing_kind"]', 86400, 'at_least', 20000000000, 0, 1, 'resolve',
         'behaviour', NULL,
         'One session''s estimated spend of one billing kind over the last 24 hours reached $20.',
         false, 'tenant', NULL),
        ('00000000-0000-4000-8000-00000000000a', 'Slow model calls', 'latency.request_ms', 'p95',
         '[]', '["model"]', 3600, 'at_least', 60000, 20, 1, 'resolve', 'behaviour', NULL,
         'A model''s p95 request time over the last hour reached a minute, over 20 or more calls.',
         false, 'tenant', NULL),

        -- scry losing, or about to lose, records.
        ('00000000-0000-4000-8000-000000000001', 'Collector queue filling',
         'pipeline.collector_queue_size', NULL, '[]', '[]', 300, 'at_least', 800, 0, 1, 'keep', 'data_loss', NULL,
         'The collector''s export queue holds 80% of its 1,000 requests: ClickHouse is slow or down, and a full queue refuses records.',
         true, 'install', NULL),
        ('00000000-0000-4000-8000-00000000000b', 'Pipeline loop failing', 'pipeline.loop_failures',
         NULL, '[]', '["loop"]', 120, 'at_least', 1, 0, 5, 'resolve', 'data_loss', NULL,
         'A scan''s or link cursor''s loop, a linker''s settle loop or the replay runner has failed its passes for five minutes, so its work waits.',
         true, 'install', NULL),
        ('00000000-0000-4000-8000-00000000000c', 'Unmapped records', 'pipeline.unmapped', NULL, '[]',
         '["harness", "stream", "record_kind"]', 3600, 'at_least', 1, 0, 1, 'resolve', 'data_loss', NULL,
         'Well-formed records that no normalizer maps: their facts are missing from every page.',
         true, 'tenant', NULL),
        ('00000000-0000-4000-8000-00000000000d', 'Malformed records', 'pipeline.malformed', NULL,
         '[]', '["harness"]', 3600, 'at_least', 1, 0, 1, 'resolve', 'data_loss', NULL,
         'Records that don''t parse: raw keeps them, and no page shows them.', true, 'tenant', NULL),
        ('00000000-0000-4000-8000-00000000000e', 'Records refused for disk space',
         'pipeline.agent_refusals', NULL, '[]', '[]', 3600, 'at_least', 1, 0, 1, 'resolve', 'data_loss', NULL,
         'The agent''s free-space guard refused records because the data disk is nearly full.', true, 'install', NULL),
        ('00000000-0000-4000-8000-000000000018', 'Agent dropping records',
         'pipeline.agent_dropped_records', NULL, '[]', '["reason"]', 600, 'at_least', 1, 0, 1, 'resolve',
         'data_loss', NULL,
         'An agent dropped records before they reached the collector, so they are lost: its state disk was full (state_disk_full), a spool write failed (spool_write_failed), a spool file didn''t parse (spool_unreadable), a hook came for a harness with no hook stream (no_hook_stream), or a hook payload was over 16 MiB (too_large).',
         true, 'install', NULL),

        -- scry's own resources, shown on pipeline health only.
        ('00000000-0000-4000-8000-00000000000f', 'ClickHouse memory near its cap',
         'pipeline.clickhouse_memory_share', NULL, '[]', '[]', 120, 'at_least', 0.9, 0, 5, 'keep',
         'resource', NULL,
         'ClickHouse has used 90% of its memory cap for five minutes, where inserts and queries start to fail.',
         true, 'install', NULL),
        ('00000000-0000-4000-8000-00000000001c', 'ClickHouse patch parts near their cap',
         'pipeline.clickhouse_patch_share', NULL, '[]', '[]', 300, 'at_least', 0.9, 0, 1, 'keep',
         'resource', NULL,
         'A table''s patch parts hold half of ClickHouse''s cap on them (max_uncompressed_bytes_in_patches), a warning; at 90% it is critical, and at the cap ClickHouse refuses the lightweight deletes that store each session''s steps and call lines anew, so the timeline and costs stop updating.',
         true, 'install', 0.5),
        ('00000000-0000-4000-8000-000000000010', 'Data disk low', 'pipeline.data_disk_free_bytes',
         NULL, '[]', '[]', 300, 'at_most', 2147483648, 0, 1, 'keep', 'resource', NULL,
         'The data disk has 2 GiB or less free, twice the free-space guard''s limit.', true, 'install', NULL),
        ('00000000-0000-4000-8000-000000000017', 'Agent state disk low',
         'pipeline.agent_state_disk_free_bytes', NULL, '[]', '["host"]', 300, 'at_most', 1073741824, 0, 1,
         'keep', 'resource', NULL,
         'The disk of an agent''s state folder and spool has 2 GiB or less free, twice the agent''s floor, a warning; at 1 GiB it is critical, and below 1 GiB the agent spools no telemetry request, and below 64 MiB no hook record; one it can''t spool is lost.',
         true, 'install', 2147483648),

        -- A harness setup that hides data, one monitor per harness setting.
        ('00000000-0000-4000-8000-000000000013', 'Claude Code tool details redacted',
         'pipeline.redacted_tool_details', NULL, '[{"dimension": "harness", "value": "claude-code"}]',
         '[]', 3600, 'at_least', 1, 0, 1, 'resolve', 'setup', 'OTEL_LOG_TOOL_DETAILS', '', true, 'tenant', NULL),
        ('00000000-0000-4000-8000-000000000014', 'Claude Code prompts not logged',
         'pipeline.redacted_prompts', NULL, '[{"dimension": "harness", "value": "claude-code"}]',
         '[]', 3600, 'at_least', 1, 0, 1, 'resolve', 'setup', 'OTEL_LOG_USER_PROMPTS', '', true, 'tenant', NULL),
        ('00000000-0000-4000-8000-000000000016', 'Codex prompts not logged',
         'pipeline.redacted_prompts', NULL, '[{"dimension": "harness", "value": "codex"}]', '[]',
         3600, 'at_least', 1, 0, 1, 'resolve', 'setup', 'otel.log_user_prompt', '', true, 'tenant', NULL),
        ('00000000-0000-4000-8000-000000000015', 'Claude Code request bodies not logged',
         'pipeline.requests_without_body_logging', NULL,
         '[{"dimension": "harness", "value": "claude-code"}]', '[]', 3600, 'at_least', 1, 0, 1, 'resolve',
         'setup', 'OTEL_LOG_RAW_API_BODIES', '', true, 'tenant', NULL)
    ) AS seed (monitor_id, name, metric, value_name, filters, group_by, range_seconds, comparison,
               threshold, min_count, runs, on_no_data, category, setting_key, description,
               is_enabled, scope, warning_threshold)
    -- The install-scope monitors go to the tenant that holds them, or to this one while no other
    -- does, so a reseed of their holder updates them and adds a new one.
    WHERE seed.scope = 'tenant'
       OR NOT EXISTS (SELECT 1 FROM monitors WHERE scope = 'install' AND tenant_id <> tenant)
    -- A release's new definition replaces the old, and a person's overrides stay.
    ON CONFLICT (tenant_id, monitor_id) DO UPDATE SET
        name = EXCLUDED.name, kind = EXCLUDED.kind, metric = EXCLUDED.metric,
        value_name = EXCLUDED.value_name, filters = EXCLUDED.filters, group_by = EXCLUDED.group_by,
        range_seconds = EXCLUDED.range_seconds, every_seconds = EXCLUDED.every_seconds,
        comparison = EXCLUDED.comparison,
        thresholds = EXCLUDED.thresholds, min_count = EXCLUDED.min_count,
        trigger_after_runs = EXCLUDED.trigger_after_runs,
        trigger_from_runs = EXCLUDED.trigger_from_runs, on_no_data = EXCLUDED.on_no_data,
        category = EXCLUDED.category, setting_key = EXCLUDED.setting_key,
        description = EXCLUDED.description, is_enabled = EXCLUDED.is_enabled;

    -- The built-in match monitors over the agents' behaviour: each row a query returns is one
    -- alert, keyed by its `group_by` columns, open while the query returns it. Their SQL reads the
    -- records views and is scry's; a person changes their parameters and schedule.
    INSERT INTO monitors (tenant_id, monitor_id, name, kind, sql, sql_parameters, group_by,
                          range_seconds, every_seconds, severity, on_no_data, category,
                          description, is_enabled, is_builtin)
    SELECT tenant, monitor_id::uuid, name, 'match', sql, sql_parameters::jsonb, group_by::jsonb,
           range_seconds, every_seconds, severity, 'resolve', 'behaviour', description, is_enabled,
           true
    FROM (VALUES
        -- A loop: a turn calling one tool with the same arguments, and failing, again and again.
        -- A repeat that succeeds is, in practice, a read or a poll, so only failed calls count. A
        -- call that waits by design, on an agent, a person, a schedule or a plan's approval,
        -- repeats its arguments while it waits, so it is left out. The subquery filters the
        -- columns before the outer names, which would shadow them, apply.
        ('00000000-0000-4000-8000-000000000019', 'Agent looping',
         $sql$SELECT lower(hex(session_id)) AS session_id, lower(hex(assumeNotNull(turn_id))) AS turn_id,
    harness, tool, assumeNotNull(arguments_digest) AS arguments_digest, count() AS calls,
    countIf(status = 'error') AS failed_calls, min(ts) AS first_called_at, max(ts) AS last_called_at
FROM (
    SELECT session_id, turn_id, harness, tool, arguments_digest, status, ts FROM tool_calls
    WHERE turn_id IS NOT NULL AND arguments_digest IS NOT NULL
      AND category NOT IN ('agent_message', 'question', 'schedule', 'plan'))
GROUP BY session_id, turn_id, harness, tool, arguments_digest
HAVING failed_calls >= {failed_calls_min:UInt32}$sql$,
         '[{"name": "failed_calls_min", "type": "UInt32", "value": "3", "default": "3"}]',
         '["session_id", "turn_id", "tool", "arguments_digest"]', 3600, 60, 'warning',
         'A turn called one tool with the same arguments, and it failed, three or more times in the last hour: the agent is repeating a step that doesn''t work. A call that waits on an agent, a question, a schedule or a plan''s approval isn''t counted, nor is a Codex call whose outcome its rollout doesn''t record.', true),
        -- Stuck: a tool call with no end, the last tool call its session made, for a while. A
        -- call that waits by design is left out: one on an agent, a question to the person, a
        -- schedule, or a plan the person approves.
        ('00000000-0000-4000-8000-00000000001a', 'Agent stuck',
         $sql$WITH last_tool_calls AS (
    SELECT session_id, max(ts) AS last_called_at FROM tool_calls GROUP BY session_id)
SELECT lower(hex(call.session_id)) AS session_id, lower(hex(call.tool_call_id)) AS tool_call_id,
    call.harness AS harness, call.tool AS tool, call.ts AS started_at,
    intDiv(dateDiff('second', call.ts, fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to')), 'UTC')), 60) AS running_minutes
FROM tool_calls AS call
INNER JOIN last_tool_calls ON last_tool_calls.session_id = call.session_id
WHERE call.end_time IS NULL
  AND call.category NOT IN ('agent_message', 'question', 'schedule', 'plan')
  AND call.ts = last_tool_calls.last_called_at
  AND running_minutes >= {running_minutes_min:UInt32}$sql$,
         '[{"name": "running_minutes_min", "type": "UInt32", "value": "30", "default": "30"}]',
         '["session_id", "tool_call_id"]', 86400, 300, 'critical',
         'A tool call has run for 30 minutes or more with no result, and its session has made no tool call since: the tool may be hung, or waiting for input nobody sees. A call that waits on an agent, a question, a schedule or a plan''s approval isn''t counted. The monitor reads the calls of the last 24 hours, so a call hung for longer stops matching.', true),
        -- A cache miss, only as usage-cost's idle-past-TTL predicate tells it, so the monitor and
        -- the metric `usage.cache_misses_after_idle` agree. A template, off until a person turns
        -- it on, as the spend templates are: a miss costs money but signals no fault.
        ('00000000-0000-4000-8000-00000000001b', 'Cache missed after idle',
         $sql$SELECT lower(hex(session_id)) AS session_id, harness, count() AS misses,
    max(idle_seconds) AS idle_seconds_max, max(ts) AS last_missed_at
FROM llm_call_idle_gaps
WHERE is_idle_past_cache_ttl
GROUP BY session_id, harness
HAVING misses >= {misses_min:UInt32}$sql$,
         '[{"name": "misses_min", "type": "UInt32", "value": "5", "default": "5"}]',
         '["session_id"]', 3600, 300, 'warning',
         'A session sat idle past its prompt cache''s lifetime five or more times in the last hour, so each next call wrote the cache again at the write price.', false)
    ) AS seed (monitor_id, name, sql, sql_parameters, group_by, range_seconds, every_seconds,
               severity, description, is_enabled)
    -- A release's new definition replaces the old, and a person's overrides stay.
    ON CONFLICT (tenant_id, monitor_id) DO UPDATE SET
        name = EXCLUDED.name, kind = EXCLUDED.kind, sql = EXCLUDED.sql,
        sql_parameters = EXCLUDED.sql_parameters, group_by = EXCLUDED.group_by,
        range_seconds = EXCLUDED.range_seconds, every_seconds = EXCLUDED.every_seconds,
        severity = EXCLUDED.severity, on_no_data = EXCLUDED.on_no_data,
        category = EXCLUDED.category, description = EXCLUDED.description,
        is_enabled = EXCLUDED.is_enabled
$$;

CREATE FUNCTION seed_tenant() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM seed_monitors(NEW.tenant_id);
    RETURN NEW;
END
$$;

CREATE TRIGGER seed_tenant AFTER INSERT ON tenants FOR EACH ROW EXECUTE FUNCTION seed_tenant();
