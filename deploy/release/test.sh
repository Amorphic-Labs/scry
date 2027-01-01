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

echo "all dependency check tests passed"
