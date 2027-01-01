#!/usr/bin/env bash
# Prints a release's component list, a CycloneDX SBOM: the crates `scry` is built from, as Cargo.lock
# pins them, and the npm packages the web app depends on, as web/pnpm-lock.yaml does. Each half comes
# from its own ecosystem's tool, since none we tried reads both lockfiles: Syft stops after the first
# of the YAML documents pnpm writes. Run it after the web build. Its one date is the commit's, so the
# same commit always gives the same bytes.
set -euo pipefail
cd "$(dirname "$0")/../.."

# cargo-cyclonedx writes its file beside every crate of the workspace.
file=component-list.tmp
trap 'find crates -name "$file.json" -delete' EXIT
cargo cyclonedx --quiet --manifest-path crates/cli/Cargo.toml --format json --spec-version 1.6 --target all --override-filename "$file"

# For the app alone: over the whole workspace, pnpm names @scry/api's dependencies in only some runs.
# The optional packages are left out: they are build tools and type declarations, and some are programs
# for one kind of machine, so an arm64 machine would make another list. The app ships none of them, and
# the script fails should it ever ship one.
(cd web && pnpm --filter @scry/app sbom --prod --no-optional --sbom-format cyclonedx --sbom-spec-version 1.6) |
    jq --slurpfile crates "crates/cli/$file.json" --slurpfile shipped web/apps/app/dist/client/licenses.json --arg folder "path+file://$PWD" \
        --argjson time "${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}" '
    [$crates[0], .] as $halves
    | ($halves | map(.metadata.component | del(.components))) as $roots
    | ($roots[0].version) as $version
    | {
        bomFormat: "CycloneDX",
        specVersion: "1.6",
        version: 1,
        metadata: {
          timestamp: ($time | todate),
          component: {type: "application", "bom-ref": "scry", name: "scry", $version}
        },
        components: ($roots + ($halves | map(.components[])) | map(del(.author, .authors)) | sort_by(."bom-ref")),
        dependencies: ([{ref: "scry", dependsOn: ($roots | map(."bom-ref"))}] + ($halves | map(.dependencies[])) | map(.dependsOn |= (. // [] | sort)) | sort_by(.ref))
      }
    # A half that came out empty would otherwise pass as a short list.
    | if ($halves | all(.components | length > 50)) then . else error("a lockfile gave no components") end
    | ([$shipped[0][] | "\(.name)@\(.version)"] - [.components[] | "\([.group // empty, .name] | join("/"))@\(.version)"]) as $missing
    | if $missing == [] then . else error("the list lacks packages the app ships: \($missing)") end
    # The crates of this repository are named by the folder they were built in.
    | walk(if type == "string" and startswith($folder) then "path+file:///scry" + ltrimstr($folder) else . end)'
