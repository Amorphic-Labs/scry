#!/usr/bin/env bash
# The scorecard's checks (`just test-data-health`). Usage: test.sh <the dev stores' secrets.env>.
#
# 1. Every metric query runs against a scratch database of the dev ClickHouse, migrated as the
#    core set: with no rows, each returns six columns; with synthetic.sql's rows, the queries
#    return metrics.tsv. Each stream maps to its harness's session log stream.
# 2. run.sh reads end to end: the scratch database, a stand-in API (bin/curl, answering from
#    api/) and session logs written here. With no rows and an API that answers nothing, it prints
#    report-empty.txt, with no cell or metric green, and a Codex rollout last written before the
#    window, which isn't use; with synthetic.sql's rows and api/'s answers, report-synthetic.txt,
#    making the reads in reads.txt: each with its timeout, window, limits and ClickHouse settings.
#    With Codex's metrics exporter off, its metrics cells read not set up rather than red, also
#    when detection reports Codex absent but still reads its settings, as it reads Claude Code's;
#    and a setting setup.tsv names that detection doesn't report fails the run.
# 3. run.sh grades rows.tsv into report.txt, with accepted.tsv's accepted metrics, starting a
#    history file with history.md's header and rows; a later run appends its rows to that table,
#    and one after a table with other columns starts a new table.
# 4. Every read has a timeout: bin/curl fails a read without one.
# 5. Every row of fact-streams.tsv keys a graded cell and names a stream setup.tsv sets up.
set -euo pipefail
shopt -s inherit_errexit

here="$(cd "$(dirname "$0")" && pwd)"
root="$(git -C "$here" rev-parse --show-toplevel)"
password="$(sed -n 's/^SCRY_CLICKHOUSE_PASSWORD=//p' "$1")"
database="scry_wt_$(basename "$root" | tr '-' '_')_data_health"
clickhouse_url="http://127.0.0.1:${SCRY_CLICKHOUSE_PORT:?}/"
scratch="$(mktemp -d)"
export XDG_CACHE_HOME="$scratch/cache"
export SCRY_GEMINI_HOME="$scratch/gemini"
export GROK_HOME="$scratch/grok"
ch() { curl -sS --fail-with-body --config <(printf 'user = "scry:%s"\n' "$password") "$clickhouse_url" --data-binary "$1"; }
# The dev server's client reads several statements per request, which the HTTP interface doesn't.
ch_file() { CLICKHOUSE_PASSWORD="$password" docker exec -i -e CLICKHOUSE_PASSWORD scry-dev-clickhouse-1 clickhouse-client --user scry --database "$database" --multiquery; }
trap 'ch "DROP DATABASE IF EXISTS $database" >/dev/null; rm -rf "$scratch"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# 1. The metric queries on no rows. No metric reads a price, so the dictionaries' Postgres login
# is a stand-in.
ch "DROP DATABASE IF EXISTS $database"; ch "CREATE DATABASE $database"
for migration in "$root"/crates/store/migrations/clickhouse/*.sql; do
    # shellcheck disable=SC2016 # the placeholders are literal text in the migrations
    sed 's/\${postgres_port}/5432/g; s/\${postgres_[a-z]*}/unused/g' "$migration" | ch_file
done
read_metrics() {
    DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
        "$here/../query.sh" 1794006000 1794092400 1793487600 "$here"/../metrics/*.sql | sort
}
empty="$(read_metrics "$1")"
awk -F'\t' 'NF != 6 { exit 1 }' <<<"$empty" || fail "a query on no rows returned other than 6 columns: $empty"

# A session metric's stream: each harness's streams map to its session log stream, and a harness
# session-log-streams.tsv doesn't list to its own name.
echo "SELECT stream, {session_log_stream} FROM (SELECT arrayJoin(['claude-code.hook', 'claude-code.otel', 'codex.hook', 'codex.otel', 'grok-build.otel', 'gemini.otel']) AS stream)" > "$scratch/session-log-stream.sql"
diff <(printf '%s\t%s\n' claude-code.hook claude-code.transcript claude-code.otel claude-code.transcript codex.hook codex.rollout codex.otel codex.rollout grok-build.otel grok-build.updates gemini.otel gemini) \
    <(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" "$here/../query.sh" 1794006000 1794092400 1793487600 "$scratch/session-log-stream.sql") \
    || fail "a stream's session log stream differs"

# No model call needs no billing decision. A missing price and a measured zero differ.
session_billing="$(jq -nc '
    {harness:"codex", is_background:true, llm_call_count:1, unpriced_line_count:0,
     cost_estimated_nano_usd:{unknown:0}} | ., (.llm_call_count = 0),
     (.unpriced_line_count = 1), (.cost_estimated_nano_usd.unknown = 1)' \
    | jq -sr --argjson log_streams '{"codex":"codex.rollout"}' --rawfile sdk_sessions /dev/null --rawfile temporary_without_hooks /dev/null --rawfile quota_boundary_sessions /dev/null -f "$here/../session-facts.jq" \
    | grep 'billing known')"
[[ "$session_billing" == $'derived\tM6 background sessions billing known\tcodex.rollout\t1\t3\t7d' ]] \
    || fail "billing coverage counted an unpriced call or a session with no calls"

# A background session with neither calls nor a thread title leaves both readings visible.
no_eligible_sessions="$(jq -r --argjson log_streams '{"codex":"codex.rollout"}' --rawfile sdk_sessions /dev/null --rawfile temporary_without_hooks /dev/null --rawfile quota_boundary_sessions /dev/null -f "$here/../session-facts.jq" \
    <<< '[{"harness":"codex","is_background":true,"llm_call_count":0}]')"
for metric in 'sessions billing known' 'thread titles shown'; do
    grep -Fxq $'derived\tM6 background '"$metric"$'\tcodex.rollout\t0\t0\t7d' <<< "$no_eligible_sessions" \
        || fail "missing zero-denominator reading for background $metric"
done

# 2. The runner end to end, at 00:01Z the day after the window, with a stand-in for the API and
# the harnesses' session logs written below, under a locale whose collation ignores case and
# punctuation, so the report's order can't depend on it.
mkdir -p "$scratch/no-answers" "$scratch/no-logs" "$scratch/old-logs/sessions/2026/10/01"
printf '{"type":"session_meta"}\n' > "$scratch/old-logs/sessions/2026/10/01/rollout-2026-10-01T00-00-00-x-0.jsonl"
touch -d '2026-10-01 00:00Z' "$scratch/old-logs/sessions/2026/10/01/rollout-2026-10-01T00-00-00-x-0.jsonl"
run_scorecard() {
    PATH="$here/bin:$PATH" REAL_CURL="$(command -v curl)" STUB_API=http://api.test \
        DATA_HEALTH_API_URL=http://api.test DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
        DATA_HEALTH_NOW=1794096060 DATA_HEALTH_HISTORY="$scratch/history.md" TZ=UTC LC_ALL=en_US.UTF-8 "$here/../run.sh" | grep -v '^appended to '
}
STUB_FIXTURES="$scratch/no-answers" CLAUDE_CONFIG_DIR="$scratch/no-logs" CODEX_HOME="$scratch/old-logs" run_scorecard "$1" > "$scratch/report-empty.txt"
diff "$here/report-empty.txt" "$scratch/report-empty.txt" || fail "the report on no rows differs from report-empty.txt"
! grep -E '^ *green ' "$scratch/report-empty.txt" || fail "a cell or metric graded green on no rows"

# A CLI log requires updates even if the external exporter and SDK never sent anything.
printf 'use\tsession logs written\tgrok-build\t1\t1\t24h\n' > "$scratch/cli-only.tsv"
cli_only="$(DATA_HEALTH_ROWS="$scratch/cli-only.tsv" run_scorecard "$1")"
grep -Eq '^red +normalize +grok-build[.]updates .*no records' <<<"$cli_only" || fail "missing Grok Build updates escaped grading"
! grep -Eq '^red +[^.]+grok-build[.](otel|sdk)' <<<"$cli_only" || fail "CLI use required an optional Grok Build source"

# 1 and 2 on synthetic rows. Raw holds every line of agent-a's log, s-1's and x-1's but the last
# (through byte 45 of s-1's and 25 of x-1's, which count), and none of s-9's.
ch_file < "$here/synthetic.sql"
diff <(sort "$here/metrics.tsv") <(read_metrics "$1") || fail "the metric queries' rows differ from metrics.tsv"
mkdir -p "$scratch/claude/projects/p/s-1/subagents" "$scratch/codex/sessions/2026/11/07"
mkdir -p "$GROK_HOME/sessions/group/gb-1"
ch "SELECT Body FROM $database.raw_otel_logs WHERE stream = 'grok-build.updates' AND LogAttributes['scry.file'] LIKE '%/gb-1/%' ORDER BY Timestamp FORMAT TSVRaw" \
    > "$GROK_HOME/sessions/group/gb-1/updates.jsonl"
touch -d '2026-11-07 06:00Z' "$GROK_HOME/sessions/group/gb-1/updates.jsonl"
printf '{"type":"assistant"}\n{"type":"custom-title"}\n{"type":"user"}\n' > "$scratch/claude/projects/p/s-1.jsonl"
printf '{"type":"user"}\n' > "$scratch/claude/projects/p/s-1/subagents/agent-a.jsonl"
printf '{"type":"user"}\n' > "$scratch/claude/projects/p/s-9.jsonl"
printf '{"type":"response_item"}\n{"type":"response_item"}\n' | zstd -q > "$scratch/codex/sessions/2026/11/07/rollout-2026-11-07T05-00-00-x-1.jsonl.zst"
find "$scratch/claude" "$scratch/codex" -type f -exec touch -d '2026-11-07 06:00Z' {} +
# Written again after the window's end, before the last hour M1 leaves out: still Codex's use.
touch -d '2026-11-07 23:00:30Z' "$scratch/codex/sessions/2026/11/07/rollout-2026-11-07T05-00-00-x-1.jsonl.zst"
STUB_READS="$scratch/reads" STUB_FIXTURES="$here/api" CLAUDE_CONFIG_DIR="$scratch/claude" CODEX_HOME="$scratch/codex" run_scorecard "$1" > "$scratch/report-synthetic.txt"
diff "$here/report-synthetic.txt" "$scratch/report-synthetic.txt" || fail "the report on synthetic rows differs from report-synthetic.txt"
diff "$here/reads.txt" <(sed "s/$database/<database>/" "$scratch/reads" | sort | uniq -c) || fail "the reads' windows, limits or settings differ from reads.txt"
fetch_quota_boundaries() {
    DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
        "$here/../query.sh" 1794006000 1794092400 1793487600 "$here/../claude-quota-boundaries.sql" | cut -f1,2 | sort
}
reset=$'11111111111111111111111111111111\treset'
[[ "$(fetch_quota_boundaries "$1")" == "$reset" ]] || fail "only the unchanged extra-usage counter qualifies"
ch_file < "$here/quota-samples.sql"
diff <(printf '%s\n' "$reset" $'31313131313131313131313131313131\tlimit' \
    $'32323232323232323232323232323232\treset' $'33333333333333333333333333333333\tlimit' \
    $'35353535353535353535353535353535\treset' $'36363636363636363636363636363636\treset' \
    $'41414141414141414141414141414141\tlimit' $'42424242424242424242424242424242\treset' \
    $'44444444444444444444444444444444\treset' $'51515151515151515151515151515151\treset' $'54545454545454545454545454545454\tlimit') \
    <(fetch_quota_boundaries "$1") || fail "only proven quota boundaries qualify"

# Leave 100 calls after both exemptions so billing grades. One partly priced call
# in a reset bracket still counts against both billing and price coverage.
cp -r "$here/api" "$scratch/quota"
{
    head -1 "$here/api/timeline-cc-3"
    tail -n +2 "$here/api/timeline-cc-3" | jq -c '.items[0] as $call | .items += [
        ($call | .id = ("3" * 32)), ($call | .id = ("4" * 32)),
        (range(100; 197) as $n | $call | .id = ("0" * 29 + ($n | tostring)))]
        | .items[1].detail.unpriced_line_count = 1'
} > "$scratch/quota/timeline-cc-3"
# Two more sessions with unknown billing: every such call of one is at a weekly limit, one of the other's is.
{
    head -1 "$here/api/sessions-person-p2"
    tail -n +2 "$here/api/sessions-person-p2" | jq -c --arg week "$(printf week | xxd -p)" --arg reset "$(printf reset | xxd -p)" '
        .items[1] as $row | .items += [$week, $reset | (. + "0" * (32 - length)) as $id | $row | .session.id = $id]'
} > "$scratch/quota/sessions-person-p2"
STUB_FIXTURES="$scratch/quota" CLAUDE_CONFIG_DIR="$scratch/claude" CODEX_HOME="$scratch/codex" run_scorecard "$1" > "$scratch/quota-report"
grep -Eq 'accepted +P1 call billing unknown at quota exhaustion +1 +102 ' "$scratch/quota-report" || fail "quota exhaustion hidden"
grep -Eq 'accepted +P1 call billing unknown before a reset +1 +102 ' "$scratch/quota-report" || fail "reset hidden or unpriced call accepted"
grep -Eq 'red +page +claude-code +P1 call billing unknown +99 +100 ' "$scratch/quota-report" || fail "unexplained billing escaped grading"
grep -Eq 'yellow +P1 call partly or fully unpriced +1 +102 ' "$scratch/quota-report" || fail "unpriced Claude call escaped grading"
grep -Eq 'M6 sessions billing known +1 +3 .*excluded 1 session at a quota boundary' "$scratch/quota-report" || fail "only a session whose every unknown call is at a quota boundary leaves M6"

# A telemetry-only call with measured tokens still needs a price.
cp -r "$here/api" "$scratch/side-price"
sed -i 's/"input_uncached":0/"input_uncached":2/' "$scratch/side-price/timeline-cx-1"
STUB_FIXTURES="$scratch/side-price" CLAUDE_CONFIG_DIR="$scratch/claude" CODEX_HOME="$scratch/codex" run_scorecard "$1" > "$scratch/side-report"
grep -Eq 'P1 call partly or fully unpriced +2 +3 ' "$scratch/side-report" || fail "unpriced telemetry-only call escaped grading"

# A session can span both bounds. Keep a call finishing exactly at the start, a
# partly priced call just before the cutoff and missing ends with no contrary time.
cp -r "$here/api" "$scratch/window"
{
    head -1 "$here/api/timeline-cc-3"
    tail -n +2 "$here/api/timeline-cc-3" | jq -c '
        (.items[0] | del(.id) | .detail.ttft_ms = null | .detail.unpriced_line_count = 1) as $call
        | .items[0].start = "2026-10-31T22:59:59Z" | .items[0].end = "2026-10-31T23:00:00Z"
        | .items += [
            ($call | .end = "2026-10-31T22:59:59.999999999Z"),
            ($call | .end = "2026-11-07T22:59:59.999999999Z"),
            ($call | .start = "2026-11-07T22:59:59Z" | .end = "2026-11-07T23:00:00Z"),
            ($call | .end = "2026-11-07T23:00:00.001Z"),
            ($call | .status = "unknown" | .end = null | .start = "2026-11-07T23:00:00Z"),
            ($call | .status = "unknown" | .end = null)]'
} > "$scratch/window/timeline-cc-3"
# A turn outside the window still proves the in-window Codex call has a rollout.
{
    head -1 "$here/api/timeline-cx-2"
    tail -n +2 "$here/api/timeline-cx-2" | jq -c '
        .items[0].end = "2026-10-31T22:00:00Z"
        | .items += [(.items[1] | .end = "2026-11-07T23:00:01Z")]'
} > "$scratch/window/timeline-cx-2"
STUB_FIXTURES="$scratch/window" CLAUDE_CONFIG_DIR="$scratch/claude" CODEX_HOME="$scratch/codex" run_scorecard "$1" > "$scratch/window-report"
grep -Eq 'P1 call billing unknown +3 +4 ' "$scratch/window-report" || fail "Claude Code billing used the wrong call window"
grep -Eq 'P1 call billing unknown before a reset +1 +5 ' "$scratch/window-report" || fail "reset share used the wrong call window"
grep -Eq 'P1 call partly or fully unpriced +2 +5 ' "$scratch/window-report" || fail "partly priced calls left the window"
grep -Eq 'P1 call untimed +2 +5 ' "$scratch/window-report" || fail "untimed calls used the wrong window"
grep -Eq 'P1 call no end +1 +5 ' "$scratch/window-report" || fail "a missing timestamp hid a missing end"
grep -Eq 'P1 call billing unknown +1 +2 ' "$scratch/window-report" || fail "Codex billing lost the turn or counted a late call"

# Antigravity has no turn end, but a missing tool end still counts.
cp -r "$here/api" "$scratch/agy"
{
    head -1 "$here/api/sessions-person-p2"
    tail -n +2 "$here/api/sessions-person-p2" | jq -c '.items[0].session.harness = "antigravity"'
} > "$scratch/agy/sessions-person-p2"
printf '%s\n' '200 0.130' '{"items":[{"status":"unknown","end":null,"detail":{"kind":"turn","started_by":"person"}},{"status":"unknown","end":null,"detail":{"kind":"tool_call","name":"read_file"}}]}' > "$scratch/agy/timeline-cx-1"
STUB_FIXTURES="$scratch/agy" CLAUDE_CONFIG_DIR="$scratch/claude" CODEX_HOME="$scratch/codex" run_scorecard "$1" > "$scratch/agy-report"
awk '/^[^ ]/ { agy = / page +antigravity / } agy && /P1 step no end +1 +1 / { found = 1 } END { exit !found }' \
    "$scratch/agy-report" || fail "Antigravity must count only the open tool"

# The same run with one setting off, also with its harness absent, and with a setting detection
# doesn't report.
with_harnesses() {
    local secrets="$1" name="$2" edit="$3"
    cp -r "$here/api" "$scratch/api-$name"
    { head -1 "$here/api/harnesses"; tail -n +2 "$here/api/harnesses" | jq -c "$edit"; } > "$scratch/api-$name/harnesses"
    STUB_FIXTURES="$scratch/api-$name" CLAUDE_CONFIG_DIR="$scratch/claude" CODEX_HOME="$scratch/codex" run_scorecard "$secrets"
}
codex_metrics='.harnesses[] | select(.harness == "codex") | .settings[] | select(.key == "otel.metrics_exporter")'
metrics_off="$(grep 'codex.otel metrics ' "$here/report-synthetic.txt" | sed 's/red        \(.*\)-  (no records)/not graded \1-  (not set up: otel.metrics_exporter off)/')"
diff <(echo "$metrics_off") <(with_harnesses "$1" off "($codex_metrics | .is_on) = false" | grep 'codex.otel metrics ') \
    || fail "a stream whose setting is off doesn't read not set up"
diff <(echo "$metrics_off") <(with_harnesses "$1" absent "($codex_metrics | .is_on) = false | (.harnesses[] | select(.harness == \"codex\") | .install) = {\"kind\": \"absent\"}" | grep 'codex.otel metrics ') \
    || fail "the settings of a harness detection reports absent aren't read"
! with_harnesses "$1" stale "del($codex_metrics)" > /dev/null 2>&1 || fail "a setting detection doesn't report didn't fail the run"

# A side model's facet is itself a call. Only a published line can account for it.
ch "INSERT INTO $database.core_llm_call_otel (event_id, ts, stream, raw_ref, session_id, requested_model)
    SELECT toFixedString('side', 16), ts, stream, raw_ref, session_id, 'side-model'
    FROM $database.core_llm_call_otel WHERE event_id = toFixedString('x-facet-1', 16)"
# Neither a link for the same id nor a newer batch in another tenant counts.
ch "INSERT INTO $database.core_link (tenant_id, linker, linker_version, unit, generation, kind, child_event_id)
    SELECT toUUID('00000000-0000-0000-0000-000000000001'), 'codex', 1, toFixedString('x-unit', 16),
        3, kind, toFixedString('side', 16) FROM (SELECT arrayJoin(['batch','tier_of']) AS kind)"
for generation in 1 2; do
    ch "INSERT INTO $database.core_llm_call_line (session_id, llm_call_id, ts, stream, linker_version, generation)
        SELECT session_id, event_id, ts, stream, 2, $generation
        FROM $database.core_llm_call_otel WHERE event_id = toFixedString('side', 16)"
    tiers="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
        "$here/../query.sh" 1794006000 1794092400 1793487600 "$here/../metrics/unlinked-rows.sql" \
        | awk -F'\t' '$2 == "unlinked tier_of" && $6 == "7d" { print $4, $5 }')"
    if (( generation == 1 )); then
        [[ "$tiers" == '1 2' ]] || fail "a superseded line excused an unlinked tier"
    else
        [[ "$tiers" == '0 1' ]] || fail "a published side call counted as an unlinked tier"
    fi
done

# Only a bookkeeping line without its own version can lack a stamp by design.
ch "INSERT INTO $database.raw_otel_logs (Timestamp, Body, ResourceAttributes) VALUES
    ('2026-11-07 05:30:00', '{\"type\":\"session-owner\"}', {'scry.stream': 'claude-code.transcript'}),
    ('2026-11-07 05:30:00', '{\"type\":\"tools-used\"}', {'scry.stream': 'claude-code.transcript'}),
    ('2026-11-07 05:30:00', '{\"type\":\"session-owner\",\"version\":\"2.1.346\"}', {'scry.stream': 'claude-code.transcript'})"
stamps="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794006000 1794092400 1793487600 "$here/../metrics/v1-version.sql")"
grep -Fxq $'raw store\tV1 version stamped\tclaude-code.transcript\t1\t3\t24h' <<<"$stamps" || fail "a versioned owner line escaped the stamp check"

ch_file < "$here/capture-evidence.sql"
hooks="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794006000 1794092400 1793487600 "$here/../metrics/c1-continuity.sql" "$here/../metrics/c2-logs-named.sql")"
grep -Fxq $'capture\tC1 continuity\tclaude-code.hook\t2\t2\t7d' <<<"$hooks" || fail "Cursor hooks changed Claude Code continuity"
for metric in 'C2 logs reach raw' 'C2 subagent logs reach raw'; do
    grep -Fxq $'capture\t'"$metric"$'\tclaude-code.transcript\t1\t7\t24h' <<<"$hooks" || fail "$metric misclassified Cursor hooks"
done

ch_file < "$here/root-turns.sql"
root_turns="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1795478400 1795564800 1794960000 "$here/../metrics/m4-joins.sql" \
    | awk -F'\t' '$2 == "M4 root turns ended" { print $3, $6, $4, $5 }' | sort)"
diff <(printf 'claude-code.transcript %s\n' '2026-11-24T00 0 0' '2026-11-24T01 0 6' '2026-11-24T02 3 3' '7d 3 9') \
    <(printf '%s\n' "$root_turns") || fail "root turn coverage misclassified activity at the cutoff"

ch_file < "$here/subagent-logs.sql"
subagents="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1795132800 1795219200 1794614400 "$here/../metrics/c2-logs-named.sql" \
    | awk -F'\t' '$2 == "C2 subagent logs reach raw" { print $3, $6, $4, $5 }' | sort)"
diff <(printf 'claude-code.transcript %s\n' '2026-11-20T00 1 1' '2026-11-20T01 0 5' '2026-11-20T02 0 6' \
    '2026-11-20T03 0 4' '2026-11-20T04 0 5' '2026-11-20T05 0 3' '2026-11-20T07 0 2' \
    '2026-11-20T09 0 2' '2026-11-20T10 0 1' '2026-11-20T11 0 1' \
    '2026-11-20T12 0 3' '2026-11-20T13 0 1' '2026-11-20T14 0 1' '24h 1 35'
    printf 'codex.rollout %s\n' '2026-11-20T06 0 1' '24h 0 1') <(printf '%s\n' "$subagents") \
    || fail "subagent coverage misclassified a named file"

# With no start hook, an earlier call or error names the agent even across prompts.
# At 15:00 a different agent's call competes without proving the stopped agent existed.
ch "INSERT INTO $database.raw_otel_logs (Timestamp, EventName, LogAttributes, ResourceAttributes) VALUES
    ('2026-11-19 22:00:00', '', {'event.name':'api_request','session.id':'s','agent_id':'suggestion','prompt.id':'prior'},
        {'scry.stream':'claude-code.otel'}),
    ('2026-11-19 23:59:50', 'claude_code.api_error', {'session.id':'s','agent_id':'answered'},
        {'scry.stream':'claude-code.otel'}),
    ('2026-11-20 15:00:00', 'api_request', {'session.id':'s','agent_id':'other','request_id':'other-agent'},
        {'scry.stream':'claude-code.otel','scry.host':'h'})"
# Only a tool hook, a permission hook, a tool event or a span survives for these agents.
ch "INSERT INTO $database.raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes) VALUES
    ('2026-11-19 19:00:00', '{\"session_id\":\"s\",\"hook_event_name\":\"PreToolUse\",\"agent_id\":\"named-request\"}',
        {}, {'scry.stream':'claude-code.hook'}),
    ('2026-11-20 07:00:00', '{\"session_id\":\"s\",\"hook_event_name\":\"PermissionRequest\",\"agent_id\":\"plain-request\"}',
        {}, {'scry.stream':'claude-code.hook'}),
    ('2026-11-20 12:00:00', '', {'session.id':'s','agent_id':'event-agent','event.name':'tool_result'},
        {'scry.stream':'claude-code.otel'})"
ch "INSERT INTO $database.raw_otel_traces (Timestamp, SpanAttributes, ResourceAttributes) VALUES
    ('2026-11-20 12:00:00', {'session.id':'s','gen_ai.conversation.id':'span-agent'}, {'scry.stream':'claude-code.otel'})"
# A parent can name a launched or resumed agent, including after the stop.
ch "INSERT INTO $database.raw_otel_logs (Timestamp, Body, ResourceAttributes) VALUES
    ('2026-11-20 18:00:01', '{\"sessionId\":\"s\",\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"e\"}]},\"toolUseResult\":{\"agentId\":\"launched\"}}',
        {'scry.stream':'claude-code.transcript'}),
    ('2026-11-19 23:00:00', '{\"sessionId\":\"s\",\"type\":\"user\",\"message\":{\"content\":[{\"type\":\"text\"},{\"type\":\"tool_result\",\"tool_use_id\":\"f\"}]},\"toolUseResult\":{\"resumedAgentId\":\"resumed\"}}',
        {'scry.stream':'claude-code.transcript'}),
    ('2026-11-20 12:00:00', '{\"sessionId\":\"s\",\"type\":\"assistant\",\"agentId\":\"sidechain\",\"isSidechain\":true}',
        {'scry.stream':'claude-code.transcript'})"
# A continued agent keeps its ID. Its later hook can confirm the earlier stop
# without adding the later hook's own file to this window.
ch "INSERT INTO $database.raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes) VALUES
    ('2026-11-21 02:00:00', '{\"session_id\":\"s\",\"hook_event_name\":\"SubagentStart\",\"agent_id\":\"later-hook\",\"agent_transcript_path\":\"later.jsonl\"}',
        {}, {'scry.stream':'claude-code.hook'}),
    ('2026-11-21 00:00:00', '', {'session.id':'s','agent_id':'later-event','event.name':'tool_result'},
        {'scry.stream':'claude-code.otel'})"
ch "INSERT INTO $database.raw_otel_traces (Timestamp, SpanAttributes, ResourceAttributes) VALUES
    ('2026-11-21 01:00:00', {'session.id':'s','gen_ai.conversation.id':'later-span'}, {'scry.stream':'claude-code.otel'})"
# A failed call can compete even without an agent or request ID. An error alone
# cannot prove an internal request, even when it carries a request ID.
ch "INSERT INTO $database.raw_otel_logs (Timestamp, EventName, LogAttributes, ResourceAttributes) VALUES
    ('2026-11-20 05:59:59.900', 'claude_code.api_error', {'session.id':'s','prompt.id':'failed-agent','query_source':'agent:custom'},
        {'scry.stream':'claude-code.otel','scry.host':'h'}),
    ('2026-11-20 05:59:59.900', '', {'event.name':'api_retries_exhausted','session.id':'s','prompt.id':'exhausted-agent'},
        {'scry.stream':'claude-code.otel','scry.host':'h'}),
    ('2026-11-20 00:59:59.900', 'api_error', {'session.id':'s','prompt.id':'no-call','query_source':'compact','request_id':'failure'},
        {'scry.stream':'claude-code.otel','scry.host':'h'})"
coverage_with_agent_activity="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1795132800 1795219200 1794614400 "$here/../metrics/c2-logs-named.sql")"
grep -Fxq $'capture\tC2 subagent logs reach raw\tclaude-code.transcript\t1\t3\t2026-11-20T00' <<<"$coverage_with_agent_activity" \
    || fail "an internal request hid a transcript named by earlier agent activity"
grep -Fxq $'capture\tC2 subagent logs reach raw\tclaude-code.transcript\t0\t2\t2026-11-20T06' <<<"$coverage_with_agent_activity" \
    || fail "failed calls did not compete only with their matching prompts"
grep -Fxq $'capture\tC2 subagent logs reach raw\tclaude-code.transcript\t0\t5\t2026-11-20T01' <<<"$coverage_with_agent_activity" \
    || fail "a failed call alone hid a named transcript"
grep -Fxq $'capture\tC2 subagent logs reach raw\tclaude-code.transcript\t0\t1\t2026-11-20T15' <<<"$coverage_with_agent_activity" \
    || fail "another agent's request without a prompt did not compete with the suggestion"
grep -Fxq $'capture\tC2 subagent logs reach raw\tclaude-code.transcript\t0\t2\t2026-11-20T08' <<<"$coverage_with_agent_activity" \
    || fail "a tool or permission hook did not keep the agent's transcript in coverage"
for hour in 16 17 18 19 20 21 22 23; do
    grep -Fxq $'capture\tC2 subagent logs reach raw\tclaude-code.transcript\t0\t1\t2026-11-20T'"$hour" <<<"$coverage_with_agent_activity" \
        || fail "independent agent activity did not keep its transcript in coverage at hour $hour"
done

if grep -Fq '2026-11-21T' <<<"$coverage_with_agent_activity"; then
    fail "a later hook scored outside the capture window"
fi

# The parent's launch result was read exactly at this cutoff, one second after the stop.
late_result="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1795111201 1795197601 1794592801 "$here/../metrics/c2-logs-named.sql")"
grep -Fxq $'capture\tC2 subagent logs reach raw\tclaude-code.transcript\t0\t1\t2026-11-20T18' <<<"$late_result" \
    || fail "a parent result read at the cutoff did not keep the child's transcript in coverage"

# A separate week keeps the rollout and stamp cases independent of the runner's fixtures.
coverage="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794787200 1794873600 1794268800 "$here/../metrics/c3-session-logs.sql" "$here/../metrics/v1-version.sql")"
rollouts="$(awk -F'\t' '$3 == "codex.rollout" && $1 == "capture" { print $6, $4, $5 }' <<<"$coverage" | sort)"
diff <(printf '%s\n' '2026-11-16T01 100 100' '2026-11-16T02 0 0' '2026-11-16T03 0 6' '2026-11-16T04 0 5' \
    '2026-11-16T05 0 10' '2026-11-16T06 0 3' '2026-11-16T07 0 5' '7d 100 129') <(printf '%s\n' "$rollouts") \
    || fail "rollout coverage misclassified temporary, ambiguous or persistent sessions"
routes="$(awk -F'\t' '$1 == "raw store" && $3 ~ /^claude-code/ { print $3, $6, $4, $5 }' <<<"$coverage" | sort)"
diff <(printf '%s\n' 'claude-code.otel events 2026-11-16T02 0 1' 'claude-code.otel events 24h 0 1' \
    'claude-code.transcript 2026-11-16T01 0 0' 'claude-code.transcript 2026-11-16T02 1 4' \
    'claude-code.transcript 2026-11-16T03 0 1' 'claude-code.transcript 24h 1 5') \
    <(printf '%s\n' "$routes") || fail "only unstamped route metadata without a version leaves the denominator"
grades="$(DATA_HEALTH_ROWS=<(printf '%s\n' "$coverage") DATA_HEALTH_HISTORY="$scratch/coverage.md" "$here/../run.sh")"
grep -Eq 'red +C3 sessions with a log +100 +129 ' <<<"$grades" || fail "unexplained missing rollouts escaped grading"
grep -Eq 'not graded +V1 version stamped +1 +5 ' <<<"$grades" || fail "thin stamp coverage received a grade"

# Only "matching" is temporary with neither hooks nor a second tenant.
sources="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794787200 1794873600 1794268800 "$here/../session-sources.sql")"
temporary_id="$(printf 'session\037codex\037matching' | sha256sum | cut -c1-32)"
[[ "$sources" == $'temporary_without_hooks\t'"$temporary_id" ]] || fail "temporary background sources differ: $sources"
# Stored facts and telemetry must agree on the owner.
ch "INSERT INTO $database.core_session_fact (tenant_id, session_id, harness, generation)
    SELECT toUUID('00000000-0000-0000-0000-000000000001'), unhex('$temporary_id'), 'codex', 1"
other_owner="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794787200 1794873600 1794268800 "$here/../session-sources.sql")"
[[ -z "$other_owner" ]] || fail "another tenant inherited a temporary session"
ch "INSERT INTO $database.core_session_fact (tenant_id, session_id, harness, generation, is_deleted)
    SELECT toUUID('00000000-0000-0000-0000-000000000001'), unhex('$temporary_id'), 'codex', 2, 1"

background="$(jq -nc --arg temporary_without_hooks "$temporary_id" \
    '[($temporary_without_hooks, "unknown") as $id | {harness:"codex",id:$id,is_background:true,status:"unknown",llm_call_count:0}]' \
    | jq -r --argjson log_streams '{"codex":"codex.rollout"}' --arg temporary_without_hooks "$temporary_id" --rawfile sdk_sessions /dev/null --rawfile quota_boundary_sessions /dev/null \
        -f "$here/../session-facts.jq")"
background_report="$(DATA_HEALTH_ROWS=<(printf '%s\n' "$background") run_scorecard "$1")"
for fact in ended 'with a folder'; do
    grep -Eq "M6 background sessions $fact +0 +1 .*excluded 1 temporary run" <<<"$background_report" \
        || fail "the scorecard lost the exclusion count for $fact"
    grep -Fxq $'derived\tM6 background sessions '"$fact"$'\tcodex.rollout\t0\t1\t7d' <<<"$background" \
        || fail "an unexplained background session escaped coverage for $fact"
done
grep -Fxq $'derived\tM6 background sessions with an account\tcodex.rollout\t0\t2\t7d' <<<"$background" \
    || fail "a temporary run left account coverage"

# The session list uses the start time even when the first call finishes later.
ch "INSERT INTO $database.raw_otel_logs (Timestamp, TraceId, SpanId, LogAttributes, ResourceAttributes)
    SELECT '2026-11-16 23:59:59', 'crossing', 'init',
        map('event.name', 'codex.conversation_starts', 'conversation.id', 'crossing'), map('scry.stream', 'codex.otel')"
ch "INSERT INTO $database.raw_otel_traces (Timestamp, TraceId, ParentSpanId, SpanName, SpanAttributes, ResourceAttributes)
    SELECT '2026-11-16 23:59:59', 'crossing', 'init', 'session_init.thread_persistence',
        map('session_init.ephemeral', 'true'), map('scry.stream', 'codex.otel')"
ch "INSERT INTO $database.core_llm_call_otel (event_id, ts, stream, session_id)
    SELECT toFixedString('crossing', 16), '2026-11-17 00:00:01', 'codex.otel',
        substring(SHA256(concat('session', char(31), 'codex', char(31), 'crossing')), 1, 16)"
crossing_id="$(printf 'session\037codex\037crossing' | sha256sum | cut -c1-32)"
# A later rerun must ignore evidence beyond the scorecard's one-hour delay.
ch "INSERT INTO $database.raw_otel_traces (Timestamp, SpanName, SpanAttributes, ResourceAttributes)
    SELECT '2026-11-17 01:00:00', 'session_init.thread_persistence',
        map('conversation.id', 'crossing', 'session_init.ephemeral', 'false'), map('scry.stream', 'codex.otel')"
crossing_sources="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794787200 1794873600 1794268800 "$here/../session-sources.sql")"
grep -Fxq $'temporary_without_hooks\t'"$crossing_id" <<<"$crossing_sources" || fail "a late call lost its temporary session"
ch "INSERT INTO $database.raw_otel_traces (Timestamp, SpanName, SpanAttributes, ResourceAttributes)
    SELECT '2026-11-17 00:00:00', 'session_init.thread_persistence',
        map('conversation.id', 'crossing', 'session_init.ephemeral', 'false'), map('scry.stream', 'codex.otel')"
after_resume="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794787200 1794873600 1794268800 "$here/../session-sources.sql")"
[[ "$after_resume" == "$sources" ]] || fail "a late persistent resume escaped coverage"

# An unnamed helper can lose every identifying record except its own initialization span id.
# Empty ids cannot establish ownership, and a second start needs its own proof.
ch "INSERT INTO $database.core_llm_call_otel (event_id, ts, stream, session_id)
    SELECT toFixedString(native, 16), '2026-11-16 08:00:00', 'codex.otel',
        substring(SHA256(concat('session', char(31), 'codex', char(31), native)), 1, 16)
    FROM (SELECT arrayJoin(['orphan', 'no-ids', 'restarted']) AS native)"
ch "INSERT INTO $database.raw_otel_logs (Timestamp, TraceId, SpanId, LogAttributes, ResourceAttributes)
    SELECT '2026-11-16 08:00:00', native, init,
        map('event.name', 'codex.conversation_starts', 'conversation.id', native), map('scry.stream', 'codex.otel')
    FROM values('native String, init String', ('orphan', 'parent'), ('no-ids', ''), ('restarted', 'one'), ('restarted', 'two'))"
ch "INSERT INTO $database.raw_otel_traces (Timestamp, TraceId, ParentSpanId, SpanName, SpanAttributes, ResourceAttributes)
    SELECT '2026-11-16 08:00:00', native, init, 'session_init.thread_persistence',
        map('session_init.ephemeral', 'true'), map('scry.stream', 'codex.otel')
    FROM values('native String, init String', ('orphan', 'helper'), ('no-ids', ''), ('restarted', 'one'))"

# A persistent resume can lose its start or its span. Only an absent event.name falls
# back to EventName, and the other tenant's persistence cannot contradict this one.
ch "INSERT INTO $database.raw_otel_traces (Timestamp, TraceId, SpanName, SpanAttributes, ResourceAttributes) VALUES
    ('2026-11-16 08:00:00', '', 'session_init.thread_persistence',
        {'conversation.id':'temporary','session_init.ephemeral':'false'}, {'scry.stream':'codex.otel'}),
    ('2026-11-16 08:00:00', 'match', 'session_init.thread_persistence',
        {'conversation.id':'matching','session_init.ephemeral':'false'},
        {'scry.stream':'codex.otel','scry.tenant_id':'00000000-0000-0000-0000-000000000001'})"
ch "INSERT INTO $database.raw_otel_logs (Timestamp, TraceId, EventName, LogAttributes, ResourceAttributes) VALUES
    ('2026-11-16 08:00:00', 'hook-resume', 'codex.conversation_starts',
        {'conversation.id':'hook'}, {'scry.stream':'codex.otel'}),
    ('2026-11-16 08:00:00', 'other', 'codex.conversation_starts',
        {'conversation.id':'child','event.name':''}, {'scry.stream':'codex.otel'})"
query_session_log_coverage() {
    DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
        "$here/../query.sh" 1794787200 1794873600 1794268800 "$here/../metrics/c3-session-logs.sql"
}
resumes="$(query_session_log_coverage "$1")"
grep -Fxq $'capture\tC3 sessions with a log\tcodex.rollout\t100\t101\t2026-11-16T01' <<<"$resumes" || fail "a named persistent resume escaped coverage"
grep -Fxq $'capture\tC3 sessions with a log\tcodex.rollout\t0\t2\t2026-11-16T02' <<<"$resumes" || fail "a resumed session used the wrong event name or tenant"
grep -Fxq $'capture\tC3 sessions with a log\tcodex.rollout\t0\t3\t2026-11-16T08' <<<"$resumes" || fail "a start borrowed another initialization's persistence"

# A replayed start has the same timestamp. A later start cannot reuse the named
# persistence span of an earlier one when neither has an initialization id.
ch "INSERT INTO $database.raw_otel_logs (Timestamp, TraceId, LogAttributes, ResourceAttributes) VALUES
    ('2026-11-16 01:59:00', 'match', {'event.name':'codex.conversation_starts','conversation.id':'matching'},
        {'scry.stream':'codex.otel'})"
restarted="$(query_session_log_coverage "$1")"
grep -Fxq $'capture\tC3 sessions with a log\tcodex.rollout\t0\t3\t2026-11-16T02' <<<"$restarted" || fail "a restart reused a named persistence span"

# Span several index granules with the same final nanosecond. ClickHouse 26.3 can skip
# whole granules after the first one when the upper bound has only second precision. An exponential
# histogram point between them counts like the gauge points.
ch "INSERT INTO $database.raw_otel_metrics_gauge (TimeUnix, ResourceAttributes, MetricName)
    SELECT multiIf(number = 0, '2026-11-24 22:59:59.999999999', number = 1, '2026-11-24 23:00:00',
        number = 2, '2026-11-25 22:00:00', number = 20002, '2026-11-25 23:00:00', '2026-11-25 22:59:59.999999999'),
        map('scry.stream', 'codex.otel'), 'test.window' FROM numbers(20003)"
ch "INSERT INTO $database.core_pipeline_range (ts, stream, raw_table, mapped_count, block_first)
    SELECT TimeUnix, stream, 'raw_otel_metrics_gauge', 1, row_number() OVER (ORDER BY TimeUnix)
    FROM $database.raw_otel_metrics_gauge WHERE MetricName = 'test.window'"
ch "INSERT INTO $database.raw_otel_metrics_exponential_histogram (TimeUnix, ResourceAttributes)
    VALUES ('2026-11-25 10:00:00', {'scry.stream':'codex.otel'})"
ch "INSERT INTO $database.core_pipeline_range (ts, stream, raw_table, skipped_count_by_rule, block_first)
    VALUES ('2026-11-25 10:00:00', 'codex.otel', 'raw_otel_metrics_exponential_histogram', {'histogram_copy':1}, 1)"
window_counts="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1795561200 1795647600 1795042800 "$here/../metrics/r0-control-totals.sql" "$here/../metrics/v1-version.sql" |
    awk -F'\t' '$3 == "codex.otel metrics" {print $2, $6, $4, $5}' | sort)"
diff <(printf '%s\n' 'R0 control totals 2026-11-24T23 1 1' 'R0 control totals 2026-11-25T10 1 1' \
    'R0 control totals 2026-11-25T22 20000 20000' 'R0 control totals 24h 20002 20002' \
    'V1 version stamped 2026-11-24T23 0 1' 'V1 version stamped 2026-11-25T10 0 1' \
    'V1 version stamped 2026-11-25T22 0 20000' 'V1 version stamped 24h 0 20002') \
    <(printf '%s\n' "$window_counts") || fail "a metric lost the final nanosecond or crossed a window boundary"

# The two p95 ranks span ten-minute buckets in one hour and share a second in the other.
# Over both hours the ranks fall in different seconds of the same bucket.
ch "INSERT INTO $database.raw_otel_logs (Timestamp, ResourceAttributes, InsertTime)
    WITH toDateTime64('2026-11-07 05:30:00', 3) + toIntervalHour(intDiv(number, 20)) AS inserted,
        multiIf(number < 18, 0, number = 18, 599000, number = 19, 1201000, number < 39, 60410, 60990) AS lag_ms
    SELECT inserted - toIntervalMillisecond(lag_ms), map('scry.stream', 'test.lag'), inserted FROM numbers(40)"
lags="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794006000 1794092400 1793487600 "$here/../metrics/ingest-lag.sql" |
    awk -F'\t' '$3 == "test.lag" {print $6, $4, $5}' | sort)"
diff <(printf '%s\n' '2026-11-07T05 629 20' '2026-11-07T06 60 20' '24h 88 40') <(printf '%s\n' "$lags") \
    || fail "ingest lag did not interpolate the two p95 ranks"

# An archived rollout with a held first line counts through its newline. Empty and recent
# logs count as use, but have no capture reading. An unreadable log must fail the run.
archive="$scratch/scan/archived_sessions"
mkdir -p "$archive"
printf 'one\ntwo' > "$archive/rollout-a.jsonl"
touch -d @100 "$archive/rollout-a.jsonl"
touch -d @101 "$archive/rollout-empty.jsonl"
printf 'new\n' > "$archive/rollout-new.jsonl"
touch -d @6400 "$archive/rollout-new.jsonl"
# The first rollout began at the cutoff. The other began before it and was appended to later.
printf '%s\n' '{"type":"session_meta","timestamp":"1970-01-01T01:00:00Z"}' > "$archive/rollout-late.jsonl"
printf '%s\n' '{"type":"session_meta","timestamp":"1970-01-01T00:59:59Z"}' > "$archive/rollout-resumed.jsonl"
touch -d @6500 "$archive/rollout-late.jsonl" "$archive/rollout-resumed.jsonl"
zstd -q -c "$archive/rollout-late.jsonl" > "$archive/rollout-archived.jsonl.zst"
agy="$SCRY_GEMINI_HOME/antigravity-cli/brain"
mkdir -p "$agy"/{one,two}/.system_generated/logs
printf 'a\nb\n' > "$agy/one/.system_generated/logs/transcript_full.jsonl"
printf 'copy\n' > "$agy/one/.system_generated/logs/transcript.jsonl"
printf 'c\n' > "$agy/two/.system_generated/logs/transcript_full.jsonl"
touch -d @500 "$agy"/*/.system_generated/logs/*.jsonl
for index in 0 false; do
    mkdir -p "$agy/$index/.system_generated/logs"
    late="$agy/$index/.system_generated/logs/transcript_full.jsonl"
    printf '{"type":"USER_INPUT","step_index":%s,"created_at":"1970-01-01T01:00:00Z"}\n' "$index" > "$late"
    touch -d @6500 "$late"
done
# Grok Build reuses both the filename and, across groups, the session folder.
export GROK_HOME="$scratch/scan-grok"
grok="$GROK_HOME/sessions"
mkdir -p "$grok"/{one,two}/shared "$grok/one/other"
printf 'a\nb\nc\n' | zstd -q > "$grok/one/shared/updates.jsonl.zst"
printf 'd\n' > "$grok/two/shared/updates.jsonl"
printf 'e\n' > "$grok/one/other/updates.jsonl"
printf 'ignore\n' > "$grok/one/other/session.jsonl"
touch -d @500 "$grok"/*/*/*
ch "INSERT INTO $database.raw_otel_logs (Timestamp, LogAttributes, ResourceAttributes) VALUES
    ('2026-11-07 05:30:00', {'scry.file': '/sample/antigravity-cli/brain/one/.system_generated/logs/transcript_full.jsonl', 'scry.offset': '2'}, {'scry.stream': 'antigravity.transcript'}),
    ('2026-11-07 05:30:00', {'scry.file': '/sample/sessions/one/shared/updates.jsonl', 'scry.offset': '2'}, {'scry.stream': 'grok-build.updates'}),
    ('2026-11-07 05:30:00', {'scry.file': '/sample/sessions/one/other/updates.jsonl'}, {'scry.stream': 'grok-build.updates'}),
    ('2026-11-07 05:30:00', {'scry.file': '/sample/sessions/two/shared/updates.jsonl', 'scry.offset': '0'}, {'scry.stream': 'grok-build.sdk'}),
    ('2026-11-07 05:30:00', {'scry.file': '/sessions/2025/12/31/rollout-a.jsonl', 'scry.offset': '0'}, {'scry.stream': 'codex.rollout'}),
    ('2026-11-07 05:30:00', {'scry.file': '/config/projects/sample/late.jsonl', 'scry.offset': '25'}, {'scry.stream': 'claude-code.transcript'}),
    ('2026-11-07 05:30:00', {'scry.file': '/config/projects/sample/late/subagents/agent-a.jsonl', 'scry.offset': '0'}, {'scry.stream': 'claude-code.transcript'}),
    ('2026-11-07 05:30:00', {'scry.file': '/config/projects/sample/late/subagents/workflows/wf-1/agent-b.jsonl', 'scry.offset': '0'}, {'scry.stream': 'claude-code.transcript'})"
offsets="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794006000 1794092400 1793487600 "$here/../held-offsets.sql")"
scan_logs() {
    CLAUDE_CONFIG_DIR="$scratch/scan-claude" CODEX_HOME="$scratch/scan" \
        timeout 5s python3 "$@" "$here/../session-logs.py" 50 100 3600 10000 <<< "$offsets"
}
expect_scan_error() {
    local expected="$1" status=0
    shift
    scan_logs "$@" > /dev/null 2>"$scratch/scan-error" || status=$?
    if [[ "$status" != 1 ]] || ! grep -Fq "$expected" "$scratch/scan-error"; then
        fail "expected $expected from the log scan, got exit $status: $(cat "$scratch/scan-error")"
    fi
}
actual="$(scan_logs)"
diff <(printf '%s\t%s\t%s\t%d\t%d\t%s\n' \
        use 'session logs written' claude-code 0 0 24h \
        use 'session logs written' claude-code 0 0 7d \
        use 'session logs written' codex 3 5 24h \
        use 'session logs written' codex 6 6 7d \
        capture 'M1 transcript capture' codex.rollout 4 7 all \
        capture 'M1 files absent' codex.rollout 0 1 all \
        use 'session logs written' antigravity 3 4 24h \
        use 'session logs written' antigravity 4 4 7d \
        capture 'M1 transcript capture' antigravity.transcript 4 6 all \
        capture 'M1 files absent' antigravity.transcript 1 2 all \
        use 'session logs written' grok-build 3 3 24h \
        use 'session logs written' grok-build 3 3 7d \
        capture 'M1 transcript capture' grok-build.updates 4 10 all \
        capture 'M1 files absent' grok-build.updates 2 3 all) \
    <(printf '%s\n' "$actual") || fail "session log capture or use differs"

# A rename between listing and opening retries this harness without counting any log twice.
after_move="$(scan_logs -c '
import os, runpy, sys
def archive(event, args):
    if event == "open" and str(args[0]).endswith("/rollout-resumed.jsonl"):
        os.rename(args[0], args[0].replace("resumed", "moved"))
sys.addaudithook(archive)
sys.argv = sys.argv[1:]
runpy.run_path(sys.argv[0])
')"
[[ -f "$archive/rollout-moved.jsonl" && "$after_move" == "$actual" ]] || fail "a rename changed the scan"

# Archive two already measured rollouts, compressing one before the archive listing.
active="$scratch/scan/sessions/2025/12/31"
mkdir -p "$active"
mv "$archive/rollout-a.jsonl" "$archive/rollout-new.jsonl" "$active/"
after_move="$(scan_logs -c '
import runpy, subprocess, sys
from pathlib import Path
active, archive_dir = map(Path, sys.argv[1:3])
held = active / "rollout-a.jsonl"
def archive(event, args):
    if event == "os.scandir" and Path(args[0]) == archive_dir and held.exists():
        (active / "rollout-new.jsonl").rename(archive_dir / "rollout-new.jsonl")
        subprocess.run(["zstd", "-q", "--rm", held, "-o", archive_dir / "rollout-a.jsonl.zst"], check=True)
sys.addaudithook(archive)
sys.argv = sys.argv[3:]
runpy.run_path(sys.argv[0])
' "$active" "$archive")"
[[ -f "$archive/rollout-a.jsonl.zst" && "$after_move" == "$actual" ]] || fail "archiving counted a rollout twice"

# The rollout resumed at the cutoff. An out-of-order event or an uncertain
# timestamp anywhere in the file must still count as possible use.
gap="$active/rollout-gap.jsonl"
header='{"type":"session_meta","timestamp":"1970-01-01T00:01:37Z"}'
opened='{"type":"event_msg","timestamp":"1970-01-01T00:01:38Z","payload":{"type":"task_started","turn_id":"old"}}'
closed='{"type":"event_msg","timestamp":"1970-01-01T00:01:39Z","payload":{"type":"task_complete","turn_id":"old"}}'
before="$(printf '%s\n' "$header" "$opened" "$closed")"
later='{"type":"event_msg","timestamp":"1970-01-01T01:00:00Z","payload":{"type":"task_started","turn_id":"new"}}'
printf '%s\n' "$header" "$opened" '{"type":"event_msg","timestamp":"1970-01-01T01:00:00Z","payload":{"type":"task_complete","turn_id":"old"}}' > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(scan_logs)" \
    || fail "a long turn spanning the window escaped coverage"
printf '%s\n' "$header" "$opened" "$later" > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(scan_logs)" \
    || fail "a later start hid an unfinished turn"
printf '%s\n' "$before" '{"type":"event_msg","timestamp":"1970-01-01T01:00:00Z","payload":{"type":"task_started","turn_id":"new","started_at":3599}}' > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(scan_logs)" \
    || fail "the record clock hid an in-window start"
for clock in '"started_at_ms":3599999' '"completed_at_ms":100000'; do
    printf '%s\n' "$before" "$later" '{"type":"event_msg","timestamp":"1970-01-01T01:00:01Z","payload":{"type":"item_completed","turn_id":"new",'"$clock"'}}' > "$gap"
    grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(scan_logs)" \
        || fail "an item clock inside the window escaped coverage"
done
printf '%s\n' "$before" "$later" '{"type":"event_msg","timestamp":"1970-01-01T01:00:01Z","payload":{"type":"item_completed","turn_id":"new","started_at_ms":3600000,"completed_at_ms":3601000}}' > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t3\t6\t24h' <<<"$(scan_logs)" \
    || fail "an item starting at the cutoff counted as use"
printf '%s\n' "$before" '{"type":"turn_context","timestamp":"1970-01-01T00:01:39Z","payload":{"turn_id":"other"}}' "$later" > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(scan_logs)" \
    || fail "a turn context without a recorded end escaped coverage"
# Codex records history injected before a turn under an id no turn has.
for injected in 00:01:39Z 01:00:00Z; do
    printf '%s\n' "$before" '{"type":"turn_context","timestamp":"1970-01-01T'"$injected"'","payload":{"turn_id":"auto-compact-0"}}' "$later" > "$gap"
    grep -Fxq $'use\tsession logs written\tcodex\t3\t6\t24h' <<<"$(scan_logs)" \
        || fail "injected history counted as an unfinished turn"
done
printf '%s\n' "$before" '{"type":"turn_context","timestamp":"1970-01-01T00:01:40Z","payload":{"turn_id":"auto-compact-0"}}' "$later" > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(scan_logs)" \
    || fail "history injected inside the window escaped coverage"
printf '%s\n' "$before" "$later" > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t3\t6\t24h' <<<"$(scan_logs)" \
    || fail "a resume after an idle window counted as use"
for event in '{"timestamp":"1970-01-01T00:01:40Z"}' '{"timestamp":"1970-01-01T01:00:00"}' \
    '{"timestamp":"1970-01-01T00:01:40Z","timestamp":"1970-01-01T01:00:00Z"}' \
    '{"timestamp":"1970-01-01T02:00:00+00:60"}' '{"timestamp":"1970-01-01T01:00:00Z","value":NaN}' '{}' '{'; do
    printf '%s\n' "$before" "$later" "$event" > "$gap"
    grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(scan_logs)" \
        || fail "an active or uncertain rollout escaped coverage"
done
# The same old fragment can hide a new turn after a close. Only a fragment
# inside a turn that closed before the window can be set aside.
inside_offset=$((${#header} + ${#opened} + 2))
damaged_start='{"type":"event_msg","payload":{"type":"task_started"'
printf '%s\n' "$before" '{' "$later" > "$gap"
ch "INSERT INTO $database.raw_otel_logs (Timestamp, InsertTime, Body, LogAttributes, ResourceAttributes)
    VALUES (99, 99, '{', {'scry.file': '/archive/rollout-gap.jsonl', 'scry.offset': '$((${#before} + 1))'}, {'scry.stream': 'codex.rollout'}),
        (99, 99, '{', {'scry.file': '/archive/rollout-gap.jsonl', 'scry.offset': '$inside_offset'}, {'scry.stream': 'codex.rollout'}),
        (99, 99, '$damaged_start', {'scry.file': '/archive/rollout-gap.jsonl', 'scry.offset': '$inside_offset'}, {'scry.stream': 'codex.rollout'})"
gap_offsets="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 100 3600 0 "$here/../held-offsets.sql")"
grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(offsets="$gap_offsets" scan_logs)" \
    || fail "a damaged line after the last closed turn escaped coverage"
printf '%s\n' "$header" "$opened" '{' "$closed" "$later" > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t3\t6\t24h' <<<"$(offsets="$gap_offsets" scan_logs)" \
    || fail "a held fragment inside a closed turn counted as new use"
printf '%s\n' "$header" "$opened" '{' "$later" > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(offsets="$gap_offsets" scan_logs)" \
    || fail "a held fragment in an unfinished turn escaped coverage"
printf '%s\n' "$header" "$opened" "$damaged_start" "$closed" "$later" > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(offsets="$gap_offsets" scan_logs)" \
    || fail "a damaged turn start borrowed another turn's end"
printf '%s\n' "$header" "$opened" '[' "$closed" "$later" > "$gap"
grep -Fxq $'use\tsession logs written\tcodex\t4\t6\t24h' <<<"$(offsets="$gap_offsets" scan_logs)" \
    || fail "a changed record borrowed a previous record's date"
rm "$gap"

scan_logs -c '
import io, json, runpy, sys
from hashlib import sha256
resume = sys.argv.pop(1).encode() + b"\n"
sys.argv = sys.argv[1:]
scanner = runpy.run_path(sys.argv[0])
is_outside_window = scanner["is_rollout_outside_window"]


# Each clock must stay on the same side of the gap as its record.
clocks_agree = scanner["clocks_agree"]
for clock in ("started_at", "completed_at", "started_at_ms", "completed_at_ms"):
    scale = 1000 if clock.endswith("_ms") else 1
    assert clocks_agree({clock: 100 * scale - 1}, 99, 100, 3600)
    assert clocks_agree({clock: 3600 * scale}, 3600, 100, 3600)
    for bad in (True, None, 100 * scale, 3600 * scale - 1):
        assert not clocks_agree({clock: bad}, 99, 100, 3600)
        assert not clocks_agree({clock: bad}, 3600, 100, 3600)
assert not clocks_agree({"started_at": 99, "completed_at_ms": 3600000}, 3600, 100, 3600)

# The old turn must end before a different turn can resume the session.
turns = scanner["RolloutTurns"](100, 3600)
def event_record(kind, turn):
    return {"type": "event_msg", "payload": {"type": kind, "turn_id": turn}}
old = event_record("task_started", "old")
new = event_record("task_started", "new")
assert not turns.try_apply(old, 99, True)
assert turns.try_apply(old, 99, False)
assert not turns.try_apply(new, 3600, False)
assert not turns.has_gap()
assert turns.try_apply(event_record("turn_aborted", "old"), 99, False)
assert not turns.try_apply(old, 3600, False)
assert not turns.try_apply(new, 3599, False)
assert turns.try_apply(new, 3600, False)
assert turns.has_gap()
assert not turns.try_apply({"type": "turn_context", "payload": {"turn_id": "old"}}, 3601, False)

# A fork can start partway through a turn it copied, which stays open until its end.
turns = scanner["RolloutTurns"](100, 3600)
assert turns.try_apply({"type": "turn_context", "payload": {"turn_id": "copied"}}, 99, False)
assert not turns.try_apply(new, 3600, False)
assert turns.try_apply(event_record("task_complete", "copied"), 99, False)
assert turns.try_apply(new, 3600, False)
assert turns.has_gap()
turns = scanner["RolloutTurns"](100, 3600)
assert turns.try_apply(event_record("task_complete", "copied"), 99, False)
assert not turns.try_apply(event_record("task_complete", "other"), 3600, False)
assert not turns.try_apply({"type": "turn_context", "payload": {"turn_id": ["auto-compact-0"]}}, 99, False)

# A truncated turn start must not use the timestamp of the next record.
prefix, close, restart = resume.rsplit(b"\n", 3)[:3]
def is_resume_outside_window(*fragments, retry=close, before=prefix):
    data = before + b"\n"
    held = set()
    for fragment in fragments:
        held.add((len(data), sha256(fragment).hexdigest()))
        data += fragment + b"\n"
    data += retry + b"\n" + restart + b"\n"
    return is_outside_window(io.BytesIO(data), len(data), 100, 3600, held, 0)

assert not is_resume_outside_window(b"{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_sta")
item = b"{\"timestamp\":\"1970-01-01T00:01:38Z\",\"ordinal\":5,\"type\":\"event_msg\",\"payload\":{\"type\":\"item_completed\""
retry = item.replace(b"38Z", b"39Z") + b"}}\n" + close
assert is_resume_outside_window(b"{\"timestamp", item[:-8], item, retry=retry)
assert not is_resume_outside_window(item, retry=retry.replace(b":5,", b":6,"))
assert not is_resume_outside_window(item[:-8] + b"x", item, retry=retry)
assert not is_resume_outside_window(item.replace(b"01:38Z", b"01:40Z"), retry=retry)
for stamp in (b"", b"1970-01-01T00:01Z"):
    assert not is_resume_outside_window(item.replace(b"1970-01-01T00:01:38Z", stamp), retry=retry)
assert not is_resume_outside_window(close.split(b"complete")[0])
assert is_resume_outside_window(item[:20], item[:46], retry=item + b"}}\n" + close)

# A shorter retry must not erase a longer prefix or a literal timestamp.
add_prefix = scanner["add_retry_prefix"]
prefixes = {}
assert add_prefix(prefixes, item, 100)
assert add_prefix(prefixes, item[:-8], 100)
assert add_prefix(prefixes, item[:20], 100)
assert not add_prefix(prefixes, item[:-8] + b"x", 100)
assert not add_prefix({}, b"{\"type\":\"task_sta", 100)
def matches_retry(line):
    return scanner["matches_retry"](prefixes, line, json.loads(line), 100, {"old"})
line = retry.splitlines()[0]
assert matches_retry(line)
assert not matches_retry(line.replace(b"1970", b"1969"))
assert not matches_retry(line.replace(b"completed", b"started"))

# A late event from a different turn cannot identify a damaged line in the open turn.
earlier = (prefix + b"\n" + close).replace(b"old", b"earlier")
two_turns = earlier + b"\n" + prefix.split(b"\n")[1]
for turn in (b"old", b"earlier"):
    fragment = item + b",\"turn_id\":\"" + turn + b"\""
    complete = fragment + b"}}\n" + close
    assert is_resume_outside_window(fragment, retry=complete, before=two_turns) == (turn == b"old")
    response = fragment.replace(b"event_msg", b"response_item").replace(b"item_completed", b"message")
    complete = response + b"}}\n" + close
    assert is_resume_outside_window(response, retry=complete, before=two_turns) == (turn == b"old")

# An in-window line at the hinted offset avoids reading a long prefix.
# A stale offset must still fall back to the full scan.
header = b"{\"type\":\"session_meta\",\"timestamp\":\"1970-01-01T00:01:39Z\"}\n"
event = b"{\"timestamp\":\"1970-01-01T00:01:40Z\"}\n"
late = b"{\"timestamp\":\"1970-01-01T01:00:00Z\"}\n"
class Active(io.BytesIO):
    def readline(self, size):
        assert self.tell() in (0, len(header + late))
        return super().readline(size)
data = header + late + event
assert not is_outside_window(Active(data), len(data), 100, 3600, None, len(header + late))
assert not is_outside_window(io.BytesIO(data), len(data), 100, 3600, None, len(header))
assert is_outside_window(io.BytesIO(resume), len(resume), 100, 3600, None, len(header))

# A second scan of the same bytes can skip decoding the body. Invalidate
# that proof on an equal-length edit, a new window or lost fragment evidence.
class Repeat(io.BytesIO):
    def readline(self, size):
        assert self.tell() == 0
        return super().readline(size)
cache = scanner["gap_cache"]
scanner["save_gaps"](cache, scanner["current_gaps"])
scanner["previous_gaps"].update(scanner["read_gaps"](cache))
assert is_outside_window(Repeat(resume), len(resume), 100, 3600, None, 0)
changed = resume.replace(b"00:01:39", b"00:01:40")
assert not is_outside_window(io.BytesIO(changed), len(resume), 100, 3600, None, 0)
assert not is_outside_window(io.BytesIO(resume), len(resume), 99, 3600, None, 0)
assert not is_outside_window(Repeat(resume + event), len(resume), 100, 3600, None, 0)
damaged = prefix + b"\n{\n" + close + b"\n" + restart + b"\n"
held = {(len(prefix) + 1, sha256(b"{").hexdigest())}
assert is_outside_window(io.BytesIO(damaged), len(damaged), 100, 3600, held, 0)
scanner["previous_gaps"].update(scanner["current_gaps"])
assert is_outside_window(Repeat(damaged), len(damaged), 100, 3600, held, 0)
assert not is_outside_window(io.BytesIO(damaged), len(damaged), 100, 3600, None, 0)

# An out-of-order event can arrive during a first scan too.
scanner["previous_gaps"].clear()
assert not is_outside_window(io.BytesIO(resume + event), len(resume), 100, 3600, None, 0)
late_header = header.replace(b"00:01:39", b"01:00:00")
for hint in (0, len(late_header), len(late_header) + 1):
    assert is_outside_window(io.BytesIO(late_header + event), len(late_header + event), 100, 3600, None, hint)
' "$before"$'\n'"$later" >/dev/null

# Only a complete first user prompt can put the session outside the window.
first_prompt='{"method":"session/update","timestamp":3600,"params":{"sessionId":"g","update":{"sessionUpdate":"user_message_chunk","_meta":{"promptIndex":0}}}}'
grok_log() {
    mkdir -p "$grok/group/$1"
    jq -c "$2" <<<"$first_prompt" > "$grok/group/$1/updates.jsonl"
}
grok_log late '.'
grok_log agent 'del(.timestamp) | .params._meta.agentTimestampMs = 3600000'
zstd -q --rm "$grok/group/agent/updates.jsonl"
actual="$(scan_logs)"
grep -Fxq $'use\tsession logs written\tgrok-build\t3\t5\t24h' <<<"$actual" || fail "late Grok Build prompts counted as use"
grok_log resumed '.params.update._meta.promptIndex = 2'
grok_log prior '.timestamp = 3599.9'
grok_log clocks '.params._meta.agentTimestampMs = 3599999'
grok_log boolean '.params.update._meta.promptIndex = false'
grok_log missing 'del(.params.sessionId)'
grok_log unknown '.method = "other"'
grok_log assistant '.params.update.sessionUpdate = "agent_message_chunk"'
grok_log incomplete 'del(.timestamp)'
mkdir -p "$grok/group/partial"
printf '%s' "$first_prompt" > "$grok/group/partial/updates.jsonl"
actual="$(scan_logs)"
grep -Fxq $'use\tsession logs written\tgrok-build\t12\t14\t24h' <<<"$actual" || fail "a resumed or ambiguous Grok Build session escaped coverage"

# A cutoff header can span multiple chunks. A valid prefix alone cannot exclude a file.
header="$(cat "$archive/rollout-late.jsonl")"
printf '%65536s%s\n' '' "$header" > "$archive/rollout-large.jsonl"
zstd -q -c "$archive/rollout-large.jsonl" > "$archive/rollout-large-copy.jsonl.zst"
actual="$(scan_logs)"
grep -Fxq $'use\tsession logs written\tcodex\t3\t7\t24h' <<<"$actual" || fail "a large header counted as use"
printf '%-8388608sjunk\n' "$header" > "$archive/rollout-prefix.jsonl"
zstd -q -c "$archive/rollout-prefix.jsonl" > "$archive/rollout-prefix-copy.jsonl.zst"
actual="$(scan_logs)"
grep -Fxq $'use\tsession logs written\tcodex\t5\t9\t24h' <<<"$actual" || fail "a header prefix suppressed use"

# Only capture needs the whole archive, including the integrity of the last frame.
partial="$archive/rollout-partial.jsonl.zst"
{ printf '%s\n' "$header"; head -c 1048576 /dev/zero; } | zstd -q -c > "$partial"
printf 'junk' >> "$partial"
actual="$(scan_logs)"
grep -Fxq $'use\tsession logs written\tcodex\t5\t10\t24h' <<<"$actual" || fail "use read past the header"
touch -d @5000 "$partial"
expect_scan_error CalledProcessError
rm "$partial"

# A new Claude transcript outside the window does not imply earlier activity.
project="$scratch/scan-claude/projects/sample"
mkdir -p "$project"
root='{"type":"attachment","parentUuid":null,"timestamp":"1970-01-01T01:00:00Z"}'
printf '%s\n' '{"type":"session-owner"}' '{"type":"queue-operation","timestamp":"1970-01-01T01:00:01Z"}' \
    '{"type":"mode"}' '{"type":"atis-latch"}' "$root" > "$project/late.jsonl"
printf '%s\n' '{"type":"user","parentUuid":null,"timestamp":"1970-01-01T00:59:59Z"}' "$root" > "$project/resumed.jsonl"
printf '%s\n' '{"type":"unknown"}' "$root" > "$project/unknown.jsonl"
printf '%s\n' '{"type":"custom-title","timestamp":"1970-01-01T00:59:59Z"}' "$root" > "$project/title.jsonl"
printf '%s\n' '{"type":"user","parentUuid":"earlier","timestamp":"1970-01-01T01:00:00Z"}' > "$project/child.jsonl"
actual="$(scan_logs)"
grep -Fxq $'use\tsession logs written\tclaude-code\t4\t5\t24h' <<<"$actual" || fail "Claude activity crossed the cutoff"

# This session was idle all window, then resumed. Metadata without a date shows no use, but a
# record in the window, an unclear date or a damaged line might.
idle='{"type":"user","parentUuid":null,"timestamp":"1970-01-01T00:01:39Z"}'
printf '%s\n' '{"type":"mode"}' "$idle" '{"type":"cost-state"}' "$root" > "$project/gap.jsonl"
grep -Fxq $'use\tsession logs written\tclaude-code\t4\t6\t24h' <<<"$(scan_logs)" || fail "a Claude session resumed after an idle window counted as use"
printf '%s\n' '{"type":"queue-operation","timestamp":"1970-01-01T01:00:00Z"}' "$idle" "$root" > "$project/gap.jsonl"
grep -Fxq $'use\tsession logs written\tclaude-code\t4\t6\t24h' <<<"$(scan_logs)" || fail "a later fork of an idle Claude session counted as use"
printf '%s\n' '{"type":"mode"}' > "$project/gap.jsonl"
grep -Fxq $'use\tsession logs written\tclaude-code\t5\t6\t24h' <<<"$(scan_logs)" || fail "a Claude transcript with no dated record escaped coverage"
for record in '{"type":"assistant","timestamp":"1970-01-01T00:01:40Z"}' '{"type":"assistant","timestamp":"1970-01-01T01:00:00"}' \
    '{"timestamp":"1970-01-01T00:01:40Z","timestamp":"1970-01-01T01:00:00Z"}' '{"timestamp":"1970-01-01T02:00:00+00:60"}' '[]' '{'; do
    printf '%s\n' "$idle" "$root" "$record" > "$project/gap.jsonl"
    grep -Fxq $'use\tsession logs written\tclaude-code\t5\t6\t24h' <<<"$(scan_logs)" || fail "an active or uncertain Claude transcript escaped coverage: $record"
done
rm "$project/gap.jsonl"

# Both Claude surfaces accept compressed logs. Ignore a copy while the plain file is
# still present, then count held lines inside the decompressed metadata prefix.
zstd -q "$project/late.jsonl"
touch -d @5000 "$project/late.jsonl.zst"
[[ "$(scan_logs)" == "$actual" ]] || fail "compression counted a Claude transcript twice"
agents="$project/late/subagents"
mkdir -p "$agents"
mv "$project/late.jsonl" "$agents/agent-a.jsonl"
zstd -q --rm "$agents/agent-a.jsonl" "$project/resumed.jsonl"
actual="$(scan_logs)"
grep -Fxq $'use\tsession logs written\tclaude-code\t4\t6\t24h' <<<"$actual" || fail "compressed Claude activity crossed the cutoff"
touch -d @5000 "$agents/agent-a.jsonl.zst"
actual="$(scan_logs)"
grep -Fxq $'capture\tM1 transcript capture\tclaude-code.transcript\t112\t400\tall' <<<"$actual" || fail "compressed Claude capture differs"
grep -Fxq $'capture\tM1 files absent\tclaude-code.transcript\t0\t2\tall' <<<"$actual" || fail "compressed Claude offsets are missing"

# A project rename preserves the session id and each subagent's relative path.
mv "$project" "$scratch/scan-claude/projects/renamed"
[[ "$(scan_logs)" == "$actual" ]] || fail "moving a Claude project lost its held offsets"
mv "$scratch/scan-claude/projects/renamed" "$project"

# A different session and a different project each reuse the captured agent's filename.
other_session="$project/other/subagents"
other_project="$scratch/scan-claude/projects/other/late/subagents"
mkdir -p "$other_session" "$other_project"
printf 'one\n' | zstd -q > "$other_session/agent-a.jsonl.zst"
printf 'two\n' > "$other_project/agent-a.jsonl"
touch -d @5000 "$other_session/agent-a.jsonl.zst" "$other_project/agent-a.jsonl"
actual="$(scan_logs)"
grep -Fxq $'capture\tM1 transcript capture\tclaude-code.transcript\t112\t408\tall' <<<"$actual" || fail "another agent got credit for the held line"
grep -Fxq $'capture\tM1 files absent\tclaude-code.transcript\t2\t4\tall' <<<"$actual" || fail "repeated agent names hid missing transcripts"

# A workflow run's transcript sits deeper, beside a journal that is no transcript. A log in a
# folder the collector doesn't tail is absent.
run="$agents/workflows/wf-1"
mkdir -p "$run" "$project/late/elsewhere"
printf 'one\n' | tee "$run/agent-b.jsonl" "$run/journal.jsonl" > "$project/late/elsewhere/agent-c.jsonl"
touch -d @5000 "$run"/* "$project/late/elsewhere/agent-c.jsonl"
actual="$(scan_logs)"
grep -Fxq $'capture\tM1 transcript capture\tclaude-code.transcript\t116\t416\tall' <<<"$actual" || fail "a workflow's held transcript lost its credit"
grep -Fxq $'capture\tM1 files absent\tclaude-code.transcript\t3\t6\tall' <<<"$actual" || fail "a log outside the tailed folders isn't absent"
rm -r "$scratch/scan-claude"

# A session started after the cutoff still contributes its full decompressed size to capture.
touch -d @5000 "$archive/rollout-archived.jsonl.zst"
actual="$(scan_logs)"
grep -Fxq $'capture\tM1 transcript capture\tcodex.rollout\t4\t66\tall' <<<"$actual" || fail "a late session escaped capture"

# Deny the directory listing even when the tests run as root.
expect_scan_error PermissionError -c '
import os, runpy, sys
def deny(event, args):
    if event == "os.scandir" and os.path.basename(args[0]) == "archived_sessions":
        raise PermissionError(args[0])
sys.addaudithook(deny)
sys.argv = sys.argv[1:]
runpy.run_path(sys.argv[0])
'
mkfifo "$archive/rollout-pipe.jsonl"
expect_scan_error 'Expected a regular session log'
rm "$archive/rollout-pipe.jsonl"
ln -s missing "$scratch/scan-claude"
expect_scan_error FileNotFoundError
rm "$scratch/scan-claude"
ln -s missing "$scratch/scan/sessions/2026"
expect_scan_error FileNotFoundError
rm "$scratch/scan/sessions/2026"
ln -s missing "$archive/rollout-broken.jsonl"
expect_scan_error FileNotFoundError

# 3. The grading of fixed rows, and the history it starts.
rm "$scratch/history.md"
printf 'use\tsession logs written\t%s\t0\t1\t24h\n' codex claude-code |
    awk -v day_start=2026-11-06T23 -f "$here/../grade.awk" "$here/../thresholds.tsv" "$here/../grey.tsv" "$here/accepted.tsv" \
        "$here/expected.tsv" "$here/../fact-streams.tsv" - > "$scratch/resumed.tsv"
for cell in $'1\tcapture\tcodex.hook' $'2\traw store\tclaude-code.hook'; do
    harness="$(cut -f3 <<<"$cell" | cut -d. -f1)"
    grep -Fxq "$cell"$'\tcell\t-\tnot graded\t-\t-\t-\t-\t'"$harness"$' sessions began or resumed after the window closed\t-' "$scratch/resumed.tsv" \
        || fail "the scorecard did not explain an idle window before a $harness resume"
done
awk -v day_start=2026-11-06T23 -f "$here/../grade.awk" "$here/../thresholds.tsv" "$here/../grey.tsv" "$here/accepted.tsv" \
    "$here/expected.tsv" "$here/../fact-streams.tsv" "$here/rows.tsv" |
    awk -F'\t' 'NF != 12 { exit 1 }' || fail "a graded row lacks a column"
DATA_HEALTH_ROWS="$here/rows.tsv" DATA_HEALTH_EXPECTED="$here/expected.tsv" DATA_HEALTH_ACCEPTED="$here/accepted.tsv" run_scorecard "$1" > "$scratch/report.txt"
diff "$here/report.txt" "$scratch/report.txt" || fail "the report differs from report.txt"
diff "$here/history.md" "$scratch/history.md" || fail "the history rows differ from history.md"
# After a table with other columns, a run starts a table of its own, and the next run continues it.
old_table=$'| Run | Stage |\n|---|---|\n| 2026-11-01T00:01:00+00:00 | capture |'
printf '%s\n' "$old_table" > "$scratch/history.md"
for _ in 1 2; do DATA_HEALTH_ROWS="$here/rows.tsv" DATA_HEALTH_EXPECTED="$here/expected.tsv" DATA_HEALTH_ACCEPTED="$here/accepted.tsv" run_scorecard "$1" > /dev/null; done
diff <(printf '%s\n\n' "$old_table"; cat "$here/history.md"; tail -n +3 "$here/history.md") "$scratch/history.md" \
    || fail "the history doesn't start a table after one with other columns, or repeats its own header"

# 5. Every row of fact-streams.tsv keys a cell the runner grades (a page metric on a harness, a
# derived one on its session log stream) and names a fact stream setup.tsv sets up.
awk -F'\t' '/^#/ { next } FILENAME == ARGV[1] { harness[$1] = 1; log_stream[$2] = 1; next } FILENAME == ARGV[2] { setup[$1] = 1; next }
    !($4 in setup) || !($1 == "page" && $3 in harness || $1 == "derived" && $3 in log_stream) { print; bad = 1 } END { exit bad }' \
    "$here/../session-log-streams.tsv" "$here/../setup.tsv" "$here/../fact-streams.tsv" || fail "a row of fact-streams.tsv keys no graded cell or names a stream setup.tsv doesn't set up"

# A recorded zero is complete. A missing count on a successful response is not.
ch "INSERT INTO $database.core_llm_call (event_id, ts, stream, status, turn_id, requested_model, input_uncached, cache_read, output)
    SELECT toFixedString(toString(number), 16), '2026-11-07 05:30:00', 'antigravity.transcript',
        'ok', toFixedString('turn', 16), 'gemini-test', 2, if(number < 2, 0, NULL), 3 FROM numbers(3)"
coverage="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794006000 1794092400 1793487600 "$here/../metrics/antigravity-calls.sql")"
grep -Fxq $'normalize\tM3 incomplete planner calls\tantigravity.transcript\t1\t3\t24h' <<<"$coverage" \
    || fail "Antigravity call coverage did not distinguish unknown from zero: $coverage"
# The complete CLI turn total cannot repair missing fields on individual OTLP calls.
# A failed request need not have usage. A successful all-zero request does.
ch "INSERT INTO $database.core_llm_call (tenant_id, event_id, ts, stream, session_id, turn_id, status, requested_model, input_uncached, cache_read, output)
    SELECT if(number = 2, toUUID('00000000-0000-0000-0000-000000000001'), tenant_id),
        toFixedString(concat('gb-', toString(number)), 16), '2026-11-07 06:00:00', 'grok-build.otel',
        session_id, if(number = 1, NULL, event_id),
        if(number = 7, 'error', 'ok'), multiIf(number = 2, NULL, number = 3, '', 'test-model'),
        if(number IN (4, 7), NULL, 0), if(number = 5, NULL, 0), if(number = 6, NULL, 0)
    FROM $database.core_turn CROSS JOIN numbers(8) AS calls WHERE stream = 'grok-build.updates'"
# An unreported total is not a partial one. The SDK and CLI must grade independently.
ch "INSERT INTO $database.core_turn_end (event_id, ts, stream, status, attributes)
    SELECT toFixedString(toString(number), 16), '2026-11-07 06:00:00', 'grok-build.updates', 'ok',
        multiIf(number = 0, map(), number = 1, map('grok-build.input_tokens','0'),
            number = 2, map('grok-build.input_tokens','4','grok-build.output_tokens','2','grok-build.usage_is_incomplete','true'),
            map('grok-build.input_tokens','0','grok-build.output_tokens','0')) FROM numbers(4)"
usage="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794006000 1794092400 1793487600 "$here/../metrics/grok-build-usage.sql" "$here/../metrics/c3-session-logs.sql")"
grep -Fxq $'capture\tC3 sessions with a log\tgrok-build.updates\t2\t3\t7d' <<<"$usage" \
    || fail "a Grok Build update reached another tenant or one session counted twice: $usage"
grep -Fxq $'normalize\tM3 incomplete model calls\tgrok-build.otel events\t6\t7\t2026-11-07T06' <<<"$usage" \
    || fail "Grok Build call coverage confused missing fields and measured zeros: $usage"
grep -Fxq $'normalize\tM3 incomplete turn usage\tgrok-build.updates\t2\t4\t24h' <<<"$usage" \
    || fail "Grok Build turn coverage confused absent and partial totals: $usage"

# Both sessions have an SDK run, but only one has no CLI updates in any tenant.
ch "INSERT INTO $database.core_session (tenant_id, event_id, ts, stream, harness)
    SELECT toUUID(tenant), toFixedString(session, 16), '2026-11-07 05:32:00', source, 'grok-build'
    FROM values('tenant String, session String, source String',
        ('00000000-0000-0000-0000-000000000000', 'sdk', 'grok-build.sdk'),
        ('00000000-0000-0000-0000-000000000000', 'both', 'grok-build.sdk'),
        ('00000000-0000-0000-0000-000000000001', 'both', 'grok-build.updates'))"
ch "INSERT INTO $database.core_turn_end (tenant_id, session_id, ts, stream)
    SELECT tenant_id, event_id, ts, stream FROM $database.core_session WHERE stream = 'grok-build.sdk'"
DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794006000 1794092400 1793487600 "$here/../grok-build-sdk-sessions.sql" > "$scratch/sdk-ids"
folders="$(jq -r --argjson log_streams '{"grok-build":"grok-build.updates"}' --rawfile sdk_sessions "$scratch/sdk-ids" --rawfile temporary_without_hooks /dev/null --rawfile quota_boundary_sessions /dev/null \
    -f "$here/../session-facts.jq" <<< '[
    {"harness":"grok-build","id":"73646b00000000000000000000000000","cwd":null},
    {"harness":"grok-build","id":"626f7468000000000000000000000000","cwd":null},
    {"harness":"grok-build","id":"cli","cwd":"/work"}]' | grep 'with a folder')"
diff <(printf 'derived\tM6 sessions with a folder\tgrok-build.%s\t%d\t%d\t7d\n' sdk 0 1 updates 1 2) \
    <(printf '%s\n' "$folders") || fail "SDK-only runs must leave CLI folder coverage without hiding ambiguous ids"

# SDK runs have no initiator. A shared id must still expose a missing CLI initiator.
mkdir "$scratch/starters"
printf '200 0.010\n' > "$scratch/starters/sessions-person"
jq -nc '{items:[("73646b00000000000000000000000000","626f7468000000000000000000000000") as $id |
    {session:{harness:"grok-build",id:$id,is_background:false,llm_call_count:0}}]}' >> "$scratch/starters/sessions-person"
printf '200 0.010\n{"items":[{"detail":{"kind":"turn"}},{"detail":{"kind":"turn"}}]}\n' \
    > "$scratch/starters/timeline-73646b00000000000000000000000000"
printf '200 0.010\n{"items":[{"detail":{"kind":"turn"}}]}\n' > "$scratch/starters/timeline-626f7468000000000000000000000000"
STUB_FIXTURES="$scratch/starters" CLAUDE_CONFIG_DIR="$scratch/claude" CODEX_HOME="$scratch/codex" run_scorecard "$1" > "$scratch/starters-report"
grep -Eq 'P1 turn started by missing +1 +1 .*excluded 2 SDK' "$scratch/starters-report" \
    || fail "the SDK run counted as a missing initiator or the ambiguous turn escaped grading"

# An SDK run may end after the cutoff.
ch "INSERT INTO $database.core_session (event_id, ts, stream, harness)
    SELECT toFixedString(id, 16), '2026-11-07 22:59:59', 'grok-build.sdk', 'grok-build'
    FROM (SELECT arrayJoin(['crossing', 'mixed']) AS id)"
ch "INSERT INTO $database.core_turn_end (session_id, ts, stream)
    SELECT toFixedString(id, 16), '2026-11-07 23:01:00', 'grok-build.sdk'
    FROM (SELECT arrayJoin(['crossing', 'mixed']) AS id)"
ch "INSERT INTO $database.core_turn (session_id, ts, stream)
    SELECT toFixedString('mixed', 16), '2026-11-07 23:02:00', 'grok-build.updates'"
# Partial CLI updates and other current owners prevent an SDK exemption.
ch "INSERT INTO $database.core_session (event_id, ts, stream, harness)
    SELECT toFixedString(id, 16), '2026-11-07 22:59:59', 'grok-build.sdk', 'grok-build'
    FROM (SELECT arrayJoin(['partial', 'shared', 'tool']) AS id)"
ch "INSERT INTO $database.core_message (session_id, ts, stream)
    SELECT toFixedString('partial', 16), '2026-11-07 23:02:00', 'grok-build.updates'"
ch "INSERT INTO $database.core_pipeline_range (session_id, ts, stream, mapped_count)
    SELECT toFixedString('tool', 16), '2026-11-07 23:03:00', 'grok-build.updates', 1"
ch "INSERT INTO $database.core_session_fact (tenant_id, session_id, harness, start)
    SELECT toUUID('00000000-0000-0000-0000-000000000001'), toFixedString('shared', 16), 'grok-build', '2026-11-07 22:59:59'"
ch "INSERT INTO $database.core_session_fact (tenant_id, session_id, harness, start, generation, is_deleted)
    SELECT toUUID('00000000-0000-0000-0000-000000000001'), toFixedString('crossing', 16), 'grok-build',
        '2026-11-07 22:59:59', number + 1, number FROM numbers(2)"
# A missing toolCallId or prompt_id prevents normalization but leaves the session id intact.
ch "INSERT INTO $database.core_session (event_id, ts, stream, harness)
    SELECT substring(SHA256(concat('session', char(31), 'grok-build', char(31), native)), 1, 16),
        '2026-11-07 22:59:59', 'grok-build.sdk', 'grok-build'
    FROM (SELECT arrayJoin(['raw-only', 'extension-only']) AS native)"
ch "INSERT INTO $database.raw_otel_logs (Timestamp, Body, ResourceAttributes)
    SELECT '2026-11-07 23:04:00',
        '{\"method\":\"session/update\",\"params\":{\"sessionId\":\"raw-only\",\"update\":{\"sessionUpdate\":\"tool_call\"}}}',
        map('scry.stream', 'grok-build.updates')"
ch "INSERT INTO $database.raw_otel_logs (Timestamp, Body, ResourceAttributes)
    SELECT '2026-11-07 23:05:00',
        '{\"method\":\"_x.ai/session/update\",\"timestamp\":1794092700,\"params\":{\"sessionId\":\"extension-only\",\"update\":{\"sessionUpdate\":\"turn_completed\",\"stop_reason\":\"end_turn\"}}}',
        map('scry.stream', 'grok-build.updates')"
sdk_only="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794006000 1794092400 1793487600 "$here/../grok-build-sdk-sessions.sql")"
[[ "$sdk_only" == $'63726f7373696e670000000000000000\n73646b00000000000000000000000000' ]] \
    || fail "SDK coverage lost a crossing run or hid a CLI turn: $sdk_only"

# The earlier fixtures include a parent-only call and a facet-only call. Both outrank a
# later copy, but neither owns another tenant's copy. Sibling observations count once.
ch "INSERT INTO $database.core_message (tenant_id, event_id, ts, stream, session_id, attributes)
    SELECT toUUID(tenant), toFixedString(child, 16), '2026-11-18 00:00:00', 'claude-code.transcript',
        toFixedString(child, 16), map('claude-code.fork_usage',
            toJSONString(map('call_id', lower(hex(toFixedString(request, 16))), 'output', if(child = 'partial', 'unknown', '5'))))
    FROM values('tenant String, child String, request String',
        ('00000000-0000-0000-0000-000000000000', 'first', 'a-call-1'),
        ('00000000-0000-0000-0000-000000000000', 'second', 'a-facet-1'),
        ('00000000-0000-0000-0000-000000000001', 'third', 'a-call-1'),
        ('00000000-0000-0000-0000-000000000001', 'fourth', 'a-call-1'),
        ('00000000-0000-0000-0000-000000000001', 'partial', 'a-call-1'))"
forks="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1794960000 1795046400 1794441600 "$here/../claude-fork-usage.sql")"
call_id=612d63616c6c2d310000000000000000
[[ "$(cut -f1,2 <<<"$forks")" == $'00000000-0000-0000-0000-000000000001\t'"$call_id" ]] \
    || fail "fork evidence duplicated a request or matched another tenant's usage"
observations="['{\"call_id\":\"$call_id\",\"output\":\"5\"}','{\"call_id\":\"$call_id\",\"output\":\"unknown\"}']"
[[ "$(cut -f3 <<<"$forks")" == "$observations" ]] || fail "fork evidence lost or repeated a sibling observation"

# A facet has aggregate usage only. The copies can still explain which models billed it.
facet_id=612d66616365742d3100000000000000
iterations='[{"model":"first","tokens":{"output":3}},{"model":"fallback","tokens":{"output":2}}]'
copy='{"call_id":"'"$facet_id"'","iterations":'"$iterations"'}'
ch "INSERT INTO $database.core_message (event_id, ts, stream, session_id, attributes)
    SELECT toFixedString(child, 16), '2026-11-19 00:00:00', 'claude-code.transcript',
        toFixedString(child, 16), map('claude-code.fork_usage', '$copy')
    FROM (SELECT arrayJoin(['one', 'two']) AS child)"
fork_breakdown() {
    DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
        "$here/../query.sh" 1795046400 1795132800 1794528000 "$here/../claude-fork-usage.sql"
}
breakdown="$(fork_breakdown "$1")"
[[ "$(cut -f2,3 <<<"$breakdown")" == "$facet_id"$'\t'"['$copy']" ]] || fail "aggregate usage hid the copied model breakdown"
[[ "$(cut -f4 <<<"$breakdown")" == missing_iterations && "$(cut -f4 <<<"$forks")" == missing_call ]] \
    || fail "a missing breakdown was indistinguishable from a missing call"

# Position one belongs to another session. Duplicate zero and out-of-range two cannot fill it.
ch "INSERT INTO $database.core_claude_code_llm_call_iteration (session_id, parent_event_id, iteration)
    SELECT if(n = 1, toFixedString('other', 16), session_id), event_id, n
    FROM $database.core_llm_call_otel ARRAY JOIN [0, 0, 1, 2] AS n WHERE event_id = toFixedString('a-facet-1', 16)"
partial="$(fork_breakdown "$1")"
[[ "$partial" == "$breakdown" ]] || fail "unrelated iterations hid a partial breakdown"
ch "INSERT INTO $database.core_claude_code_llm_call_iteration (session_id, parent_event_id, iteration)
    SELECT session_id, event_id, 1 FROM $database.core_llm_call_otel WHERE event_id = toFixedString('a-facet-1', 16)"
complete="$(fork_breakdown "$1")"
[[ -z "$complete" ]] || fail "a complete breakdown still appeared missing"

# A streaming transcript takes precedence over a facet. Only a recorded final count
# on the owning call or its end closes the gap, including a measured zero.
ch "INSERT INTO $database.core_llm_call (event_id, stream, output)
    SELECT toFixedString(request, 16), 'claude-code.transcript', output
    FROM values('request String, output Nullable(UInt64)',
        ('open', NULL), ('streaming', NULL), ('both', NULL), ('zero', 0), ('ended', NULL), ('partial', NULL))"
ch "INSERT INTO $database.core_llm_call_otel (event_id, stream, check_output)
    SELECT toFixedString(request, 16), 'claude-code.otel', output
    FROM values('request String, output Nullable(UInt64)', ('streaming', 5), ('facet', 5), ('unknown', NULL))"
ch "INSERT INTO $database.core_claude_code_llm_call_end (tenant_id, event_id, output)
    SELECT toUUID(tenant), toFixedString(request, 16), output
    FROM values('tenant String, request String, output Nullable(UInt64)',
        ('00000000-0000-0000-0000-000000000000', 'ended', 0),
        ('00000000-0000-0000-0000-000000000000', 'streaming', NULL),
        ('00000000-0000-0000-0000-000000000001', 'streaming', 5))"
ch "INSERT INTO $database.core_message (event_id, ts, stream, attributes)
    SELECT toFixedString(request, 16), '2026-11-19 01:00:00', 'claude-code.transcript',
        map('claude-code.fork_usage', concat('{\"call_id\":\"', lower(hex(toFixedString(request, 16))),
            '\",\"tokens\":{\"output\":', output, '},\"iterations\":', if(request = 'both', '$iterations', 'null'), '}'))
    FROM values('request String, output String', ('open', '5'), ('streaming', '5'), ('both', '5'), ('zero', '5'),
        ('ended', '5'), ('partial', 'null'), ('facet', '5'), ('unknown', '0'))"
output_gaps="$(fork_breakdown "$1" | cut -f2,4 | python3 -c 'import sys
for line in sys.stdin:
    request, gap = line.split()
    print(bytes.fromhex(request).rstrip(b"\0").decode(), gap)')"
diff <(printf '%s\n' 'both missing_output_and_iterations' 'open missing_output' 'streaming missing_output' 'unknown missing_output') \
    <(printf '%s\n' "$output_gaps") \
    || fail "a fork lost its final output or borrowed it from the wrong record"

# The API step id alone cannot distinguish tenants.
boundaries="$(fetch_quota_boundaries "$1")"
grep -Fxq "$reset" <<<"$boundaries" || fail "the first tenant lost its eligible reset call"
second_tenant="toUUID('00000000-0000-0000-0000-000000000001')"
ch "INSERT INTO $database.core_llm_call_line (tenant_id, llm_call_id)
    SELECT $second_tenant, unhex(repeat('3', 32))"
boundaries="$(fetch_quota_boundaries "$1")"
[[ -z "$boundaries" ]] || fail "a tenantless timeline id received a billing exemption on a multi-tenant store"

# Both tenants publish the same eligible call with matching reset evidence.
ch "INSERT INTO $database.core_llm_call_line SELECT * REPLACE ($second_tenant AS tenant_id)
    FROM $database.core_llm_call_line WHERE llm_call_id = unhex(repeat('1', 32))"
ch "INSERT INTO $database.core_link SELECT DISTINCT * REPLACE ($second_tenant AS tenant_id)
    FROM $database.core_link WHERE linker = 'core.call_lines' AND unit = toFixedString('reset', 16)"
ch "INSERT INTO $database.core_quota_sample SELECT * REPLACE ($second_tenant AS tenant_id)
    FROM $database.core_quota_sample WHERE account = '1'"
boundaries="$(fetch_quota_boundaries "$1")"
[[ -z "$boundaries" ]] || fail "two tenants qualified for the same timeline id"

ch_file < "$here/sampling.sql"
sampling="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1796601600 1796688000 1796083200 "$here/../metrics/unlinked-rows.sql" | sort)"
diff <(printf '%s\n' \
    $'link\tunlinked span_of\tcodex.otel spans\t0\t0\t2026-12-01T00' \
    $'link\tunlinked span_of\tcodex.otel spans\t11\t100\t2026-12-07T23' \
    $'link\tunlinked span_of\tcodex.otel spans\t11\t100\t7d' \
    $'unavailable\tunlinked span_of\tcodex.otel spans\t2\t102\t7d') <(printf '%s\n' "$sampling") \
    || fail "only missing sampling evidence should leave the span grade"
grades="$(DATA_HEALTH_ROWS=<(printf '%s\n' "$sampling") DATA_HEALTH_HISTORY="$scratch/sampling.md" "$here/../run.sh")"
grep -Eq 'red +link +codex.otel spans +unlinked span_of +11 +100 .*hours: 1 red.*sampling usage unavailable for 2 of 102 spans' <<<"$grades" \
    || fail "missing usage was not reported alongside the graded population"

cycles="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1797206400 1797292800 1796688000 "$here/../metrics/unlinked-rows.sql" | sort)"
diff <(printf '%s\n' \
    $'link\tunlinked span_of\tcodex.otel spans\t4\t4\t2026-12-08T00' \
    $'link\tunlinked span_of\tcodex.otel spans\t4\t4\t7d') <(printf '%s\n' "$cycles") \
    || fail "cyclic sampling traces must stay in the grade"

# Cluster large payloads in one read. Expanding each body four times exceeds the query budget.
ch "INSERT INTO $database.raw_otel_logs (Timestamp, Body, LogAttributes, ResourceAttributes)
    SELECT '2026-12-13 12:00:00',
        concat('{\"hook_event_name\":\"preToolUse\",\"session_id\":\"s\",\"cursor_version\":\"1.0.0\",',
            '\"conversation_id\":\"c\",\"generation_id\":\"', if(number = 0, '', 'g'), '\",\"workspace_roots\":[\"/work\"],',
            '\"tool_input\":\"', repeat('x', if(number < 48, 524288, 0)), '\",\"transcript_path\":\"/logs/', toString(number), '.jsonl\"}'),
        map('scry.hook_id', if(number > 0 AND number % 1024 = 0, '', toString(number))), map('scry.stream', 'claude-code.hook')
    FROM numbers(8192)"
wide_hooks="$(DATA_HEALTH_SECRETS="$1" DATA_HEALTH_CLICKHOUSE_URL="$clickhouse_url" DATA_HEALTH_DATABASE="$database" \
    "$here/../query.sh" 1797120000 1797206400 1796601600 "$here/../metrics/c2-logs-named.sql")"
grep -Fxq $'capture\tC2 logs reach raw\tclaude-code.transcript\t0\t8\t24h' <<<"$wide_hooks" \
    || fail "wide hook bodies changed transcript coverage"

echo "data-health: all checks passed"
