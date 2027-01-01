#!/usr/bin/env bash
# Tests the justfile's checks of what a release is made of, with stand-ins for `cargo` and `curl`, so
# nothing leaves this machine.
set -euo pipefail
repo="$(cd "$(dirname "$0")/../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin" "$work/state"
export PATH="$work/bin:$PATH" STATE="$work/state"

passes() { # passes <what> <command>...
    "${@:2}" >"$work/out" 2>&1 || { cat "$work/out"; echo "FAILED: $1"; exit 1; }
    echo "ok: $1"
}
refuses() { # refuses <what> <text it says> <command>...
    if "${@:3}" >"$work/out" 2>&1; then cat "$work/out"; echo "FAILED, it passed: $1"; exit 1; fi
    grep -qF -- "$2" "$work/out" || { cat "$work/out"; echo "FAILED, it didn't say \"$2\": $1"; exit 1; }
    echo "ok: $1"
}

# The justfile's dependency checks, in a folder of their own.
recipe() { just --justfile "$repo/justfile" --working-directory "$work/tree" "$@"; }
mkdir -p "$work/tree/web"
day() { date -u -d "$1" +%F; }
npm() { printf '# GHSA-dddd-eeee-ffff is fixed.\naudit:\n  ignore:\n    - GHSA-aaaa-bbbb-cccc%s\n' "$1" >"$work/tree/web/pnpm-workspace.yaml"; }
deny() { printf '[advisories]\nignore = [%s]\n' "$1" >"$work/tree/deny.toml"; }
deny "{ id = \"RUSTSEC-2026-0001\", expiry = \"$(day '90 days')\", reason = \"not reached\" }"
npm " # until $(day today): not reached"
passes "ignored advisories with a reason and a last day" recipe advisory-exceptions
npm ""
refuses "an npm advisory ignored for good" "lacks its last day or its reason" recipe advisory-exceptions
npm " # until $(day yesterday): not reached"
refuses "an npm advisory ignored past its last day" "last day has to be from" recipe advisory-exceptions
npm " # until $(day '91 days'): not reached"
refuses "an advisory ignored for more than 90 days" "last day has to be from" recipe advisory-exceptions
for list in 'audit: {ignore: [GHSA-aaaa-bbbb-cccc]}' $'auditConfig:\n  ignoreGhsas: ["ghsa-aaaa-bbbb-cccc"]'; do
    echo "$list" >"$work/tree/web/pnpm-workspace.yaml"
    refuses "the same as ${list%%:*}'s one-line list" "lacks its last day or its reason" recipe advisory-exceptions
done
: >"$work/tree/web/pnpm-workspace.yaml"
for entry in '"RUSTSEC-2026-0001"' '{id="RUSTSEC-2026-0001"}' '{ reason = "not reached", id = "RUSTSEC-2026-0001" }' \
    "{ id = \"RUSTSEC-2026-0001\", expiry = \"$(day today)\" }" '"yanked@1.0.0"'; do
    deny "$entry"
    refuses "a crate's advisory ignored as $entry" "lacks its last day or its reason" recipe advisory-exceptions
done
deny "{ reason = \"not reached\", expiry = \"$(day '91 days')\", id = \"RUSTSEC-2026-0001\" }"
refuses "a crate's advisory ignored for more than 90 days" "last day has to be from" recipe advisory-exceptions
deny '"'
refuses "a deny.toml that can't be read" "TOMLDecodeError" recipe advisory-exceptions

cat >"$work/bin/cargo" <<'STUB'
#!/usr/bin/env bash
[ "$1" != metadata ] || echo '{"packages":[{"name":"Old","version":"1.0.0","source":"registry+https://github.com/rust-lang/crates.io-index"},{"name":"new","version":"2.0.0","source":"registry+https://github.com/rust-lang/crates.io-index"},{"name":"scry-cli","version":"0.1.0","source":null}]}'
STUB
cat >"$work/bin/curl" <<'STUB'
#!/usr/bin/env bash
while [ $# -gt 0 ]; do if [ "$1" = --output-dir ]; then folder="$2"; fi; shift; done
[ "$(cat)" = 'url = https://index.crates.io/3/n/new
output = new
url = https://index.crates.io/3/o/old
output = old' ]
echo '{"name":"Old","vers":"1.0.0","pubtime":"2020-01-01T00:00:00Z"}' >"$folder/old"
{ echo '{"name":"new","vers":"1.0.0","pubtime":"2020-01-01T00:00:00Z"}'; cat "$STATE/new"; } >"$folder/new"
STUB
chmod +x "$work/bin/cargo" "$work/bin/curl"
published() { echo "{\"name\":\"new\",\"vers\":\"2.0.0\",\"pubtime\":\"$(date -u -d "$1" +%FT%TZ)\"}" >"$STATE/new"; }
published "8 days ago"
passes "crates older than a week" recipe crate-age
published "6 days ago"
refuses "a crate younger than a week" "new@2.0.0, published" recipe crate-age
passes "a young crate listed for its security fix" recipe young_crates="new@2.0.0" crate-age

git init -q "$work/tree" && cd "$work/tree" && mkdir supply-chain
list() { printf '[[exemptions.%s]]\nversion = "%s"\n\n' "$@" >supply-chain/config.toml; }
list serde 1.0.0 tokio 1.0.0
refuses "no main to compare the list with" "no origin/main" recipe crate-audits
git add -A && git -c user.name=test -c user.email=test@example.com commit -qm base && git update-ref refs/remotes/origin/main HEAD
list serde 2.0.0
passes "a list of unaudited crates that got shorter" recipe crate-audits
list serde 1.0.0 tokio 1.0.0 left-pad 1.0.0
refuses "a crate that joins the list of unaudited ones" "left-pad" recipe crate-audits
echo "all dependency check tests passed"
