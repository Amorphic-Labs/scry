#!/usr/bin/env bash
# Rehearses scry's install in sandbox containers: `rehearse.sh <case>...`, or `rehearse.sh all`. The
# commit under test is HEAD, as a git archive: the image and the install both come from it, and the
# run refuses uncommitted changes to deploy/sandbox, so what it reports is what HEAD holds.
# Each case gets a fresh sandbox, `scry-sandbox-<run>-<case>`: privileged, so systemd and its own
# Docker daemon run inside, with no host mount and no published port, capped at 6 GiB and 4 CPUs.
# At the end, pass or fail, every container, volume, network and image labeled scry.sandbox goes,
# and the host's scry containers, core_pattern and binfmt_misc registrations must equal the ones
# taken before the run.
set -euo pipefail

root="$(git -C "$(dirname "$0")" rev-parse --show-toplevel)"
label=scry.sandbox
run="$(date +%Y%m%d-%H%M%S)"
prefix="scry-sandbox-$run"
image="scry-sandbox:$run"
commit="$(git -C "$root" rev-parse HEAD)"
git -C "$root" diff --quiet HEAD -- deploy/sandbox \
    || { echo "deploy/sandbox has uncommitted changes, which the run wouldn't test: commit them first"; exit 2; }

# The current case's sandbox.
sandbox=""

# Starts the fresh sandbox `$sandbox`, waits for it to boot and puts `commit` in /src.
start() {
    docker volume create --label "$label" "$sandbox-docker" >/dev/null
    docker run -d --name "$sandbox" --hostname sandbox --label "$label" --network "$prefix" \
        --privileged --cgroupns=private --memory 6g --memory-swap 6g --cpus 4 \
        --tmpfs /run --tmpfs /run/lock \
        --mount "type=volume,src=$sandbox-docker,dst=/var/lib/docker" \
        --mount "type=volume,src=$prefix-cache,dst=/cache" \
        "$image" >/dev/null
    step boot
    step load-images
    put_commit
}

# Fills /src with `commit`'s tree, building into the run's shared target folder, and records the
# commit in /src.commit, since the archive holds no git repository to ask.
put_commit() {
    # Extraction-time mtimes, so cargo rebuilds the crates an earlier case built from other files.
    git -C "$root" archive --format=tar "$commit" | docker exec -i "$sandbox" bash -c 'mkdir /src && tar -x -m -C /src && chown -R rehearsal: /src'
    docker exec "$sandbox" bash -c 'echo "$0" > /src.commit' "$commit"
    step link-target
}

# Where the image puts sandbox.sh.
lib=/usr/local/lib/scry-rehearsal

# Runs one sandbox.sh step.
step() { docker exec "$sandbox" "$lib/sandbox.sh" "$@"; }

# The expectations a case found unmet, reported when it ends.
unmet=()

# Runs a check whose failure fails the case only at its end, so the steps after it still run.
expect() { "$@" || unmet+=("$*"); }

# Fails unless the service restarts at most `$1` times in the next 60 s.
restarts_per_minute_at_most() {
    local first last
    first="$(step restarts)"
    sleep 60
    last="$(step restarts)"
    echo "restarts in 60 s: $(( last - first ))"
    [ $(( last - first )) -le "$1" ] || { echo "FAIL: over $1 restarts in 60 s"; return 1; }
}

# The migrations `after` records beyond `before`, one per line; fails, naming them, when `after`
# lost or changed a migration `before` records: an upgrade runs only the migrations it adds.
added_migrations() {
    local changed
    changed="$(comm -23 <(sort <<< "$1") <(sort <<< "$2"))"
    [ -z "$changed" ] || { printf 'FAIL: re-run or re-recorded migrations:\n%s\n' "$changed" >&2; return 1; }
    comm -13 <(sort <<< "$1") <(sort <<< "$2")
}

# Upgrades the install to a build with one more migration, and fails unless the upgrade ran exactly
# that one.
upgrade_across_a_migration() {
    local migrations_before migrations_after added
    migrations_before="$(step finished-migrations)"
    step add-migration
    step install-from-source
    step restart-service
    step healthy
    migrations_after="$(step finished-migrations)"
    added="$(added_migrations "$migrations_before" "$migrations_after")"
    echo "migrations the upgrade added: $added"
    [ "$(wc -l <<< "$added")" = 1 ] && [[ "$added" == core\|rehearsal\|?* ]] \
        || { echo "FAIL: the upgrade didn't add exactly the rehearsal migration, finished"; return 1; }
}

all_streams=(claude-code.transcript claude-code.otel claude-code.hook codex.rollout codex.otel codex.otel-spans codex.hook)
claude_streams=(claude-code.transcript claude-code.otel claude-code.hook)
# The streams whose acknowledged records a stand-in can tell from its refused ones: all but the
# hooks, whose answer `scry hook` keeps to itself.
answered_streams=(claude-code.transcript claude-code.otel codex.rollout codex.otel codex.otel-spans)

# Installs the commit under test with `just install-from-source`, since CI builds only commits on
# main, then the service; waits for it to be healthy, then makes the stand-ins' fixtures.
install_scry() {
    step install-from-source
    step service-install
    step healthy
    step save-images
    step fixtures claude
    step fixtures codex
}

# One session from each stand-in.
run_sessions() {
    step session claude
    step session codex
}

case_happy() {
    install_scry
    step plan-settings
    run_sessions
    step hooks-within 100
    step expect-raw "${all_streams[@]}"
}

case_twice() {
    install_scry
    local first second
    first="$(step service-state)"
    step install-from-source
    step service-install
    second="$(step service-state)"
    echo "$second"
    diff <(echo "$first") <(echo "$second") || { echo "FAIL: the second install changed the above"; return 1; }
}

case_port_held() {
    step install-from-source
    local port
    for port in 4317 4318 4320; do
        step hold-port "$port"
        if [ "$port" = 4317 ]; then step service-install; else step restart-service; fi
        sleep 5
        step journal-has "port $port"
        step no-containers
        restarts_per_minute_at_most 7
        step stop-service
        step release-port "$port"
    done
    # Last, so the rest above is checked first: the message names what holds the port.
    step hold-port 4318
    step restart-service
    sleep 5
    expect step journal-has "held by python3"
}

case_docker_stopped() {
    install_scry
    step plan-settings
    step stop-docker
    expect step stores-down
    run_sessions
    step hooks-within 100
    step start-docker
    step healthy
    # The harnesses drop the OTLP nothing answered, and hooks sent while nothing listens.
    step expect-raw "${answered_streams[@]}"
}

case_clickhouse_killed() {
    install_scry
    step plan-settings
    # ClickHouse dies a second into the sessions, while their records are on the way to it.
    run_sessions &
    local sessions_pid=$!
    sleep 1
    step kill-clickhouse
    wait "$sessions_pid"
    step healthy
    step expect-raw "${all_streams[@]}"
}

case_agent_killed() {
    install_scry
    step plan-settings
    step session claude
    # scry dies a second into the codex stand-in's rollout, which takes about 2.5 s to write.
    step session codex &
    local session_pid=$!
    sleep 1
    step kill-scry
    wait "$session_pid"
    step healthy
    [ "$(step restarts)" -ge 1 ] || { echo "FAIL: systemd didn't restart scry"; return 1; }
    # The codex stand-in's hooks come while scry is down, and are dropped as when nothing listens.
    step expect-raw "${claude_streams[@]}" codex.rollout codex.otel codex.otel-spans
}

case_reboot() {
    install_scry
    step plan-settings
    run_sessions
    step expect-raw "${all_streams[@]}"
    docker restart "$sandbox" >/dev/null
    step boot
    step healthy
    step expect-raw "${all_streams[@]}"
}

case_disk_full() {
    step small-disk
    install_scry
    step plan-settings
    step fill-disk
    run_sessions
    step hooks-within 100
    expect step disk-reported
    expect step raw-short claude-code.transcript
    step free-disk
    step healthy
    # While the disk is nearly full the agent pauses forwarding: it refuses OTLP, and queues
    # hooks, which flow once space frees.
    step expect-raw "${all_streams[@]}"
}

case_bad_config() {
    install_scry
    step bad-config
    step install-refused 'unknown field `harnesses`'
    step up-fails 'unknown field `harnesses`'
    step restart-service
    sleep 5
    step journal-has 'unknown field `harnesses`'
    restarts_per_minute_at_most 7
}

case_no_harnesses() {
    step remove-harnesses
    install_scry
    expect step harnesses-absent
}

case_settings() {
    step services-up
    step user-settings
    step runbook snapshot
    step merge-plan
    step runbook rollback 0 1
    step user-settings-restored
}

case_upgrade() {
    install_scry
    step plan-settings
    step session claude
    step expect-raw "${claude_streams[@]}"
    upgrade_across_a_migration
    step pre-migration-snapshot
    step lag-zero
    step expect-raw "${claude_streams[@]}"
    step session codex
    step expect-raw "${all_streams[@]}"
}

# A backup restores into an empty sandbox, as onto a new machine, which then serves the same
# sessions under the same tenant and install id.
case_restore() {
    install_scry
    step plan-settings
    run_sessions
    step expect-raw "${all_streams[@]}"
    step lag-zero
    local before after positions name archive="$lock_dir/restore-$run.tar"
    before="$(step identity)"
    echo "$before"
    positions="$(step raw-positions < /dev/null)"
    echo "$positions"
    step down
    name="$(step backup)"
    step take-backup "$name" > "$archive"
    docker rm -f -v "$sandbox" >/dev/null
    docker volume rm "$sandbox-docker" >/dev/null
    start
    step install-from-source
    docker exec -i "$sandbox" "$lib/sandbox.sh" put-backup < "$archive"
    rm -f "$archive"
    step restore "$name"
    step service-install
    step healthy
    step lag-zero
    after="$(step identity)"
    echo "$after"
    [ "$before" = "$after" ] || { echo "FAIL: the restored install serves other data than the backed-up one"; return 1; }
    # Raw rows keep their positions, which core rows' `raw_ref` names, beside rows read since.
    diff <(echo "$positions") <(docker exec -i "$sandbox" "$lib/sandbox.sh" raw-positions <<< "$positions") \
        || { echo "FAIL: the restored raw rows moved (< before, > after)"; return 1; }
}

case_downgrade_refused() {
    install_scry
    step keep-binary
    upgrade_across_a_migration
    step stop-service
    step previous-refuses
}

# The upgrade path (the binary, the unit, a restart), then a restart that recreates ClickHouse,
# with the synthetic exporter sending throughout. The install before it is the unit's first
# start, which leaves the OTLP ports in systemd's file descriptor store.
case_otel_across_restarts() {
    install_scry
    step sender-start
    sleep 5
    step install-from-source
    step service-install
    step restart-service
    step healthy
    sleep 5
    step restart-service-new-clickhouse
    step healthy
    sleep 5
    step sender-stop
    step sender-check
    # systemd's store holds both OTLP listeners, a restart takes the same socket back, and a stop
    # closes it.
    local stored before after
    stored="$(step stored-fds)"
    [ "$stored" = 2 ] || { echo "FAIL: systemd's store holds $stored listeners, not the 2 OTLP ones"; return 1; }
    before="$(step listener-inode 4318)"
    step restart-service
    step healthy
    after="$(step listener-inode 4318)"
    [ "$before" = "$after" ] || { echo "FAIL: port 4318's socket changed across the restart: $before, then $after"; return 1; }
    # A restarted scry sends the store only listeners it bound, never the kept ones again.
    step journal-lacks "Cannot store more fds"
    step stop-service
    step port-refuses 4318
}

case_rollback() {
    step services-up
    step user-settings
    step runbook snapshot
    install_scry
    step merge-plan
    run_sessions
    step expect-raw "${all_streams[@]}"
    step runbook rollback
    step user-settings-restored
    step dev-stores-running
    local first second
    first="$(step machine-state)"
    step runbook rollback
    step user-settings-restored
    second="$(step machine-state)"
    diff <(echo "$first") <(echo "$second") || { echo "FAIL: the second rollback changed the above"; return 1; }
}

# The cases: each case_<name> function above, named with dashes for underscores.
mapfile -t cases < <(declare -F | sed -n 's/^declare -f case_//p' | tr _ -)

[ $# -gt 0 ] || { echo "usage: rehearse.sh <case>... | all; cases: ${cases[*]}"; exit 2; }
[ "$1" = all ] && set -- "${cases[@]}"
for name in "$@"; do
    [[ " ${cases[*]} " == *" $name "* ]] || { echo "no case $name; cases: ${cases[*]}"; exit 2; }
done

# One run at a time on the host: cleanup removes everything labeled scry.sandbox, another
# run's sandboxes included.
lock_dir="$(git -C "$root" rev-parse --path-format=absolute --git-common-dir)/scratch"
mkdir -p "$lock_dir"
exec 9>"$lock_dir/install-rehearsal.lock"
flock -n 9 || { echo "waiting for another install rehearsal to finish"; flock 9; }

# The host's long-lived scry containers: the install's (compose project `scry`) and the dev
# stores' (`scry-dev`). Other worktrees' sites and other projects come and go during a run.
list_scry_containers() {
    { docker ps -aq --no-trunc --filter label=com.docker.compose.project=scry \
        && docker ps -aq --no-trunc --filter label=com.docker.compose.project=scry-dev; } | sort
}
containers_before="$(list_scry_containers)"

# The host-wide kernel state a privileged sandbox's systemd could write: the core dump handler
# and each binfmt_misc registration with its interpreter and flags.
kernel_state() {
    cat /proc/sys/kernel/core_pattern
    grep -r . /proc/sys/fs/binfmt_misc --exclude=register
}
kernel_before="$(kernel_state)"

# Removes everything labeled scry.sandbox, then checks nothing is left and the host's scry
# containers and kernel state are the ones it had before the run.
cleanup() {
    local code=$? left containers_after kernel_after is_clean=1
    # Every removal runs even when one fails, and a second signal can't cut it short; the checks
    # after them decide the exit code.
    set +e
    trap '' INT TERM HUP
    echo "== cleanup"
    docker ps -aq --filter "label=$label" | xargs -r docker rm -f -v >/dev/null
    docker volume ls -q --filter "label=$label" | xargs -r docker volume rm >/dev/null
    docker network ls -q --filter "label=$label" | xargs -r docker network rm >/dev/null
    docker images -q --filter "label=$label" | sort -u | xargs -r docker image rm -f >/dev/null
    left="$(docker ps -a --filter "label=$label" --format '{{.Names}}' && docker volume ls -q --filter "label=$label" \
        && docker network ls -q --filter "label=$label" && docker images -q --filter "label=$label")" \
        || { echo "cannot list what is labeled $label"; is_clean=0; }
    if [ -n "$left" ]; then
        echo "cleanup left scry.sandbox resources:"
        docker ps -a --filter "label=$label"; docker volume ls --filter "label=$label"
        docker network ls --filter "label=$label"; docker images --filter "label=$label"
        is_clean=0
    fi
    containers_after="$(list_scry_containers)" || { echo "cannot list the host's scry containers"; is_clean=0; }
    if ! diff <(echo "$containers_before") <(echo "$containers_after"); then
        echo "the host's scry containers changed during the run (< before, > after)"
        is_clean=0
    fi
    kernel_after="$(kernel_state)" || { echo "cannot read the host's kernel state"; is_clean=0; }
    if ! diff <(echo "$kernel_before") <(echo "$kernel_after"); then
        echo "the host's core_pattern or binfmt_misc registrations changed during the run (< before, > after)"
        is_clean=0
    fi
    [ "$is_clean" = 1 ] || exit 1
    echo "cleanup: nothing labeled $label is left, and the host's scry containers and kernel state are unchanged"
    exit "$code"
}

# The running case, in a process group of its own, which a stop signal ends, its docker commands
# included, before the run cleans up.
case_pid=""
set -m
stop_case() {
    [ -n "$case_pid" ] || return 0
    kill -TERM -- "-$case_pid" 2>/dev/null
    wait "$case_pid" 2>/dev/null
}
trap cleanup EXIT
# A stopped run cleans up too: the signal ends the running case, then the run through the EXIT trap.
trap 'stop_case; exit 143' INT TERM HUP

# The image, from the commit's deploy/sandbox, Rust toolchain and pinned tools.
echo "== image $image for $commit"
toolchain="$(git -C "$root" show "$commit:rust-toolchain.toml" | sed -n 's/^channel = "\(.*\)"$/\1/p')"
# The version .config/mise.toml pins the tool named `$1` at.
pinned() { git -C "$root" show "$commit:.config/mise.toml" | sed -nE "s|^\"?$1\"? = \"([^\"]*)\".*|\\1|p"; }
git -C "$root" archive --format=tar "$commit:deploy/sandbox" | docker build -q --label "$label" \
    --build-arg RUST_TOOLCHAIN="$toolchain" --build-arg JUST_VERSION="$(pinned just)" \
    --build-arg ZIG_VERSION="$(pinned zig)" --build-arg ZIGBUILD_VERSION="$(pinned github:rust-cross/cargo-zigbuild)" \
    -t "$image" - >/dev/null
docker network create --label "$label" "$prefix" >/dev/null
docker volume create --label "$label" "$prefix-cache" >/dev/null

results=()
for name in "$@"; do
    echo "== case $name"
    sandbox="$prefix-$name"
    started="$(date +%s)"
    # In the background, so a stop signal's trap runs at once rather than when the case ends;
    # the inherited `set -e` stops the case at its first failing step.
    (
        # The case's own background jobs stay in its process group, so stopping it stops them.
        set +m
        start
        "case_${name//-/_}"
        [ ${#unmet[@]} = 0 ] || { printf 'FAIL: unmet: %s\n' "${unmet[@]}"; exit 1; }
    ) &
    case_pid=$!
    code=0
    wait "$case_pid" || code=$?
    case_pid=""
    seconds=$(( $(date +%s) - started ))
    [ "$code" = 0 ] || { echo "== diagnose $name"; docker logs --tail 20 "$sandbox" 2>&1; step diagnose || true; }
    docker rm -f -v "$sandbox" >/dev/null 2>&1 || true
    docker volume rm "$sandbox-docker" >/dev/null 2>&1 || true
    if [ "$code" = 0 ]; then verdict=pass; else verdict=FAIL; fi
    results+=("$name $verdict ${seconds}s")
    echo "== case $name: $verdict in ${seconds}s"
done

echo "== results for $commit"
printf '%s\n' "${results[@]}"
! printf '%s\n' "${results[@]}" | grep -q FAIL
