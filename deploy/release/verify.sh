#!/usr/bin/env bash
# verify.sh <file>...: checks that scry's release workflow signed each file, on main and on GitHub's
# own runners. Anyone can run the same `gh` line on a downloaded file. In the workflow, which sets
# GITHUB_SHA, the file also has to come from that commit.
set -euo pipefail
repo=Amorphic-Labs/scry
[ $# -gt 0 ] || { echo "name the files to verify"; exit 1; }
for file in "$@"; do
    gh attestation verify "$file" --repo "$repo" --signer-workflow "$repo/.github/workflows/release.yml" \
        --source-ref refs/heads/main --deny-self-hosted-runners ${GITHUB_SHA:+--source-digest "$GITHUB_SHA"}
done
