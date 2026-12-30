#!/usr/bin/env bash
# Prints the rows of each query file, tab-separated: a metric's are stage, metric, stream,
# numerator, denominator and window. Usage: query.sh <start> <end> <week_start> <file>..., the
# window and the start of the 7 days ending at its end in Unix seconds; a query names them as
# {start}, {end} and {week_start} as DateTime64(9).
# A query also names {stream_label}, the stream a row belongs to, from its `stream` and
# `raw_table` columns; {session_log_stream}, the session log stream of a row's harness
# (session-log-streams.tsv), from its `stream`; {codex_no_outcome_tools}, the quoted names in
# codex-no-outcome-tools.txt; and a row's window from its `hour` (the zero time in a grouping set's
# whole-window row), as {day_or_hour} for a metric of the window and {week_or_hour} for one of the 7
# days.
# {delayed_end} includes the scorecard delay, for late session evidence and for a metric point that
# reports the window's last minute after its end.
# Each query runs alone, read-only over GET, on two threads under a 300 MB cap, for at most 5
# minutes.
# DATA_HEALTH_SECRETS names the secrets.env holding SCRY_CLICKHOUSE_PASSWORD;
# DATA_HEALTH_CLICKHOUSE_URL and DATA_HEALTH_DATABASE default to the install's.
set -euo pipefail
shopt -s inherit_errexit

here="$(cd "$(dirname "$0")" && pwd)"
# Match raw and core timestamps. With a DateTime cutoff, ClickHouse 26.3 can prune
# index granules whose first record falls in the window's final fractional second.
start="toDateTime64($1, 9)"; end="toDateTime64($2, 9)"; week_start="toDateTime64($3, 9)"
scorecard_delay_seconds="$(<"$here/scorecard-delay-seconds.txt")"
delayed_end="($end + INTERVAL $scorecard_delay_seconds SECOND)"
session_key="(harness, native) -> CAST(substring(SHA256(concat('session', char(31), harness, char(31), native)), 1, 16) AS FixedString(16))"
url="${DATA_HEALTH_CLICKHOUSE_URL:-http://127.0.0.1:8123/}"
database="${DATA_HEALTH_DATABASE:-scry}"
password="$(sed -n 's/^SCRY_CLICKHOUSE_PASSWORD=//p' "$DATA_HEALTH_SECRETS")"
# The scheme's stream names: an OTel stream splits by signal, since each is stored apart.
stream_label="multiIf(startsWith(stream, 'scry.') OR NOT endsWith(stream, '.otel'), stream, raw_table = 'raw_otel_traces', concat(stream, ' spans'), startsWith(raw_table, 'raw_otel_metrics'), concat(stream, ' metrics'), concat(stream, ' events'))"
# A harness not listed in session-log-streams.tsv grades on its own name, as run.sh's M6 does.
session_log_stream="multiIf($(awk -F'\t' -v q="'" '!/^#/ { printf "startsWith(stream, %s%s.%s), %s%s%s, ", q, $1, q, q, $2, q }' "$here/session-log-streams.tsv")splitByChar('.', stream)[1])"
codex_no_outcome_tools="$(awk -v q="'" '!/^#/ { list = list separator q $0 q; separator = ", " } END { print list }' "$here/codex-no-outcome-tools.txt")"
day_or_hour="if(hour = toDateTime(0), '24h', formatDateTime(hour, '%Y-%m-%dT%H'))"
week_or_hour="if(hour = toDateTime(0), '7d', formatDateTime(hour, '%Y-%m-%dT%H'))"
# A line is visible only under its session's newest published header, even when that batch
# has no lines (stored_call_lines_without_person_sql).
current_call_line="(tenant_id, session_id, linker_version, generation) IN ( \
    SELECT tenant_id, unit, newest.1, newest.2 FROM ( \
        SELECT tenant_id, unit, max((linker_version, generation)) AS newest FROM core_link \
        WHERE linker = 'core.call_lines' AND kind = 'batch' GROUP BY tenant_id, unit))"

for file in "${@:4}"; do
    # Expand shared queries before substituting their time bounds.
    sql="$(sed "s/{stream_label}/$stream_label/g; s/{session_log_stream}/$session_log_stream/g; s/{codex_no_outcome_tools}/$codex_no_outcome_tools/g; s/{day_or_hour}/$day_or_hour/g; s/{week_or_hour}/$week_or_hour/g; s/{current_call_line}/$current_call_line/g" "$file" \
        | sed -e "/^-- {session_log_evidence}$/r $here/session-log-evidence.sql" \
              -e "/^-- {sdk_sessions}$/r $here/grok-build-sdk-sessions.sql" \
              -e "/^-- {source_faults}$/r $here/source-faults.sql" \
        | sed "s/{start}/$start/g; s/{end}/$end/g; s/{week_start}/$week_start/g; s/{delayed_end}/$delayed_end/g; s/{session_key}/$session_key/g")"
    # The login goes in a config on a pipe, so the password never shows in the process list.
    if ! rows="$(curl -sSG --fail-with-body --max-time 330 --config <(printf 'user = "scry:%s"\n' "$password") \
        --data-urlencode "query=$sql FORMAT TSV" \
        "$url?database=$database&readonly=2&max_threads=2&max_memory_usage=300000000&max_execution_time=300&join_use_nulls=1")"; then
        echo "$file: $rows" >&2
        exit 1
    fi
    [ -z "$rows" ] || printf '%s\n' "$rows"
done
