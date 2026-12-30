#!/usr/bin/env bash
# The install rehearsal's steps inside a sandbox, run as root: `sandbox.sh <step> [args]`.
# rehearse.sh runs one step per `docker exec` and puts its own actions (a restart, a kill)
# between them. A step that fails prints why and exits 1.
set -euo pipefail

user=rehearsal
home=/srv/rehearsal
uid="$(id -u "$user")"
lib=/usr/local/lib/scry-rehearsal
# The stand-ins' session logs, which a reboot keeps, unlike /tmp.
sessions=/var/lib/scry-rehearsal
fixtures="$home/fixtures"
# The inner Docker images and the build's target folder, kept across one run's sandboxes.
cache=/cache

fail() { echo "FAIL: $*" >&2; exit 1; }

# A login shell as the person, with the user manager's bus, as an SSH login gets.
as_user() {
    runuser -u "$user" -- env -i HOME="$home" USER="$user" LOGNAME="$user" TERM=dumb \
        PATH=/usr/local/bin:/usr/bin:/bin XDG_RUNTIME_DIR="/run/user/$uid" \
        DBUS_SESSION_BUS_ADDRESS="unix:path=/run/user/$uid/bus" bash -lc "$1"
}

# Begins a command of the person's that reads the server's API with the install's sign-in key.
read_api='. ~/.local/state/scry/secrets.env && curl -sS -H @<(printf "Authorization: Bearer %s" "$SCRY_SIGN_IN_KEY")'

# Waits up to `seconds` for `command` (run as the person) to succeed.
wait_for() {
    local seconds="$1" command="$2"
    for _ in $(seq "$seconds"); do
        if as_user "$command" >/dev/null 2>&1; then return 0; fi
        sleep 1
    done
    return 1
}

# One query's answer from the install's ClickHouse, over its loopback HTTP port.
query_clickhouse() {
    as_user ". ~/.local/state/scry/secrets.env && curl -fsS --user \"scry:\$SCRY_CLICKHOUSE_PASSWORD\" --data-binary @- 'http://127.0.0.1:8123/?database=scry'" <<< "$1"
}

# The fixture's record count on `stream`, from the files the stand-ins replay.
expected_count() {
    case "$1" in
        claude-code.transcript) find "$fixtures/claude-code/config" -name '*.jsonl' -exec cat {} + | wc -l ;;
        claude-code.otel) jq '[.resourceLogs[].scopeLogs[].logRecords[]] | length' "$fixtures/claude-code/otlp-logs.json" ;;
        claude-code.hook) find "$fixtures/claude-code/hooks" -name '*.json' | wc -l ;;
        codex.rollout) find "$fixtures/codex/home" -name 'rollout-*.jsonl' -exec cat {} + | wc -l ;;
        codex.otel) jq '[.resourceLogs[].scopeLogs[].logRecords[]] | length' "$fixtures/codex/out/logs.json" ;;
        codex.otel-spans) jq '[.resourceSpans[].scopeSpans[].spans[]] | length' "$fixtures/codex/out/traces.json" ;;
        codex.hook) wc -l < "$fixtures/codex/out/hooks.jsonl" ;;
        *) fail "no fixture count for $1" ;;
    esac
}

# The fixture records on `stream` that scry acknowledged: all of them, except on an OTLP stream
# whose export the stand-in's session log shows scry didn't answer with a 2xx (refused, or
# nothing listening), whose records the harness drops.
acknowledged_count() {
    local harness="${1%%.*}" signal
    case "$1" in
        *.otel) signal=logs ;;
        *.otel-spans) signal=traces ;;
        *) expected_count "$1"; return ;;
    esac
    local code
    code="$(awk -v harness="$harness" -v signal="$signal" '$1 == "otlp" && $2 == harness && $3 == signal { print $4 }' "$sessions"/*.log)"
    if [[ "$code" == 2?? ]]; then expected_count "$1"; else echo 0; fi
}

# The raw rows on `stream` and how many distinct records they hold: by file and offset for a
# file surface, by hook id for hooks, and by row for OTLP, which carries no record key.
fetch_raw_counts() {
    local table=raw_otel_logs stream="$1" key='tuple(LogAttributes['\''scry.file'\''], LogAttributes['\''scry.offset'\''])'
    case "$stream" in
        *.hook) key="LogAttributes['scry.hook_id']" ;;
        codex.otel-spans) table=raw_otel_traces stream=codex.otel key='tuple(TraceId, SpanId)' ;;
        *.otel) key='tuple(Timestamp, Body)' ;;
    esac
    query_clickhouse "SELECT count(), uniqExact($key) FROM $table WHERE ResourceAttributes['scry.stream'] = '$stream' FORMAT TSV"
}

# Fails unless every `stream` holds each fixture record scry acknowledged exactly once, and
# none it refused, waiting up to 3 minutes for them to arrive, then 15 s more for any late copy.
step_expect_raw() {
    local stream want got
    for _ in $(seq 90); do
        local is_done=1
        for stream in "$@"; do
            [ "$(fetch_raw_counts "$stream")" = "$(acknowledged_count "$stream")	$(acknowledged_count "$stream")" ] || is_done=0
        done
        [ "$is_done" = 0 ] || break
        sleep 2
    done
    sleep 15
    local short=""
    for stream in "$@"; do
        want="$(acknowledged_count "$stream")"
        got="$(fetch_raw_counts "$stream")"
        echo "$stream: fixture $(expected_count "$stream"), acknowledged $want, raw rows and distinct records $(tr '\t' ' ' <<< "$got")"
        [ "$got" = "$want	$want" ] || short="$short $stream"
    done
    [ -z "$short" ] || fail "these streams don't hold each acknowledged record once:$short"
}

# Waits for systemd, the inner Docker daemon and the person's user manager. Docker's
# /etc/hosts also names ::1 `localhost`, which Ubuntu's doesn't, and the web build's prerender
# then listens on ::1 and fetches from 127.0.0.1; so ::1 keeps only Ubuntu's names.
step_boot() {
    sed 's/^::1\tlocalhost /::1\t/' /etc/hosts > /tmp/hosts && cat /tmp/hosts > /etc/hosts
    local is_up=0
    for _ in $(seq 120); do
        state="$(systemctl is-system-running 2>/dev/null || true)"
        if [[ "$state" =~ ^(running|degraded)$ ]] && docker info >/dev/null 2>&1 \
            && systemctl is-active --quiet "user@$uid.service"; then
            is_up=1
            break
        fi
        sleep 1
    done
    [ "$is_up" = 1 ] || fail "the sandbox didn't boot: systemd $state, or Docker or the user manager isn't up"
    # The units that would write the host's kernel state (sysctls, binfmt_misc, kernel modules)
    # are masked, and no masked unit ever ran.
    local masked unit
    masked="$(systemctl list-unit-files --state=masked --no-legend | awk '{ print $1 }')"
    for unit in systemd-sysctl.service systemd-binfmt.service proc-sys-fs-binfmt_misc.automount systemd-modules-load.service; do
        grep -qx "$unit" <<< "$masked" || fail "$unit isn't masked"
    done
    for unit in $masked; do
        [ "$(systemctl show -p ActiveEnterTimestampMonotonic --value "$unit")" = 0 ] || fail "$unit ran though masked"
    done
}

# Loads the run's inner images, once a first install has saved them.
step_load_images() {
    if [ -f "$cache/images.tar" ]; then docker load -q -i "$cache/images.tar"; fi
}

# Builds /src into the run's shared target folder.
step_link_target() {
    install -d -o "$user" -g "$user" "$cache/target"
    ln -sfn "$cache/target" /src/target
}

# Saves the inner images the install pulled, so the run's later sandboxes skip the pull.
step_save_images() {
    [ -f "$cache/images.tar" ] && return
    local images
    mapfile -t images < <(docker images --format '{{.Repository}}:{{.Tag}}')
    docker save -o "$cache/images.tar" "${images[@]}"
}

# Shell text that enters /src with `SCRY_BUILD` exported as the commit it holds, which
# `just build-release` stamps, and fails when /src.commit is missing.
src_build_setup='SCRY_BUILD="$(cat /src.commit)" || exit; export SCRY_BUILD; cd /src'

# `just install-from-source` from the commit in /src: the web app, then `scry` into ~/.local/bin.
step_install_from_source() {
    as_user "$src_build_setup && just install-from-source"
}

# Fails unless `just install-from-source` refuses its build for a config it can't read: it exits
# non-zero, names `text` from the config's parse error and the refusal, leaves the installed scry's
# file as it was and leaves no staged copy.
step_install_refused() {
    local before after output code=0
    before="$(as_user 'stat -c "%i %Y" ~/.local/bin/scry && sha256sum < ~/.local/bin/scry')"
    output="$(as_user "$src_build_setup && just install-from-source" 2>&1)" || code=$?
    after="$(as_user 'stat -c "%i %Y" ~/.local/bin/scry && sha256sum < ~/.local/bin/scry')"
    echo "$output" | tail -n 8
    [ "$code" != 0 ] || fail "the install took a build that can't read the config"
    grep -qF -- "$1" <<< "$output" || fail "the install's output doesn't name $1"
    grep -q "^this build can't read the install's config" <<< "$output" || fail "the install failed without refusing the build"
    [ "$before" = "$after" ] || fail "the installed scry changed: $before, then $after"
    [ -z "$(as_user 'ls -A ~/.local/bin | grep "^\.scry\."')" ] || fail "a staged copy was left in ~/.local/bin"
}

# The systemd user service, which starts `scry up` now and at boot.
step_service_install() {
    as_user 'scry service install'
}

# The dev stores, as `just services-up` starts them beside the install.
step_services_up() {
    as_user 'cd /src && just services-up'
}

# Fails unless both dev stores, which `services-up` started, still run.
step_dev_stores_running() {
    [ "$(docker ps -q --filter label=com.docker.compose.project=scry-dev --filter status=running | wc -l)" = 2 ] \
        || fail "the dev stores aren't both running"
}

# Waits up to `seconds` (default 300) for `scry status` to succeed and report each of its five
# parts healthy.
step_healthy() {
    local seconds="${1:-300}"
    wait_for "$seconds" 'report="$(scry status)" && [ "$(grep -cE "^(clickhouse|postgres|collector|agent|server) +healthy$" <<< "$report")" = 5 ]' \
        || { as_user 'scry status' || true; fail "scry isn't healthy after ${seconds} s"; }
    as_user 'scry status'
}

# The fixture a stand-in replays: Claude Code's committed files, or Codex's from its generator,
# at the commit in /src.
step_fixtures() {
    case "$1" in
        claude) as_user "mkdir -p $fixtures/claude-code && cp -r /src/crates/harnesses/claude-code/tests/fixtures/. $fixtures/claude-code/" ;;
        codex) as_user "cd /src && cargo run -q --release --locked -p scry-harness-codex --example codex-fixture -- $fixtures/codex/home $fixtures/codex/out" ;;
        *) fail "no fixture for $1" ;;
    esac
}

# The telemetry plans' settings, as the person would paste them into empty files.
step_plan_settings() {
    as_user "mkdir -p ~/.claude ~/.codex && cp $lib/settings/claude-plan.json ~/.claude/settings.json && cp $lib/settings/codex-plan.toml ~/.codex/config.toml"
}

# A person's own settings.json and config.toml, before any plan.
step_user_settings() {
    as_user "mkdir -p ~/.claude ~/.codex && cp $lib/settings/claude-user.json ~/.claude/settings.json && cp $lib/settings/codex-user.toml ~/.codex/config.toml"
}

# Fails unless settings.json and config.toml are the person's own again, byte for byte.
step_user_settings_restored() {
    cmp "$home/.claude/settings.json" "$lib/settings/claude-user.json" || fail "settings.json isn't the person's own"
    cmp "$home/.codex/config.toml" "$lib/settings/codex-user.toml" || fail "config.toml isn't the person's own"
}

# The plans merged into the person's files as their text says: settings.json's `env` and each
# event's hook groups added to what is there, and config.toml's text appended. Fails unless
# both files still parse and keep the person's own keys.
step_merge_plan() {
    as_user "jq --slurpfile plan $lib/settings/claude-plan.json '
            .env += \$plan[0].env
            | reduce (\$plan[0].hooks | to_entries[]) as \$hook (.; .hooks[\$hook.key] += \$hook.value)
        ' ~/.claude/settings.json > ~/.claude/settings.json.new \
        && mv ~/.claude/settings.json.new ~/.claude/settings.json \
        && { echo; cat $lib/settings/codex-plan.toml; } >> ~/.codex/config.toml \
        && jq -e '.model == \"opus\" and .env.EDITOR == \"vim\" and (.hooks.PreToolUse | length) == 2' ~/.claude/settings.json >/dev/null \
        && python3 -c 'import sys, tomllib; c = tomllib.load(open(sys.argv[1], \"rb\")); assert c[\"model\"] == \"gpt-test\" and c[\"analytics\"][\"enabled\"] and len(c[\"hooks\"][\"PreToolUse\"]) == 2 and \"otel\" in c' ~/.codex/config.toml" \
        || fail "a merged file lost the person's keys or doesn't parse"
}

# One stand-in session, `claude` or `codex`; its export answers and hook timings land in
# $sessions/<harness>.log.
step_session() {
    mkdir -p "$sessions"
    as_user "$1" 2> "$sessions/$1.log" || { cat "$sessions/$1.log"; fail "the $1 stand-in failed"; }
    cat "$sessions/$1.log"
}

# Fails unless every hook the sessions ran exited 0 within `max_ms` milliseconds.
step_hooks_within() {
    local max_ms="$1"
    awk -v max="$max_ms" '$1 == "hook" { n++; if ($3 != 0 || $4 > max) { bad++; print "slow or failed: " $0 } }
        END { print n " hooks ran"; exit (n == 0 || bad > 0) }' "$sessions"/*.log \
        || fail "a hook failed, took over $max_ms ms, or none ran"
}

# The service's state, which an install that changes nothing leaves as it was: the unit file's
# hash, the service's process and restart count, and the inner containers. The binary is
# rebuilt, and rust-embed puts the web files' build times in it, so its bytes differ even when
# nothing else does.
step_service_state() {
    as_user 'sha256sum ~/.config/systemd/user/scry.service \
        && systemctl --user show scry.service -p MainPID -p NRestarts \
        && docker ps -a --format "{{.ID}} {{.Names}} {{.State}}" | sort'
}

# The service's restart count.
step_restarts() {
    as_user 'systemctl --user show scry.service -p NRestarts --value'
}

# Fails unless the service's journal since it was installed holds `text`.
step_journal_has() {
    as_user "journalctl --user -u scry.service --no-pager -o cat" | grep -F -- "$1" \
        || { as_user 'journalctl --user -u scry.service --no-pager -o cat | tail -20'; fail "the journal doesn't say \"$1\""; }
}

# Fails if scry's journal, systemd's lines about the unit included, says `text`.
step_journal_lacks() {
    local journal
    journal="$(as_user "journalctl --user -u scry.service --no-pager -o cat")"
    if grep -F -- "$1" <<< "$journal"; then fail "the journal says \"$1\""; fi
}

# A process of the person's other than scry listening on 127.0.0.1:`port`, under a transient
# unit. The person's own, which scry can name; another user's shows as "another process".
step_hold_port() {
    systemd-run --quiet --uid "$user" --unit "port-holder-$1" python3 -c "import socket, time
s = socket.socket(); s.bind(('127.0.0.1', $1)); s.listen(); time.sleep(10 ** 6)"
    for _ in $(seq 20); do ss -ltnH "sport = :$1" | grep -q . && return; sleep 0.5; done
    fail "nothing holds port $1"
}

step_release_port() {
    systemctl stop "port-holder-$1"
}

# Fails unless no inner container exists: nothing half-started.
step_no_containers() {
    local containers
    containers="$(docker ps -a --format '{{.Names}} {{.State}}')"
    [ -z "$containers" ] || fail "containers exist: $containers"
}

step_stop_docker() {
    systemctl stop docker.socket docker.service
}

step_start_docker() {
    systemctl start docker.service
}

step_kill_clickhouse() {
    docker kill scry-clickhouse-1
}

# SIGKILL to `scry up`, the service's main process, as the out-of-memory killer sends it.
step_kill_scry() {
    local pid
    pid="$(as_user 'systemctl --user show scry.service -p MainPID --value')"
    [ "$pid" != 0 ] || fail "scry.service has no main process"
    kill -KILL "$pid"
    echo "killed scry up, pid $pid"
}

step_restart_service() {
    as_user 'systemctl --user restart scry.service'
}

# Restarts scry with its ClickHouse container removed, so the start recreates it, as an upgrade
# that changes the stores' settings does.
step_restart_service_new_clickhouse() {
    docker rm -f scry-clickhouse-1 >/dev/null
    as_user 'systemctl --user restart scry.service'
}

# Starts the synthetic exporter, `otlp-sender`, detached from the step.
step_sender_start() {
    as_user 'rm -f ~/sender.log && { setsid otlp-sender ~/sender.log >/dev/null 2>&1 </dev/null & echo $! > ~/sender.pid; }'
}

# Stops the synthetic exporter once its request in flight has its answer.
step_sender_stop() {
    as_user 'pid="$(cat ~/sender.pid)" && kill "$pid" && while kill -0 "$pid" 2>/dev/null; do sleep 1; done'
}

# Raw's rows from the synthetic exporter, and its distinct records.
sender_rows() {
    query_clickhouse "SELECT count(), uniqExact(LogAttributes['rehearsal.seq']) FROM raw_otel_logs WHERE ResourceAttributes['service.name'] = 'rehearsal-sender' FORMAT TSV"
}

# Fails unless the synthetic exporter got a 2xx for every record it sent and raw holds each of
# them once; waits up to 3 minutes for that, then 15 s more for any late copy.
step_sender_check() {
    local sent answered missing stored
    sent="$(as_user 'wc -l < ~/sender.log')"
    answered="$(as_user "awk '\$2 ~ /^2/' ~/sender.log | wc -l")"
    for _ in $(seq 90); do
        [ "$(sender_rows)" = "$answered	$answered" ] && break
        sleep 2
    done
    sleep 15
    stored="$(sender_rows)"
    missing="$(comm -23 <(as_user "awk '\$2 ~ /^2/ { print \$1 }' ~/sender.log" | sort) \
        <(query_clickhouse "SELECT DISTINCT LogAttributes['rehearsal.seq'] FROM raw_otel_logs WHERE ResourceAttributes['service.name'] = 'rehearsal-sender' FORMAT TSV" | sort) | wc -l)"
    echo "sender: sent $sent, answered 2xx $answered, missing $missing, raw rows and distinct records $(tr '\t' ' ' <<< "$stored")"
    as_user "awk '\$2 !~ /^2/' ~/sender.log | head -n 20"
    [ "$answered" = "$sent" ] || fail "the exporter lost $((sent - answered)) of $sent records"
    [ "$stored" = "$answered	$answered" ] || fail "raw doesn't hold each answered record once"
}

# How many listeners systemd's file descriptor store holds for scry.
step_stored_fds() {
    as_user 'systemctl --user show scry.service -p NFileDescriptorStore --value'
}

# The inode of the socket listening on 127.0.0.1:`port`.
step_listener_inode() {
    ss -Hltne "sport = :$1" | grep -o 'ino:[0-9]*' || fail "nothing listens on port $1"
}

# Fails unless connecting to 127.0.0.1:`port` is refused (curl's exit code 7).
step_port_refuses() {
    local code=0
    curl -s -o /dev/null --max-time 5 "http://127.0.0.1:$1/" || code=$?
    [ "$code" = 7 ] || fail "connecting to port $1 wasn't refused: curl exited $code"
}

step_stop_service() {
    as_user 'systemctl --user stop scry.service'
}

# Fails unless `scry status` reports ClickHouse and Postgres as not healthy.
step_stores_down() {
    local report
    report="$(as_user 'scry status' 2>&1)" || true
    echo "$report"
    if ! grep -Eq '^clickhouse +(stopped|not running|unhealthy|down)' <<< "$report" \
        || ! grep -Eq '^postgres +(stopped|not running|unhealthy|down)' <<< "$report"; then
        fail "scry status doesn't report the stores down"
    fi
}

# A config.toml with a `[harnesses]` table, a key scry doesn't read.
step_bad_config() {
    as_user 'mkdir -p ~/.config/scry && printf "[harnesses.codex.quota]\nenabled = true\n" > ~/.config/scry/config.toml'
}

# Fails unless `scry up` exits with an error within 30 s whose text holds `text`.
step_up_fails() {
    local output code=0
    output="$(as_user 'timeout 30 scry up' 2>&1)" || code=$?
    echo "$output"
    [ "$code" != 0 ] && [ "$code" != 124 ] || fail "scry up exited $code"
    grep -qF -- "$1" <<< "$output" || fail "scry up's error doesn't name $1"
}

step_remove_harnesses() {
    rm /usr/local/bin/claude /usr/local/bin/codex
}

# Fails unless `GET /api/v0/harnesses` reports Claude Code and Codex with no binary.
step_harnesses_absent() {
    local answer
    answer="$(as_user "$read_api -w '\n%{http_code}' http://127.0.0.1:4320/api/v0/harnesses")"
    echo "$answer"
    [ "$(tail -n 1 <<< "$answer")" = 200 ] || fail "GET /api/v0/harnesses didn't answer 200"
    sed '$d' <<< "$answer" | jq -e '[.harnesses[] | select(.harness == "claude-code" or .harness == "codex") | .install.kind == "absent"] | length == 2 and all' >/dev/null \
        || fail "GET /api/v0/harnesses doesn't report both harnesses absent"
}

# Runs ROLLBACK.md's `bash` blocks as written, in one shell: `snapshot` for the snapshot's,
# `rollback` for the rollback's, or `rollback <step>...` for those steps' only, failing when a
# step has no `bash` block.
step_runbook() {
    local part="$1"
    shift
    local script
    script="$(awk -v part="$part" -v steps=" $* " '
        BEGIN { requested_count = split(steps, requested, " ") }
        /^## / { section = $0 }
        /^### / { number = $2; sub(/\.$/, "", number) }
        /^```bash$/ { inside = 1; next }
        /^```$/ { inside = 0; next }
        inside && ((part == "snapshot" && section ~ /^## Before the install/) \
            || (part == "rollback" && section ~ /^## The rollback/ && (steps == "  " || index(steps, " " number " ")))) {
            found[number] = 1
            print
        }
        END {
            for (i = 1; i <= requested_count; i++) if (!(requested[i] in found)) missing = missing " " requested[i]
            if (missing != "") { print "FAIL: ROLLBACK.md has no bash block in step" missing > "/dev/stderr"; exit 1 }
        }
    ' "$lib/ROLLBACK.md")" || exit 1
    [ -n "$script" ] || fail "ROLLBACK.md has no bash block for $part $*"
    as_user "set -e
$script"
}

# What a rollback acts on: containers, listeners, user units, ~/.local/bin and the settings
# files, so a second rollback that changes any of them shows.
step_machine_state() {
    as_user 'docker ps -a --format "{{.ID}} {{.Names}} {{.Image}} {{.State}}" | sort
        ss -ltnpH | awk "{ print \$4, \$6 }" | sort
        systemctl --user list-units --all --type=service,socket,timer --plain --no-legend | awk "{ print \$1 }" | sort
        ls -A ~/.local/bin 2>/dev/null | sort
        sha256sum ~/.claude/settings.json ~/.codex/config.toml'
}

# One answer from the install's Postgres database.
query_postgres() {
    docker exec scry-postgres-1 psql -U scry -d scry -tAc "$1"
}

# Prints the recorded migrations, ClickHouse's as `owner|slug|finished_at` (the slug being the
# name without its timestamp, and the time in microseconds) and Postgres's as
# `description|success|installed_on`; fails unless every one finished.
step_finished_migrations() {
    query_clickhouse "SELECT concat(owner, '|', replaceRegexpOne(name, '^[0-9]+_', ''), '|', toString(toUnixTimestamp64Micro(finished_at))) FROM migrations FINAL ORDER BY owner, name FORMAT TSV"
    [ "$(query_clickhouse "SELECT count() FROM migrations FINAL WHERE finished_at IS NULL FORMAT TSV")" = 0 ] \
        || fail "a ClickHouse migration didn't finish"
    query_postgres "SELECT description, success, installed_on FROM _sqlx_migrations ORDER BY version"
    [ "$(query_postgres "SELECT count(*) FROM _sqlx_migrations WHERE NOT success")" = 0 ] \
        || fail "a Postgres migration didn't succeed"
}

# The install's backups folder.
backups="$home/.local/state/scry/backups"

# Prints what a restore must bring back: the root sessions the server serves, the tenant and each
# store's install id.
step_identity() {
    # Each value is assigned on its own, so a failed read fails the step instead of printing as
    # an empty value that compares equal.
    local sessions tenant pg_install ch_install
    sessions="$(as_user "$read_api -f 'http://127.0.0.1:4320/api/v0/sessions?from=2000-01-01T00:00:00Z&to=2100-01-01T00:00:00Z'" | jq -e .session_count)" \
        || fail "cannot read the session count"
    tenant="$(query_postgres "SELECT tenant_id FROM tenants")" || fail "cannot read the tenant"
    pg_install="$(query_postgres "SELECT install_id FROM install")" \
        || fail "cannot read Postgres's install id"
    ch_install="$(query_clickhouse "SELECT install_id FROM install FORMAT TSV")" \
        || fail "cannot read ClickHouse's install id"
    [[ "$sessions" =~ ^[1-9][0-9]*$ ]] || fail "the server holds no sessions: $sessions"
    [ -n "$tenant" ] && [ -n "$pg_install" ] && [ -n "$ch_install" ] \
        || fail "a store holds no tenant or install id"
    echo "sessions $sessions"
    echo "tenant $tenant"
    echo "install $pg_install $ch_install"
}

# Prints each raw table's rows as `table max count hash`: its highest `_block_number`, and the
# count and a hash of its rows' (`_block_number`, `_block_offset`) positions, which core rows
# keep in `raw_ref`. Given the `table max` lines of an earlier run on stdin, it reads each table
# only up to that max, so rows inserted since don't count. Fails when a row's `_block_number`
# lies outside its part's block range, which block-range reads rely on.
step_raw_positions() {
    local -A maxima=()
    local table max rest outside
    while read -r table max rest; do [ -n "$table" ] && maxima[$table]="$max"; done
    for table in $(query_clickhouse "SELECT name FROM system.tables WHERE database = currentDatabase() AND startsWith(name, 'raw_') ORDER BY name FORMAT TSV"); do
        max="${maxima[$table]:-}"
        [ -n "$max" ] || max="$(query_clickhouse "SELECT max(_block_number) FROM $table FORMAT TSV")"
        outside="$(query_clickhouse "SELECT count() FROM $table WHERE _block_number < toUInt64(splitByChar('_', _part)[2]) OR _block_number > toUInt64(splitByChar('_', _part)[3]) FORMAT TSV")"
        [ "$outside" = 0 ] || fail "$table holds $outside rows outside their part's block range"
        echo "$table $max $(query_clickhouse "SELECT count(), sum(cityHash64(_block_number, _block_offset)) FROM $table WHERE _block_number <= $max FORMAT TSV" | tr '\t' ' ')"
    done
}

# `scry down`, then a wait for the service's `scry up` to see it and exit.
step_down() {
    as_user 'scry down'
    wait_for 60 '! systemctl --user is-active --quiet scry.service' \
        || fail "the service still runs after scry down"
}

# `scry backup`, which runs once scry is down; prints the backup's folder name.
step_backup() {
    basename "$(as_user 'scry backup')"
}

# Writes backup `name`'s folder to stdout as a tar archive, owners kept.
step_take_backup() {
    tar -C "$backups" -c "$1"
}

# Reads a tar archive of a backup folder from stdin into the backups folder, as copied in from
# another machine.
step_put_backup() {
    as_user "mkdir -p $backups"
    tar -C "$backups" -x
}

step_restore() {
    as_user "scry restore $1"
}

# Fails unless the backups folder holds exactly one snapshot that `scry up` took before migrating.
step_pre_migration_snapshot() {
    local snapshots
    snapshots="$(find "$backups" -mindepth 1 -maxdepth 1 -name '*-pre-migration')"
    echo "$snapshots"
    [ "$(wc -l <<< "$snapshots")" = 1 ] && [ -s "$snapshots/postgres.dump" ] \
        && docker exec scry-clickhouse-1 test -d "/var/lib/clickhouse/scry-snapshots/$(basename "$snapshots")/store" \
        || fail "no whole snapshot before migrating"
}

# Waits up to 3 minutes for the server to report no raw row left to normalize.
step_lag_zero() {
    wait_for 180 "[ \"\$($read_api -f http://127.0.0.1:4320/api/v0/pipeline/lag | jq .lag_rows)\" = 0 ]" \
        || { as_user "$read_api http://127.0.0.1:4320/api/v0/pipeline/lag"; fail "lag didn't return to 0"; }
    echo "lag 0"
}

# Keeps the installed binary, to start it again after an upgrade.
step_keep_binary() {
    as_user 'cp ~/.local/bin/scry ~/scry-previous'
}

# Adds a ClickHouse migration to /src, named for now, as a later commit would.
step_add_migration() {
    echo "SELECT 1;" > "/src/crates/store/migrations/clickhouse/$(date -u +%Y%m%d%H%M%S)_rehearsal.sql"
    chown -R "$user:" /src/crates/store
}

# Fails unless the kept binary's `scry up` refuses to start, naming the newest migration, which
# it doesn't know.
step_previous_refuses() {
    local output code=0 name
    name="$(query_clickhouse "SELECT max(name) FROM migrations WHERE owner = 'core' FORMAT TSV")"
    output="$(as_user 'timeout 60 ~/scry-previous up' 2>&1)" || code=$?
    echo "$output"
    [ "$code" != 0 ] && [ "$code" != 124 ] || fail "the previous binary's scry up exited $code"
    grep -qF "doesn't know: core [\"$name\"]" <<< "$output" || fail "the previous binary doesn't name core migration $name"
}

# Moves the inner Docker's data onto an 8 GiB loop file system, before the install, so the
# disk-full case can fill it without filling the host.
step_small_disk() {
    systemctl stop docker.socket docker.service
    truncate -s 8G /var/tmp/docker.img
    mkfs.ext4 -q /var/tmp/docker.img
    mkdir -p /mnt/small
    mount -o loop /var/tmp/docker.img /mnt/small
    cp -a /var/lib/docker/. /mnt/small/
    umount /mnt/small
    mount -o loop /var/tmp/docker.img /var/lib/docker
    systemctl start docker.service
    df -h /var/lib/docker
}

# Fills the inner Docker's file system, root's reserve included.
step_fill_disk() {
    fallocate -l "$(df --output=avail -B1 /var/lib/docker | tail -n 1)" /var/lib/docker/filler || true
    dd if=/dev/zero of=/var/lib/docker/filler-rest bs=1M status=none 2>/dev/null || true
    df -h /var/lib/docker
}

step_free_disk() {
    rm -f /var/lib/docker/filler /var/lib/docker/filler-rest
    df -h /var/lib/docker
}

# Fails unless `scry status` shows under 0.1 GiB free on the disk Docker's data is on.
step_disk_reported() {
    local report
    report="$(as_user 'scry status' 2>&1)" || true
    echo "$report"
    grep -Eq '^disk +0\.0 GiB free' <<< "$report" || fail "scry status doesn't report the full disk"
}

# Fails unless, after 30 s, ClickHouse answers and `stream` holds fewer rows than its fixture:
# the writes were refused.
step_raw_short() {
    sleep 30
    local rows
    rows="$(fetch_raw_counts "$1" | cut -f 1)" || fail "ClickHouse didn't answer while the disk is full"
    echo "$1: $rows rows of the fixture's $(expected_count "$1") while the disk is full"
    [ "$rows" -lt "$(expected_count "$1")" ] || fail "$1 took every write on a full disk"
}

# What a failed case leaves to read: the service, its journal, the inner containers and the
# collector's log.
step_diagnose() {
    as_user 'systemctl --user status scry.service --no-pager; journalctl --user -u scry.service --no-pager -o cat | tail -n 40' || true
    docker ps -a || true
    docker logs --tail 40 scry-collector-1 2>&1 || true
}

step="$1"
shift
"step_${step//-/_}" "$@"
