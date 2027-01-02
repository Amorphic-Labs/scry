#!/usr/bin/env bash
# Tests the release scripts beside it, and the justfile's checks of ages, audits and ignored
# advisories, with stand-ins for `gh`, `cargo` and `curl`, so nothing leaves this machine.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)" repo="$(cd "$(dirname "$0")/../.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir "$work/bin"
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

# GitHub: one release, kept in $STATE as a draft or published, and its files. `broken`
# names a file whose upload fails, and `signed` the folder whose files carry a signature.
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
json() { local filter=. i; for ((i = 1; i < $#; i++)); do if [ "${!i}" = --jq ]; then i=$((i + 1)); filter="${!i}"; fi; done; jq -r "$filter"; }
release() { [ ! -e "$STATE/release" ] || cat "$STATE/release"; }
case "$1 $2" in
    "attestation verify") cmp -s "$3" "$STATE/signed/$(basename "$3")" && [[ " $* " = *" --source-ref refs/heads/main --deny-self-hosted-runners "* ]] || { echo "not signed"; exit 1; } ;;
    "run list") jq -n --arg c "$(cat "$STATE/ci")" '[{conclusion: $c}]' | json "$@" ;;
    "release list") release | jq -s . | json "$@" ;;
    "release view") jq -n --arg commit "$(cat "$STATE/commit")" --arg files "$(cd "$STATE/files" && sha256sum -- * 2>/dev/null)" \
        '{targetCommitish: $commit, assets: [$files | splits("\n") | select(. != "") | split("  ") | {digest: "sha256:\(.[0])", name: .[1]}]}' | json "$@" ;;
    "release create") echo "{\"tagName\":\"$3\",\"isDraft\":true}" >"$STATE/release"; echo "$GITHUB_SHA" >"$STATE/commit" ;;
    "release upload")
        if [ -e "$STATE/files/$(basename "$4")" ] || grep -qxF "$(basename "$4")" "$STATE/broken"; then echo "upload failed"; exit 1; fi
        cp "$4" "$STATE/files/" ;;
    "release edit") sed -i 's/true/false/' "$STATE/release" ;;
    "api "*/issues\?*) cat "$STATE/issues.json" | json "$@" ;;
    "api "*/actions/workflows/ci.yml/runs\?branch=main\&event=push\&per_page=100\&page=1) cat "$STATE/runs.json" ;;
    "api "*/actions/runs/*/attempts/1)
        run="${2%/attempts/1}"
        jq -n --argjson id "${run##*/}" '{$id, run_attempt: 1, status: "completed", conclusion: "failure"}' ;;
    "api "*/deployment-branch-policies) cat "$STATE/branches.json" ;;
    "api "*/environments/*) cat "$STATE/${2##*/}.json" ;;
    "api "*/contents/.github\?ref=*) jq -n --arg sha "$(cat "$STATE/workflows-${2##*=}")" '[{name: "workflows", $sha}]' | json "$@" ;;
    "api "*/matching-refs/*) echo '[]' | json "$@" ;;
    *) echo "gh stand-in: unknown $*" >&2; exit 1 ;;
esac
STUB
chmod +x "$work/bin/gh"
branches() { jq -n '{branch_policies: [$ARGS.positional[] | {name: ., type: "branch"}]}' --args "$@" >"$STATE/branches.json"; }
fresh() {
    rm -rf "$STATE"; mkdir -p "$STATE/files" "$STATE/signed"
    echo '[]' >"$STATE/issues.json"
    jq -n '{total_count: 50, workflow_runs: [range(50) | {id: ., run_attempt: 1, status: "completed", conclusion: "success"}]}' >"$STATE/runs.json"
    touch "$STATE/broken"; echo success >"$STATE/ci"
    echo same | tee "$STATE/workflows-main" >"$STATE/workflows-$GITHUB_SHA"
    branches main
    echo '{"protection_rules":[{"type":"required_reviewers"}],"can_admins_bypass":false}' >"$STATE/release.json"
}
# The tests go alike on a runner and here, in any locale.
unset GITHUB_ACTIONS GITHUB_STEP_SUMMARY
export LC_ALL=C GITHUB_SHA=0123456789abcdef GITHUB_REPOSITORY=someone/scry GITHUB_REF=refs/heads/main GITHUB_OUTPUT="$work/output" PUBLISH=true

# A checkout whose README names the version.
mkdir -p "$work/checkout/deploy/release"
cp "$here"/*.sh "$work/checkout/deploy/release/"
cp "$here/first_attempts.py" "$work/checkout/deploy/release/"
printf 'version = "1.2.3"\n' >"$work/checkout/Cargo.toml"
echo "https://example.com/scry/v1.2.3/llms-install.md" >"$work/checkout/README.md"
ready="$work/checkout/deploy/release/ready.sh"

fresh
passes "a commit that passed CI behind a guarded environment is ready" "$ready"
grep -qx "version=1.2.3" "$work/output"
sed -i '0,/"run_attempt": 1/s//"run_attempt": 2/' "$STATE/runs.json"
passes "49 passes and one passing rerun" "$ready"
sed -i '0,/"run_attempt": 1/s//"run_attempt": 2/' "$STATE/runs.json"
refuses "two passing reruns block publication" "48 of 50" "$ready"
passes "a dry run records the same first attempts" env PUBLISH=false "$ready"
grep -q "::warning::cannot verify 49" "$work/out"
rm "$STATE/runs.json"
refuses "unavailable history blocks publication" "::error::cannot verify 49" "$ready"
fresh
echo '[{"title":"Unsteady test: records a row","number":42}]' >"$STATE/issues.json"
refuses "an unsteady test blocks publication" "::error::open unsteady test issues: 42" "$ready"
passes "a dry run reports the blocking issue" env PUBLISH=false "$ready"
grep -q "::warning::open unsteady test issues: 42" "$work/out"
echo '[{"title":"Unsteady test: PR","pull_request":{},"number":8}]' >"$STATE/issues.json"
passes "a pull request with the same prefix does not block publication" "$ready"
rm "$STATE/issues.json"
refuses "failure to list issues blocks publication" "::error::cannot check open unsteady test issues" "$ready"
fresh
echo failure >"$STATE/ci"
refuses "a commit that failed CI" "::error::CI hasn't passed" "$ready"
passes "a dry run reports the same and goes on" env PUBLISH=false "$ready"
grep -q "::warning::CI hasn't passed" "$work/out"
fresh
refuses "a release from another branch" "comes from main" env GITHUB_REF=refs/heads/topic "$ready"
echo '{"tagName":"v1.2.3","isDraft":false}' >"$STATE/release"
refuses "a version that is out already" "already has a release" "$ready"
echo '{"tagName":"v1.2.3","isDraft":true}' >"$STATE/release"
refuses "a version whose draft is still there" "delete the draft" "$ready"
fresh
sed -i 's/"can_admins_bypass":false/"can_admins_bypass":true/' "$STATE/release.json"
refuses "an environment an administrator can skip" "let no administrator past" "$ready"
fresh
for names in '*' 'main topic' ''; do
    read -ra names <<<"$names"; branches "${names[@]}"
    refuses "an environment that lets in the branches '${names[*]}'" "accept main alone" "$ready"
done
echo '{"branch_policies":[{"name":"main","type":"tag"}]}' >"$STATE/branches.json"
refuses "an environment that lets in a tag named main" "accept main alone" "$ready"
fresh
echo '{"protection_rules":[],"can_admins_bypass":true}' >"$STATE/release.json"
refuses "an environment nobody guards" "need a maintainer's approval" "$ready"
rm "$STATE/release.json"
refuses "an environment that doesn't exist" "need a maintainer's approval" "$ready"

# Two kinds of builds, and the hashes each build's job reports of its own.
pack() { # pack <folder> <text of the binary> [component list]
    mkdir -p "$1"; echo "$2" >"$work/scry"; echo "${3:-list}" >"$1/scry.cdx.json"
    tar -c --mtime=@0 -C "$work" scry | gzip -n >"$1/$(basename "${1%-*}").tar.gz"
}
compare() { BUILT="${built:-$(cd "$work/builds" && sha256sum -- */*)}" "$here/compare.sh" "$work/builds" "$1"; }
for build in x86-github x86-blacksmith arm-github arm-blacksmith; do pack "$work/builds/$build" "${build%-*}"; done
passes "equal builds make one release folder" compare "$work/dist"
[ "$(cd "$work/dist" && echo *)" = "SHA256SUMS arm.tar.gz scry.cdx.json x86.tar.gz" ]
(cd "$work/dist" && sha256sum --quiet -c SHA256SUMS)
[ "$(cd "$work/dist" && sha256sum -- * && echo END)" = "$(sed '1,/^files<<END$/d' "$work/output")" ]
built="$(cd "$work/builds" && sha256sum -- */*)"
for build in arm-github arm-blacksmith; do pack "$work/builds/$build" "something else"; done
refuses "builds replaced after their jobs made them" "aren't the files its jobs built" compare "$work/other"
for build in arm-github arm-blacksmith; do pack "$work/builds/$build" arm; done
touch "$work/builds/arm-github/more"
refuses "a file added to a build" "aren't the files its jobs built" compare "$work/other"
rm -r "$work/builds"/arm-*
refuses "a build that is gone" "aren't the files its jobs built" compare "$work/other"
built=""
pack "$work/builds/arm-github" arm; pack "$work/builds/arm-blacksmith" "something else"
refuses "builds that differ" "two builds of" compare "$work/other"
for build in arm-github arm-blacksmith; do pack "$work/builds/$build" arm "another list"; done
refuses "a component list for each architecture" "two builds of" compare "$work/third"

# Publishing, and going on after a failure.
export VERSION=1.2.3
fresh
refuses "a file nobody signed" "not signed" "$here/publish.sh" "$work/dist"
[ ! -e "$STATE/release" ]
cp "$work/dist"/* "$STATE/signed/"
mv "$work/dist/arm.tar.gz" "$work/arm.tar.gz"
refuses "a folder that lacks a file" "arm.tar.gz: FAILED open" "$here/publish.sh" "$work/dist"
mv "$work/arm.tar.gz" "$work/dist/"
echo changed >"$STATE/workflows-main"
refuses "a commit whose workflows main has changed since" "RUNBOOK.md" env GITHUB_ACTIONS=true "$here/publish.sh" "$work/dist"
[ ! -e "$STATE/release" ]
echo x86.tar.gz >"$STATE/broken"
refuses "an upload that fails" "upload failed" "$here/publish.sh" "$work/dist"
grep -q '"isDraft":true' "$STATE/release"
: >"$STATE/broken"
passes "the maintainer's own run uploads the rest and publishes" "$here/publish.sh" "$work/dist"
grep -q '"isDraft":false' "$STATE/release" && diff -r "$work/dist" "$STATE/files"
passes "one run more changes nothing" env GITHUB_ACTIONS=true "$here/publish.sh" "$work/dist"
sed -i 's/false/true/' "$STATE/release"; echo changed >"$STATE/files/SHA256SUMS"
refuses "a draft that holds another file" "upload failed" "$here/publish.sh" "$work/dist"
grep -q '"isDraft":true' "$STATE/release"
echo fedcba >"$STATE/commit"
refuses "a draft of another commit" "in the way" "$here/publish.sh" "$work/dist"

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

# What a release promised, in a checkout that is its own origin.
cd "$work/checkout" && git init -q && git remote add origin "file://$work/checkout"
commit() { git add -A && git -c user.name=test -c user.email=test@example.com commit -q --allow-empty -m "$1"; }
promised="deploy/release/promised.sh"
commit base
passes "nothing to keep before the first release" "$promised"
git tag v1.2.3-alpha.1 && git tag v1.2.2
passes "a release that promised nothing" "$promised"
grep -q "^v1.2.3-alpha.1 promises nothing" "$work/out"
keys=crates/cli/promised/config-keys.txt
mkdir -p "${keys%/*}" && printf 'server.host\nserver.port\n' >"$keys"
commit promise && git tag -f v1.2.3-alpha.1 >/dev/null
printf 'server.host\nserver.idle\nserver.port\n' >"$keys"
passes "a key added since" "$promised"
printf 'server.idle\nserver.port\n' >"$keys"
refuses "a promised key that is gone" "server.host" "$promised"
commit "drop a key" && git clone -q --depth 1 "file://$work/checkout" "$work/shallow"
refuses "the same in CI's shallow checkout" "server.host" "$work/shallow/$promised"
rm -r "${keys%/*}"
refuses "a promised file that is gone" "server.port" "$promised"
echo 'version = "1.3.0"' >Cargo.toml
passes "the same with a new minor version" "$promised"
echo "all release tests passed"
