#!/usr/bin/env bash
# Prints THIRD_PARTY_LICENSES: the licence notices of everything a release binary holds that scry's
# authors didn't write. Run it after the web build, whose licenses.json lists the npm packages the
# bundle's scripts came from. A crate or npm package fails it unless deny.toml accepts its licence.
# One that ships no licence text takes the one in deploy/licenses/, and the script fails when that is
# missing too. With the argument `web` it prints the web app's packages alone, so `just web-check`
# finds a new one's licence missing or not accepted without a build of the crates.
set -euo pipefail
cd "$(dirname "$0")/.."
export LC_ALL=C # sorts alike on every machine

app=web/apps/app
rule="$(printf '=%.0s' {1..80})"

# Prints the file `$2` under the heading `$1`.
notice() { printf '%s\n%s\n\n' "$rule" "$1"; cat "$2"; printf '\n'; }

# deploy/licenses/ as one JSON object, each file's text by its name.
texts="$(for file in deploy/licenses/*; do jq -Rs --arg name "$(basename "$file")" '{$name: .}' "$file"; done | jq -s add)"
# Prints each `{heading, text, name}` of standard input; `name` is the file of deploy/licenses/ that
# stands in for a missing text. One run of the filter reads them all (`-n`, `inputs`): run once for
# each, jq would exit with the last one's status, whatever an earlier one's error.
notices() {
    jq -nr --arg rule "$rule" --argjson texts "$texts" '
        inputs | (.text // $texts[.name] // error("no licence text for \(.heading): add it as deploy/licenses/\(.name)")) as $text
        | "\($rule)\n\(.heading)\n\n\($text)\n"'
}

# The licences deny.toml accepts, as a JSON list, which TOML reads too.
accepted="$(sed -n '/^allow = \[/,/^\]/p' deny.toml | grep -o '"[^"]*"' | jq -sc .)"

echo "scry is under the Apache License 2.0 (LICENSE). Its binary also holds the software below, each part"
echo "under its own licence."
echo

# The web app's packages, then those its stylesheet imports, fonts among them. A package's licence has
# to be on the list as written: an expression such as `MIT OR Apache-2.0`, which none has today, fails.
# The filter reads them all in one run, as `notices` does and for its reason.
{
    jq '.[]' "$app/dist/client/licenses.json"
    sed -nE 's/^@import "((@[^/"]+\/)?[^/"]+).*/\1/p' "$app/src/styles.css" | sort -u | while read -r package; do
        jq --rawfile text "$(echo "$app/node_modules/$package/LICENSE"*)" '{name, version, identifier: .license, $text}' \
            "$app/node_modules/$package/package.json"
    done
} | jq -n --argjson accepted "$accepted" 'inputs
    | "\(.name) \(.version) (\(.identifier // "no licence named"))" as $heading
    | if IN(.identifier; $accepted[]) then {$heading, text, name}
      else error("\($heading) is under no licence that deny.toml accepts") end' | notices
notice "Apache ECharts' NOTICE" "$app/node_modules/echarts/NOTICE"
notice "d3, in Apache ECharts" "$app/node_modules/echarts/licenses/LICENSE-d3"

if [ "${1:-}" = web ]; then exit; fi

# The crates. cargo-about fills in a licence's standard text for the crates that ship none, and then
# names no source file. The Apache licence's standard text is the whole notice; any other lacks the
# copyright line, so it counts as missing, for each of its crates.
crates="$(cargo about generate --locked --fail --manifest-path crates/cli/Cargo.toml --format json \
    --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl \
    --config <(
        echo "accepted = $accepted"
        echo 'private = { ignore = true }'
        echo 'ignore-build-dependencies = true'
        echo 'ignore-dev-dependencies = true'
    ))"
jq '.licenses[]
    | .name as $license
    | def entry(crates; text): {
        heading: ("\($license), for:" + ([crates | "\n  \(.name) \(.version) \(.repository // "")"] | add)),
        text: text,
        name: ([crates][0] | .repository // .name | split("/") | last)
      };
    if .source_path or .id == "Apache-2.0" then entry(.used_by[].crate; .text)
    else .used_by[].crate | entry(.; null) end' <<<"$crates" | notices

# What the crates' own licences leave out: the standard library, the C code zig links from the
# sources it ships, and the allocator its crate wraps.
printf '%s\n%s\n\n' "$rule" "The Rust standard library, under the Apache License 2.0, printed above"
zig="$(zig env | sed -n 's/^ *\.lib_dir = "\(.*\)",$/\1/p')"
notice "musl" "$zig/libc/musl/COPYRIGHT"
notice "LLVM's libunwind" "$zig/libunwind/LICENSE.TXT"
notice "Zig's runtime library" "$zig/../LICENSE"
jemalloc="$(jq -r '.crates[].package | select(.name == "tikv-jemalloc-sys") | .manifest_path' <<<"$crates")"
notice "jemalloc" "$(dirname "$jemalloc")/jemalloc/COPYING"

# Vendored data, the components and product marks copied into the web app, and the projects some of
# the Claude Code transcript rules follow.
notice "gitleaks' secret rules" crates/sanitizer/rules/LICENSE-gitleaks
notice "genai-prices' price data" crates/count/prices/LICENSE-genai-prices
notice "shadcn/ui" deploy/licenses/shadcn
notice "T3 Code's product marks" deploy/licenses/t3code
notice "agentsview" deploy/licenses/agentsview
notice "ccusage" deploy/licenses/ccusage
