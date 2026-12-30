# Rolling back scry's install

This guide is for maintainers who install builds of `main` with `just install`. If you installed a release, see [Upgrade and rollback](../../docs/running.md#upgrade) or [Remove scry](../../docs/running.md#remove-scry).

This runbook takes a machine back to where it was before `just install` and `scry service install`. The install's ClickHouse and Postgres (compose project `scry`) serve only the install; checkouts use the dev stores (compose project `scry-dev`, started by `just services-up`), which the rollback leaves alone. It keeps the data: the install's volumes stay unless you delete them in step 5.

Run each `bash` block in order, in one shell, as the person who installed scry. The install rehearsal (`just install-rehearsal rollback`) runs these blocks as written, twice; the second run changes nothing. The upgrade commands and the deletion in step 5 are `text` blocks, so the rehearsal never runs them.

## Upgrading, and going back one build

`just install` downloads the `scry` binary CI built for the newest commit on `main` and puts it in `~/.local/bin`; `just install-from-source` builds it on the machine instead, for when CI or its runners are down, or when you can't push to this repository: GitHub shows CI's builds only to people who can. An upgrade is `just install`, `scry service install`, then a restart. `scry service install` rewrites the unit with the `PATH`, `CLAUDE_CONFIG_DIR`, `CODEX_HOME` and XDG folders of the shell it runs in, so run it from the installing person's login shell. It takes no snapshot: the snapshot below is taken once, before the first install, and the rollback restores the newest one, so a snapshot taken at an upgrade would hold scry's own settings.

```text
just install
scry service install
systemctl --user restart scry
for _ in $(seq 120); do scry status >/dev/null && break; sleep 5; done; scry status
just data-health
```

The restart returns as soon as the new `scry up` starts, before it migrates the stores and serves its API, and a migration's snapshot stops and starts ClickHouse, which can take a minute. The snapshots of the last two such upgrades stay in ClickHouse's data volume, where each holds the space of the data rewritten since it was taken; to free one, delete its `-pre-migration` folder in `~/.local/state/scry/backups` and restart scry. So the upgrade waits up to 10 minutes for `scry status` to find every part healthy, then prints its report. If a part is still not healthy, skip the scorecard and read why in `journalctl --user -u scry`: a start that fails, such as a migration whose snapshot finds no room on the backups folder's disk, is retried every 10 s and never serves. The last step grades the install's data with the data-health scorecard (`deploy/data-health/README.md`) and ends by listing its red cells, for you to look into. It reads the 24 whole hours ending an hour before it runs, so right after an upgrade it grades what the build being replaced stored, and the next upgrade's run grades this one.

`just install` ends by printing the full commit it installed (`installed CI's build of <commit>`). To go back to an earlier build without the full rollback, install an earlier `main` commit's build by naming that commit, then stop and start the service: the build before the one being left is the printed commit followed by `~1`, and `git log origin/main` lists the others. Not `origin/main~1`: `just install` fetches `main` first, so once another commit has merged, that names the build being left, or a newer one.

Going back takes a stop and a start, not a restart. A restart keeps the agent's OTLP ports open in the unit's file descriptor store, and a build from before that store binds those ports itself, finds them taken and fails, every 10 s, until a stop empties the store. The upgrade above keeps its restart, which is what keeps the ports open across it.

```text
just install <the commit the last install printed>~1
systemctl --user stop scry
systemctl --user start scry
```

CI keeps the newest 500 builds. An earlier binary refuses to start when the stores hold a migration it doesn't know, so after an upgrade that added one, fix forward or run the full rollback below. `just install` refuses a build that can't read the install's config, so after a config change the newer build needed, such as a renamed key, change the config back before installing the earlier build. A config change a new build needs comes before its `just install`: the running scry keeps the config it loaded until it restarts.

## Before the install: the snapshot

Take it once, right before the first `just install`, never before an upgrade. Keep the folder until you no longer need it.

```bash
snapshot="$HOME/.local/state/scry-preinstall/$(date -Iseconds)"
mkdir -p "$snapshot"

# The harness settings the install's telemetry steps change; a missing file is recorded as missing.
for file in "$HOME/.claude/settings.json" "$HOME/.codex/config.toml"; do
    copy="$snapshot/$(basename "$(dirname "$file")")-$(basename "$file")"
    if [ -e "$file" ]; then cp -p "$file" "$copy"; else touch "$copy.absent"; fi
done

# What the rollback compares against, and what the health checks read.
docker ps -a --format '{{.ID}} {{.Names}} {{.Image}} {{.State}} {{.Label "com.docker.compose.project"}}' | sort > "$snapshot/containers.txt"
docker network ls --format '{{.ID}} {{.Name}}' | sort > "$snapshot/networks.txt"
docker volume ls --format '{{.Name}}' | sort > "$snapshot/volumes.txt"
ss -ltnpH | awk '{ print $4, $6 }' | sort > "$snapshot/listeners.txt"
systemctl --user list-units --all --type=service,socket,timer --plain --no-legend | awk '{ print $1 }' | sort > "$snapshot/user-units.txt"
ls -A "$HOME/.local/bin" 2>/dev/null | sort > "$snapshot/local-bin.txt"
# The install's databases, when its ClickHouse runs; before the first install it has no stores.
if [ -n "$(docker ps -q --filter label=com.docker.compose.project=scry --filter label=com.docker.compose.service=clickhouse)" ]; then
    (. "$HOME/.local/state/scry/secrets.env" && curl -fsS --user "scry:$SCRY_CLICKHOUSE_PASSWORD" --data-binary 'SHOW DATABASES' http://127.0.0.1:8123/) > "$snapshot/databases.txt"
fi
df -h /home > "$snapshot/disk.txt"
free -g > "$snapshot/memory.txt"
cat /proc/loadavg > "$snapshot/load.txt"
echo "snapshot: $snapshot"
```

## The rollback

### 0. Find the snapshot

The newest one. To use another, set `snapshot` to its folder.

```bash
snapshot="$(ls -d "$HOME"/.local/state/scry-preinstall/*/ | sort | tail -n 1)"
echo "rolling back to $snapshot"
```

### 1. Restore the harness settings

New sessions stop exporting OTel and stop calling `scry hook`. Each file is checked byte for byte against its copy. A file that differs from its copy, edits made after the snapshot included, is first kept in the snapshot folder next to the copy, as `<copy>.replaced` (for example `claude-settings.json.replaced`), and named, so those edits can be put back by hand with `diff`. The difference itself isn't printed: these files can hold tokens.

```bash
for file in "$HOME/.claude/settings.json" "$HOME/.codex/config.toml"; do
    copy="$snapshot/$(basename "$(dirname "$file")")-$(basename "$file")"
    if [ -e "$file" ] && ! cmp -s "$copy" "$file"; then
        cp -p "$file" "$copy.replaced"
        echo "$file differs from the snapshot: kept as $copy.replaced"
    fi
    if [ -e "$copy.absent" ]; then
        rm -f "$file"
    else
        cp -p "$copy" "$file"
        cmp "$copy" "$file"
    fi
done
```

### 2. Restart the Codex app-server daemon

It reads `[otel]` only when it starts, so it keeps exporting until it restarts. List what runs first:

```bash
ps -C codex -o pid=,args= | grep -F ' app-server' || echo "no Codex app-server runs: nothing to restart"
```

If one runs, check that it runs no thread (T3 Code shows none in progress), then, if you want to, restart it the way it was started (for T3 Code's managed daemon, from T3 Code's settings). Otherwise leave it running: it keeps sending OTel to a port nothing listens on, which costs Codex nothing.

### 3. Stop scry and remove its containers

`scry service uninstall` stops `scry up`, which on `SIGTERM` leaves the containers, and removes the unit. Then the install's containers (its collector and both stores, picked by their compose project label, so no worktree's collector and neither dev store matches) are stopped and removed, and its `scry` network goes; their volumes stay.

```bash
if [ -e "$HOME/.config/systemd/user/scry.service" ]; then
    scry service uninstall
fi
containers="$(docker ps -aq --filter label=com.docker.compose.project=scry)"
if [ -n "$containers" ]; then
    docker stop $containers
    docker rm $containers
fi
if docker network inspect scry >/dev/null 2>&1; then
    docker network rm scry
fi
```

### 4. Remove the binary

A harness session started before step 1 keeps the old settings and calls `scry hook` until it ends; with the binary gone, its hooks fail with "command not found" (Claude Code and Codex carry on). So wait until every such session has ended. List them with their start times:

```bash
ps -C claude,codex -o pid=,lstart=,args= || echo "no harness session runs"
```

Once none of them started before step 1:

```bash
rm -f "$HOME/.local/bin/scry"
```

### 5. Keep the data

The install's store volumes, `scry_clickhouse-data` and `scry_postgres-data`, stay, and so does its collector queue volume, `scry_collector-queue`, which holds records not yet written to ClickHouse. Delete them only if you want that data gone:

```text
docker volume rm scry_clickhouse-data scry_postgres-data scry_collector-queue
```

### 6. Compare to the snapshot

Other checkouts start and stop containers and listeners all the time, so this compares what the install could have changed, not the whole machine: every container the snapshot lists outside the install's project is still there by name, in the same state (`just services-up` may recreate a dev store with a new id), the install's compose project `scry` holds no container the snapshot lacks, none of the install's ports listens (the stores' 8123, 9000 and 5432, the agent's and server's 4317 to 4321, the collector's 14317 and 13133), the project's only new volumes are the three that step 5 keeps and it has no new network, and the user services, sockets and timers and `~/.local/bin` match exactly. User mount units are left out: they mirror the system's mounts, which Docker changes on its own. Each difference is printed, and the block fails if there is any.

```bash
differences=0
# Prints `what` and `lines`, and counts a difference, when `lines` isn't empty.
differs() { if [ -n "$2" ]; then printf '%s:\n%s\n' "$1" "$2"; differences=1; fi; }

differs "containers gone or in another state since the snapshot" "$(docker ps -a --format '{{.Names}} {{.State}}' | sort | comm -23 <(awk '$5 != "scry" { print $2, $4 }' "$snapshot/containers.txt" | sort) -)"
differs "the install's containers" "$(docker ps -a --filter label=com.docker.compose.project=scry --format '{{.Names}}' | sort | comm -13 <(awk '{ print $2 }' "$snapshot/containers.txt" | sort) -)"
differs "the install's ports, still listening" "$(ss -ltnH '( sport = :8123 or sport = :9000 or sport = :5432 or sport = :4317 or sport = :4318 or sport = :4319 or sport = :4320 or sport = :4321 or sport = :14317 or sport = :13133 )')"
differs "the install's volumes" "$(docker volume ls --format '{{.Name}}' | grep '^scry_' | sort | comm -13 "$snapshot/volumes.txt" - | grep -vxE 'scry_(clickhouse-data|postgres-data|collector-queue)')"
differs "the install's networks" "$(docker network ls --format '{{.Name}}' | grep -E '^scry(_|$)' | sort | comm -13 <(awk '{ print $2 }' "$snapshot/networks.txt" | sort) -)"
differs "user services, sockets and timers" "$(systemctl --user list-units --all --type=service,socket,timer --plain --no-legend | awk '{ print $1 }' | sort | diff "$snapshot/user-units.txt" -)"
differs "the binaries in $HOME/.local/bin" "$(ls -A "$HOME/.local/bin" 2>/dev/null | sort | diff "$snapshot/local-bin.txt" -)"

if [ "$differences" = 0 ]; then echo "the machine matches $snapshot"; else echo "the machine differs from $snapshot"; false; fi
```
