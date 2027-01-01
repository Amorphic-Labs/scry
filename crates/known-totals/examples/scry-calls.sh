#!/usr/bin/env bash
# Prints the rows of scry-calls.sql for every session, a slice of them at a time: a large install's
# calls don't fit under query.sh's memory cap together. Takes query.sh's variables.
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"
slices=16
queries="$(mktemp -d)"
trap 'rm -r "$queries"' EXIT
for ((slice = 0; slice < slices; slice++)); do
    sed "s/{slice}/$slice/; s/{slices}/$slices/" "$here/scry-calls.sql" > "$queries/$slice.sql"
done
# The queries have no window.
"$here/../../../deploy/data-health/query.sh" 0 0 0 "$queries"/*.sql
