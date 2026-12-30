#!/usr/bin/env bash
# The data-health scorecard: reads every metric of the install, grades each cell (a stream at a
# stage, coloured by the worst of its metrics) green, yellow, red, grey, accepted, not graded or not
# used, prints one line per cell with its metrics' readings under it and the summary, and appends
# one history row per cell. It files nothing: whoever runs it looks into its red cells. Usage: run.sh.
#
# The window is the 24 whole hours ending one whole hour before the run; C1, C3, K2 and the metrics
# of the link, derived, API read and page stages read the 7 days ending there. Every metric is read before anything is written, and a
# failed read fails the run. Every read times out, so a hung one can't stall the run: a page read
# Q1 times after 30 s, which counts as an error, any other API read after 60 s. ClickHouse is read
# through query.sh, which names its settings and timeout. The API is read with GET only;
# `GET /api/v0/harnesses`, read once for which streams are set up, runs each harness binary's
# `--version`, as the Pipeline page does on every load. DATA_HEALTH_SECRETS names the install's
# secrets.env, for the readers' passwords and the sign-in key; DATA_HEALTH_API_URL defaults to the install's. The tests set DATA_HEALTH_NOW to
# the run's time in Unix seconds, DATA_HEALTH_ROWS to a file of metric, use and setup rows to grade in
# place of reading, DATA_HEALTH_EXPECTED to the cells those rows should read (expected.tsv by default),
# and DATA_HEALTH_ACCEPTED to the accepted metrics (accepted.tsv by default). DATA_HEALTH_HISTORY
# names the file to append to, data-health-history.md beside secrets.env by default.
set -Eeuo pipefail
shopt -s inherit_errexit nullglob
trap 'echo "run.sh: line $LINENO failed" >&2' ERR

here="$(cd "$(dirname "$0")" && pwd)"
api="${DATA_HEALTH_API_URL:-http://127.0.0.1:4320}"
history="${DATA_HEALTH_HISTORY:-$(dirname "$DATA_HEALTH_SECRETS")/data-health-history.md}"
[ -d "$(dirname "$history")" ] || { echo "no folder for the history file $history" >&2; exit 1; }
# The scorecard delay separates the reporting cutoff from the last whole hour of evidence.
scorecard_delay_seconds="$(<"$here/scorecard-delay-seconds.txt")"
now="${DATA_HEALTH_NOW:-$(date +%s)}"; end="$(( now / 3600 * 3600 - scorecard_delay_seconds ))"; start="$(( end - 86400 ))"; week_start="$(( end - 7 * 86400 ))"
iso() { date -u -d "@$1" +%Y-%m-%dT%H:%M:%SZ; }
scratch="$(mktemp -d)"; trap 'rm -rf "$scratch"' EXIT

# One GET of the server's API, with the install's sign-in key from a file, since any account can
# read a process's arguments.
read_api() {
    curl -sSG -H @<(printf 'Authorization: Bearer %s' "$(sed -n 's/^SCRY_SIGN_IN_KEY=//p' "$DATA_HEALTH_SECRETS")") "$@"
}

# One pass over the session logs supplies both use and M1 capture.
read_session_logs() {
    "$here/query.sh" "$start" "$end" "$week_start" "$here/held-offsets.sql" > "$scratch/offsets"
    timeout 5m python3 "$here/session-logs.py" "$week_start" "$start" "$end" "$now" < "$scratch/offsets"
}

# Setup: each stream of setup.tsv whose settings aren't all on, from the install's detection,
# with the settings that are off. A harness detection reports no settings for, as a Codex it
# doesn't find on the service's PATH, is left to its session logs. A setting detection doesn't
# report for a harness it reports settings for fails the run, since setup.tsv has gone stale.
read_setup() {
    local harnesses
    harnesses="$(read_api --fail-with-body --max-time 60 "$api/api/v0/harnesses")"
    # One program over every line, so an error on any of them fails jq, not only on the last.
    jq -Rnr --argjson harnesses "$harnesses" 'inputs | select(startswith("#") | not) | split("\t") as [$stream, $settings]
        | ($stream | split(".")[0]) as $harness
        | (first($harnesses.harnesses[] | select(.harness == $harness)) // {}) as $status
        | select($status.settings // [] | length > 0)
        | [$settings | split(",")[] | . as $setting | first($status.settings[] | select(.key == $setting))
            // error("setup.tsv: detection reports no setting \($setting) of \($harness)") | select(.is_on | not) | .key] as $off
        | select($off != [])
        | ["setup", "not set up: \($off | join(", ")) off", $stream, 0, 1, "24h"] | @tsv' "$here/setup.tsv"
}

# K2: the stored fields that no inventory declares.
undeclared_field_rows() {
    "$here/query.sh" "$start" "$end" "$week_start" "$here/extra-field-paths.sql" \
        | awk -F'\t' -f "$here/undeclared-fields.awk" "$here/declared-fields.tsv" -
}

# Drops: the records the agent dropped or holds and the collector failed to export, from the
# registry's metrics over the window, given the metric rows. A reporter sends a count only once it
# is non-zero, so an empty series means none only while the reporter is alive: each count is over
# its reporter's 10-minute buckets with a point (reporters.sql), and a dead reporter's reads red.
read_drops() {
    local drop_metric metric reporter label total live_buckets
    for drop_metric in agent_dropped_records:scry.agent:"dropped records" agent_held_records:scry.agent:"held records" collector_export_failures:scry.collector:"export failures"; do
        IFS=: read -r metric reporter label <<<"$drop_metric"
        total="$(read_api --fail-with-body --max-time 60 "$api/api/v0/metrics/pipeline.$metric" --data-urlencode "from=$(iso "$start")" --data-urlencode "to=$(iso "$end")" \
            | jq '[.series[].points[].values[0] // 0] | add // 0')"
        live_buckets="$(awk -F'\t' -v reporter="$reporter" '$2 == "reporter alive" && $3 == reporter && $6 == "24h" { print $4 }' <<<"$1")"
        printf 'capture\t%s\t%s\t%s\t%s\t24h\n' "$label" "$reporter" "$total" "${live_buckets:-0}"
    done
}

# M6, Q1 and P1 read the sessions list over 7 days, person-started and Background runs apart,
# keeping those idle six minutes or more (`RUNNING_IDLE_MS`), one JSON line each.
read_sessions() {
    local page token="" origin
    for origin in person background; do
        while :; do
            page="$(read_api --fail-with-body --max-time 60 "$api/api/v0/sessions" --data-urlencode "from=$(iso "$week_start")" --data-urlencode "to=$(iso "$end")" \
                --data-urlencode "origin=$origin" --data-urlencode limit=200 ${token:+--data-urlencode "page_token=$token"})"
            jq -c --argjson now "$now" '.items[].session
                | select(.last_activity_at == null or $now - (.last_activity_at | sub("\\.[0-9]+"; "") | fromdateiso8601) >= 360)' <<<"$page" >> "$scratch/sessions"
            token="$(jq -r '.next_page_token // empty' <<<"$page")"
            [ -n "$token" ] || break
        done
    done
}

# M6: each population's sessions with each fact, graded on its harness's session log stream
# (session-log-streams.tsv), since a session's facts derive from it. An API-key session's billing
# entity is its harness install, which the API serves apart from its accounts.
session_fact_rows() {
    local log_streams
    log_streams="$(jq -Rn '[inputs | select(startswith("#") | not) | split("\t") | {(.[0]): .[1]}] | add' "$here/session-log-streams.tsv")"
    "$here/query.sh" "$start" "$end" "$week_start" "$here/session-sources.sql" > "$scratch/sources"
    awk '$1 == "sdk" { print $2 }' "$scratch/sources" > "$scratch/sdk-sessions"
    awk '$1 == "temporary_without_hooks" { print $2 }' "$scratch/sources" > "$scratch/temporary-without-hooks"
    # The Claude Code calls whose billing an accepted quota boundary leaves unknown, which P1 reads
    # too, and the sessions with no other unknown call.
    "$here/query.sh" "$start" "$end" "$week_start" "$here/claude-quota-boundaries.sql" > "$scratch/boundaries"
    awk '{ accepted[$3]++; unknown[$3] = $4 } END { for (id in accepted) if (accepted[id] == unknown[id]) print id }' "$scratch/boundaries" > "$scratch/quota-boundary-sessions"
    jq -sr --argjson log_streams "$log_streams" --rawfile sdk_sessions "$scratch/sdk-sessions" \
        --rawfile temporary_without_hooks "$scratch/temporary-without-hooks" \
        --rawfile quota_boundary_sessions "$scratch/quota-boundary-sessions" \
        -f "$here/session-facts.jq" "$scratch/sessions"
}

# Q1: times the first screen of 34 idle sessions per harness (header, first page of timeline and
# messages: 102 reads, enough to grade) and 100 reads of the Usage figures. The p95 is of the
# answered reads, so failed ones never make it fast, and an endpoint with no answer is red however
# few reads it had; the endpoints are counted over the reads made, which the floor of a count is
# in. P1 keeps every turn for rollout detection, even on a page spanning the window.
time_page_reads() {
    local harness id endpoint code ms read_class
    jq -r '[.harness, .id] | @tsv' "$scratch/sessions" | awk -F'\t' '++taken[$1] <= 34' > "$scratch/sample"
    while IFS=$'\t' read -r harness id; do
        for endpoint in "" /timeline /messages; do
            read -r code ms < <(read_api --max-time 30 -o "$scratch/body" -w '%{http_code} %{time_total}\n' "$api/api/v0/sessions/$id$endpoint" ${endpoint:+--data-urlencode limit=1000})
            printf '%s\t%s\t%s\t%s\n' "$harness" "${endpoint:-/header}" "$code" "$ms" >> "$scratch/session-reads"
            if [ "$endpoint" = /timeline ] && [ "$code" = 200 ]; then
                # Sessions can span the window. A call without a recorded end keeps its
                # event time in start. Without either timestamp, keep the missing evidence.
                jq -c --arg harness "$harness" --arg id "$id" --argjson start "$week_start" --argjson end "$end" '
                    def in_window:
                        (.end // .start) as $at
                        # The API returns UTC and both bounds fall on whole seconds.
                        | $at == null or ($at | .[:19] + "Z" | fromdateiso8601 | . >= $start and . < $end);
                    {harness: $harness, id: $id, steps: [.items[] | select(.detail.kind != "llm_call" or in_window)]}
                ' "$scratch/body" >> "$scratch/timelines"
            fi
        done
    done < "$scratch/sample"
    for _ in $(seq 100); do
        read -r code ms < <(read_api --max-time 30 -o /dev/null -w '%{http_code} %{time_total}\n' "$api/api/v0/usage/figures" --data-urlencode "from=$(iso "$week_start")" --data-urlencode "to=$(iso "$end")" --data-urlencode bucket=4h)
        printf 'all\t/usage/figures\t%s\t%s\n' "$code" "$ms" >> "$scratch/usage-reads"
    done
    for read_class in session usage; do
        [ -s "$scratch/$read_class-reads" ] || continue
        sort -t$'\t' -k1,1 -k4,4g "$scratch/$read_class-reads" | awk -F'\t' -v read_class="$read_class" '
            { reads[$1]++; endpoint_reads[$1, $2]++ }
            $3 ~ /^2/ { answered[$1]++; endpoint_answered[$1, $2]++; ms[$1, answered[$1]] = $4 * 1000 }
            END {
                for (key in endpoint_reads) { split(key, part, SUBSEP); failing[part[1]] += !(key in endpoint_answered) }
                for (h in reads) {
                    printf "api read\tQ1 %s read errors\t%s\t%d\t%d\t7d\n", read_class, h, reads[h] - answered[h], reads[h]
                    printf "api read\tQ1 %s read p95 ms\t%s\t%d\t%d\t7d\n", read_class, h, ms[h, rank(answered[h])], answered[h]
                    printf "api read\tQ1 %s endpoints always failing\t%s\t%d\t%d\t7d\n", read_class, h, failing[h], reads[h] } }
            function rank(n,    r) { r = int(n * 0.95); return r < n * 0.95 ? r + 1 : r }'
    done
}

# P1: each placeholder of the timelines Q1 read, over the steps it applies to.
placeholder_rows() {
    local no_outcome
    [ -s "$scratch/timelines" ] || return 0
    no_outcome="$(jq -Rn '[inputs | select(startswith("#") | not)]' "$here/codex-no-outcome-tools.txt")"
    # A Codex timeline with no turn is an OTel-only conversation: only its rollout writes turns.
    jq -sr --argjson no_outcome "$no_outcome" --rawfile boundaries "$scratch/boundaries" --rawfile sdk_sessions "$scratch/sdk-sessions" '
        INDEX($sdk_sessions | split("\n")[] | select(length > 0); .) as $sdk
        | ($boundaries | split("\n") | map(select(length > 0) | split("\t") | {key: .[0], value: .[1]}) | from_entries) as $boundary
        | group_by(.harness)[] | .[0].harness as $harness
        | [.[] | any(.steps[]; .detail.kind == "turn") as $has_turn
            | ($harness == "grok-build" and $sdk[.id] != null) as $is_sdk
            | .steps[] | . + {has_turn: $has_turn, is_sdk: $is_sdk}] as $steps
        | def share($name; applies; missing): ($steps | map(select(applies))) as $items
            | ["page", "P1 " + $name, $harness, ($items | map(select(missing)) | length), ($items | length), "7d"] | @tsv;
        def quota_boundary:
            if $harness == "claude-code" and .detail.unpriced_line_count == 0 and .detail.cost_estimated_nano_usd.unknown > 0
            then $boundary[.id // ""] else null end;
        # agy records tool completion but no turn end (M4, grey.tsv).
        share("step no end"; (.detail.kind | IN("llm_call", "wait") | not)
            and ($harness != "antigravity" or .detail.kind != "turn"); .status == "unknown" and .end == null),
        share("call no end"; .detail.kind == "llm_call"; .status == "unknown" and .end == null),
        share("wait no end"; .detail.kind == "wait"; .status == "unknown" and .end == null),
        share("outcome not recorded"; .end != null and ($harness != "codex" or .status != "unknown"
            or .detail.tool_kind == "mcp" or (.detail.name | IN($no_outcome[]) | not)); .status == "unknown"),
        # A Codex call with no rollout has no rate-limit snapshot to bill by, an accepted limit, so it
        # counts apart, in accepted.tsv.
        share("call billing unknown"; .detail.kind == "llm_call" and ($harness != "codex" or .has_turn) and quota_boundary == null;
            .detail.cost_estimated_nano_usd.unknown > 0),
        if $harness == "claude-code" then
            share("call billing unknown before a reset"; .detail.kind == "llm_call"; quota_boundary == "reset"),
            share("call billing unknown at quota exhaustion"; .detail.kind == "llm_call"; quota_boundary == "limit")
        else empty end,
        if $harness == "codex" then share("call billing unknown without a rollout"; .detail.kind == "llm_call" and (.has_turn | not);
            .detail.cost_estimated_nano_usd.unknown > 0) else empty end,
        # Billing totals exclude unpriced lines. Check coverage separately, including side calls.
        share("call partly or fully unpriced"; .detail.kind == "llm_call"
            and (.detail.served_model // .detail.requested_model // "") != ""
            and any(.detail.tokens[]?; . > 0); .detail.unpriced_line_count > 0),
        share("call untimed"; .detail.kind == "llm_call"; .detail.ttft_ms == null),
        # Codex decides only the commands and patches its orchestrator runs, and an MCP call only when its
        # approval is required, so its other calls have no decision.
        share("tool call permission missing"; .detail.kind == "tool_call"
            and ($harness != "codex" or (.detail.tool_kind != "mcp" and (.detail.name | IN("exec_command", "apply_patch"))));
            .detail.permission_decision == null),
        # A Codex image view records only its path, never an MCP tool of the same name. A
        # model-level `view_image` call is left out too, since the timeline cannot tell it from an inner
        # one, which hides no miss: its output always gives its size.
        share("tool call result size missing"; .detail.kind == "tool_call" and .end != null
            and ($harness != "codex" or .detail.tool_kind == "mcp" or .detail.name != "view_image");
            .detail.result_size_bytes == null),
        # A cancelled Claude Code run with no command is the cancellation of its whole event, which names none.
        share("hook run command missing"; .detail.kind == "hook_run"
            and ($harness != "claude-code" or .status != "cancelled" or .detail.command != null); .detail.command == null),
        # SDK run records identify the turn but carry no initiator.
        ($steps | map(select(.detail.kind == "turn" and .is_sdk)) | length | select(. > 0)
         | ["excluded", "P1 turn started by missing", $harness, ., (if . == 1 then "SDK turn without an initiator field" else "SDK turns without an initiator field" end), "page"] | @tsv),
        share("turn started by missing"; .detail.kind == "turn" and (.is_sdk | not); .detail.started_by == null)' "$scratch/timelines"
}

# Read every metric, then grade the rows: each cell, then each of its metrics.
if [ -n "${DATA_HEALTH_ROWS-}" ]; then
    rows="$(cat "$DATA_HEALTH_ROWS")"
else
    metric_rows="$("$here/query.sh" "$start" "$end" "$week_start" "$here"/metrics/*.sql)"
    rows="$(printf '%s\n' "$metric_rows"; undeclared_field_rows; read_session_logs; read_setup; read_drops "$metric_rows"; read_sessions; session_fact_rows; time_page_reads; placeholder_rows)"
fi
# Sorted bytewise, so the report's order is the same in every locale.
scorecard="$(awk -v day_start="$(date -u -d "@$start" +%Y-%m-%dT%H)" -f "$here/grade.awk" "$here/thresholds.tsv" "$here/grey.tsv" "${DATA_HEALTH_ACCEPTED:-$here/accepted.tsv}" "${DATA_HEALTH_EXPECTED:-$here/expected.tsv}" "$here/fact-streams.tsv" <(printf '%s\n' "$rows") | LC_ALL=C sort -t$'\t' -k1,1n -k3,3 -k4,4 -k5,5 | cut -f2-)"

# The cells, each with its metrics' readings under it, the summary and the reds.
printf '%-10s %-10s %-26s %-38s %12s %12s %8s %s\n' colour stage stream metric numerator denominator percent window
awk -F'\t' '{ note = $10 == "" ? "" : "  (" $10 ")" }
    $3 == "cell" { printf "%-10s %-10s %-26s %-38s %12s %12s %8s %s%s\n", $5, $1, $2, $4, $6, $7, $8, $9, note }
    $3 == "metric" { printf "    %-10s %-75s %12s %12s %8s %s%s\n", $5, $4, $6, $7, $8, $9, note }' <<<"$scorecard"
awk -F'\t' '$3 == "cell" { count[$5]++ } END {
    graded = count["red"] + count["yellow"] + count["green"]
    printf "\n%d red · %d yellow · %d green of %d graded (%d%% green); %d grey, %d accepted, %d not graded, %d not used\n",
        count["red"], count["yellow"], count["green"], graded, graded ? int(100 * count["green"] / graded + 0.5) : 0, count["grey"], count["accepted"], count["not graded"], count["not used"] }' <<<"$scorecard"
awk -F'\t' '$3 == "cell" && $5 == "red" { if (!reds++) print "reds:"
    printf "  %s, %s: %s\n", $1, $2, ($4 == "-" ? $10 : $4 " " $11 ($10 == "" ? "" : "  (" $10 ")")) }' <<<"$scorecard"

# One history row per cell, with the reading of the metric that set its colour, stamped with the
# run's start, which sets its window. The rows start a table of their own, after a blank line,
# in a new history or after a table with other columns, so a column change never runs rows under
# an older header.
run="$(date -d "@$now" -Iseconds)"
header='| Run | Window start (UTC) | Stage | Stream | Colour | Metric | Numerator | Denominator | Percent | Window | Note |'
last_header=""
[ ! -e "$history" ] || last_header="$(awk 'index($0, "| Run |") == 1 { last = $0 } END { print last }' "$history")"
if [ "$last_header" != "$header" ]; then
    [ ! -s "$history" ] || echo >> "$history"
    awk -v header="$header" 'BEGIN { separator = header; gsub(/[^|]+/, "---", separator); print header; print separator }' >> "$history"
fi
# Keep simultaneous failures in the same history row so one cannot hide another.
awk -F'\t' -v run="$run" -v from="$(iso "$start")" -v week="$(iso "$week_start")" '
    $3 == "cell" {
        if (row) print row note " |"
        start = $9 == "7d" ? week : $9 == "24h" ? from : "-"
        row = sprintf("| %s | %s | %s | %s | %s | %s | %s | %s | %s | %s | ", run, start, $1, $2, $5, $4, $6, $7, $8, $9)
        metric = $4; note = $10
        next
    }
    $4 != metric && ($5 == "red" || $5 == "yellow") {
        note = note (note == "" ? "" : "; ") $5 " " $4 " " $11 " " $9 ($10 == "" ? "" : " (" $10 ")")
    }
    END { if (row) print row note " |" }' <<<"$scorecard" >> "$history"
echo "appended to $history"
