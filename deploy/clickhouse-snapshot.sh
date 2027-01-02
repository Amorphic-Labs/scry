#!/usr/bin/env bash
# Takes and restores the snapshots of ClickHouse's data folder that `scry up` takes before
# migrating. The `scry` binary embeds this file and runs it in a one-off container of
# compose.yaml's `clickhouse-files` service, while ClickHouse is stopped (it may run for a prune):
#
#   prune <data folder> [<kept name>...]   deletes every other snapshot
#   take <data folder> <name>
#   restore <data folder> <name>           leaves every snapshot in place
#
# A snapshot is `scry-snapshots/<name>` in the data folder. Its files share their blocks with the
# folder's, so it takes seconds, and only the room of the parts ClickHouse deletes after it.
set -euo pipefail
shopt -s dotglob extglob nullglob

# Copies the data folder `from` into the folder `to`. ClickHouse never writes to a finished part's
# files again (a mutation and `FREEZE` hard-link them too), so those are hard links. The rest are
# copies, since ClickHouse writes to some in place, such as a table's deduplication log.
copy_data() (
    from="$1" to="$2"
    cd "$from"
    cp --archive --link -- !(scry-snapshots) "$to"
    find !(scry-snapshots) -type f \
        \( ! -path 'store/*/*/*/*' -o -path 'store/*/*/deduplication_logs/*' \) -print0 \
        | xargs -0 cp --archive --parents --remove-destination --target-directory="$to" --
    # On disk before the snapshot gets its name, or `scry restore` calls the restore done.
    sync --file-system "$to"
)

command="$1" data="$2"
shift 2
snapshot="$data/scry-snapshots/${1:-}"

# A container outlives a killed `scry`, so the next one waits for it to end.
exec 9<"$data"
flock 9

case "$command" in
    prune)
        for snapshot in "$data"/scry-snapshots/*; do
            [[ " $* " == *" ${snapshot##*/} "* ]] || rm -rf -- "$snapshot"
        done
        ;;
    take)
        mkdir -p "$snapshot.partial"
        copy_data "$data" "$snapshot.partial"
        mv "$snapshot.partial" "$snapshot"
        ;;
    restore)
        # A missing or empty snapshot must not cost the install its working copy.
        [[ -d "$snapshot" && ! -L "$snapshot" ]]
        entries=("$snapshot"/*)
        (( ${#entries[@]} > 0 ))
        find "$data" -mindepth 1 -maxdepth 1 ! -name scry-snapshots -exec rm -rf -- {} +
        copy_data "$snapshot" "$data"
        ;;
    *)
        echo "unknown command $command" >&2
        exit 2
        ;;
esac
