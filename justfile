# The only place commands are declared. Run `just --list` for the recipes.

set shell := ["bash", "-euo", "pipefail", "-c"]

# Warnings fail locally the same way they fail in CI.
export CARGO_BUILD_WARNINGS := "deny"

# Where secrets.env and other generated files live.
state_dir := env("XDG_STATE_HOME", env("HOME") / ".local/state") / "scry"
# The dev stores' secrets.env and lock; `scry` reads the same file as a worktree.
dev_dir := state_dir / "dev"
# The keys of secrets.env, each a generated password; `scry` reads the same set.
secret_keys := "SCRY_CLICKHOUSE_PASSWORD SCRY_POSTGRES_PASSWORD SCRY_CLICKHOUSE_READER_PASSWORD SCRY_CLICKHOUSE_FEATURE_PASSWORD SCRY_POSTGRES_FEATURE_PASSWORD SCRY_SIGN_IN_KEY"
# The dev stores' compose project. compose.dev.yaml gives them their own ports and network, and
# settings for many worktrees' tests at once. Compose requires the collector's token for every
# command, even one that leaves the collector alone, so the stores' commands get a placeholder.
dev_compose := "SCRY_COLLECTOR_TOKEN=unused docker compose -f deploy/compose.yaml -f deploy/compose.dev.yaml --project-name scry-dev --env-file " + quote(dev_dir / "secrets.env")

# The target `build-release` builds: this machine's architecture, statically linked with musl.
release_target := arch() + "-unknown-linux-musl"

# The dev stores' loopback ports, which the tests and raw-sample connect to; off the install's
# 8123, 9000 and 5432. deploy/compose.dev.yaml publishes the same, and `scry` gives a worktree
# the same (`StoresConfig::DEV`).
export SCRY_CLICKHOUSE_PORT := "18123"
export SCRY_CLICKHOUSE_NATIVE_PORT := "19000"
export SCRY_POSTGRES_PORT := "15432"

# Vite+ is told never to manage hooks: its dispatcher would set core.hooksPath, and git would then
# skip the pre-commit hook.
# Install the pinned tools, the pre-commit hook and the web dependencies.
setup:
    mise install
    prek install --allow-missing-config
    cd web && vp hooks disable && vp install --frozen-lockfile

# Hooks, then the Rust and web checks and tests; CI's stores job adds `test-int-all` and
# `test-e2e`.
# Run everything CI's rust and web jobs run.
check: hooks rust-check web-check

# The checks that cover what the branch changes since its merge base with origin/main, uncommitted
# and untracked files included, for checking a whole branch locally.
# Web: `web-check` when a file under web/ changed; every package reaches the
# app, which depends on the rest, so a changed-package filter (pnpm's `...[<base>]`) would select
# the whole workspace anyway. Rust: formatting over the workspace, then the lints, docs and unit
# tests of each changed crate and of every crate that depends on it, and their integration tests
# through `test-int-all`. A workspace file (Cargo.toml, Cargo.lock, the toolchain, or the clippy,
# deny or nextest config) selects every crate and adds the dependency policy and unused-dependency
# checks. deploy/ counts as scry-cli's, and the OpenAPI document and the agent plugin's files as
# scry-server's, since they compile those files in (crates/cli/src/files.rs,
# crates/server/tests/openapi.rs, crates/server/src/mcp/tools.rs). A change to the data-health
# scorecard, to the ClickHouse migrations its queries read, or to the OpenAPI document its stand-in
# API checks reads against (deploy/data-health/test/bin/curl), also runs `test-data-health`. The
# end-to-end tests run in CI. Changes the hooks alone cover, such as docs, run nothing. The orphan-snapshot
# check runs in CI only: it reads every crate's snapshots, so it can't be scoped to some. A shebang
# recipe, since the crate selection is a multi-line jq program.
# Check what the branch changes.
check-changed:
    #!/usr/bin/env bash
    set -euo pipefail
    base="$(git merge-base origin/main HEAD)"
    changed="$({ git diff --name-only "$base"; git ls-files --others --exclude-standard; } | sort -u)"
    metadata="$(cargo metadata --no-deps --format-version 1 --locked)"
    workspace=""
    if grep -qxE 'Cargo\.(toml|lock)|rust-toolchain\.toml|(clippy|deny)\.toml|\.config/nextest\.toml|supply-chain/.*' <<<"$changed"; then
        workspace=1
        crates="$(jq -r '.packages[].name' <<<"$metadata")"
    else
        crates="$(jq -r --arg changed "$changed" '
            (.workspace_root + "/") as $root
            | [.packages[] | {name, dir: (.manifest_path | ltrimstr($root) | rtrimstr("Cargo.toml")),
                uses: [.dependencies[] | select(.path and .kind != "dev") | .name],
                tests_use: [.dependencies[] | select(.path and .kind == "dev") | .name]}] as $crates
            | def users($edge): . as $selected | [$crates[] | select(any(.[$edge][]; IN($selected[]))) | .name];
            [$changed | splits("\n")
                | if startswith("deploy/") then "crates/cli/"
                  elif . == "web/packages/api/openapi.json" or startswith("plugins/")
                    or startswith(".claude-plugin/") then "crates/server/" else . end
                | . as $file | [$crates[] | select(.dir as $dir | $file | startswith($dir))]
                | max_by(.dir | length) // empty | .name] | unique
            # Every crate that builds on a changed one, then each whose tests use one of those.
            | until(users("uses") - . == []; . + users("uses") | unique)
            | . + users("tests_use") | unique | .[]' <<<"$metadata")"
    fi
    if grep -q '^web/' <<<"$changed"; then just web-check; fi
    if grep -qE '^(deploy/data-health/|crates/store/migrations/clickhouse/|web/packages/api/openapi\.json$)' <<<"$changed"; then just test-data-health; fi
    if [ -z "$crates" ]; then exit 0; fi
    echo "crates:" $crates
    packages=(); for crate in $crates; do packages+=(-p "$crate"); done
    cargo fmt --all --check
    just lints-inherited
    cargo clippy --locked --all-targets "${packages[@]}"
    RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --locked "${packages[@]}"
    if [ -n "$workspace" ]; then just rust-dependencies; fi
    cargo nextest run --locked "${packages[@]}" --no-tests=pass
    just test-int-all $crates

# Every pre-commit hook on every tracked file, plus a secret scan of every tracked file
# (the hook scans staged changes only), and that every raw-sample query carries a memory cap.
# rust-check and web-check cover formatting.
# Run every pre-commit hook and a secret scan over all tracked files.
hooks:
    python3 -B tools/test_steady.py
    SKIP=cargo-fmt,vp-check,betterleaks prek run --all-files
    git ls-files -z | while IFS= read -r -d '' f; do if [ -e "$f" ]; then printf '%s\0' "$f"; fi; done | xargs -0 betterleaks dir --no-banner --redact
    recipe="$(just --show raw-sample)"; curls="$(grep 'curl ' <<<"$recipe")" || { echo "raw-sample: no curl query to check"; exit 1; }; status=0; grep -v 'max_memory_usage=' <<<"$curls" || status=$?; [ "$status" = 1 ] || { echo "raw-sample: a query without max_memory_usage, the cap that keeps a copy from starving either server's other queries"; exit 1; }

# Rust: format, lints, docs, dependencies, tests and snapshots.
# clippy's --locked already fails a stale lockfile; `cargo insta test` can't pass it on.
# Integration tests are #[ignore]d and run with `just test-int`. The release build runs on main
# only, in the build-binary workflow.
# Run everything CI's rust job runs.
rust-check:
    cargo fmt --all --check
    cargo clippy --workspace --all-targets --locked
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --locked
    just rust-dependencies
    just promised
    just lints-inherited
    cargo insta test --workspace --test-runner nextest --unreferenced reject --check

# The dependency policy (deny.toml), unused dependencies, and what each crate in Cargo.lock has to
# be before it builds: a week old, and audited or listed as not.
# Check the crates scry depends on.
rust-dependencies: advisory-exceptions crate-age crate-audits
    cargo deny --locked check
    cargo shear --locked

# Both lockfiles against the published advisories, as the daily Advisories workflow and a release look
# them up. `rust-check` and `web-check` each look up their own.
# Check the crates and npm packages for known vulnerabilities.
advisories: advisory-exceptions
    status=0; cargo deny --locked check advisories || status=1; (cd web && pnpm audit) || status=1; exit "$status"

# An ignored advisory names its reason and its last day, at most 90 days ahead. cargo-deny ends its
# own on that day (deny.toml's `expiry`). pnpm can't, so each line of web/pnpm-workspace.yaml that
# names an advisory, other than in a comment, ends in `# until <date>: <reason>`, and fails here from
# the day after.
# Check that every ignored advisory has a reason and a last day.
[private]
advisory-exceptions:
    today="$(date -u +%F)"; latest="$(date -u -d '90 days' +%F)"; \
    { python3 -c 'import json, tomllib; print(json.dumps(tomllib.load(open("deny.toml", "rb"))))' \
        | jq -r '.advisories.ignore // [] | .[] | "\((objects | select(.reason // "" != "") | .expiry) // "none")\t\(tojson)"'; \
      sed -nE '/^[^#]*GHSA-/I{s/^/none\t/; s/^none\t(.*# until ([0-9-]+): [^ ].*)$/\2\t\1/; p}' web/pnpm-workspace.yaml; \
    } | while IFS=$'\t' read -r day entry; do \
        [[ "$day" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}$ ]] || { echo "an ignored advisory lacks its last day or its reason: $entry"; exit 1; }; \
        [[ ! "$day" < "$today" && ! "$day" > "$latest" ]] || { echo "an ignored advisory's last day has to be from $today to $latest: $entry"; exit 1; }; \
    done

# Exact versions, as `name@version`, that a security fix needs before they are a week old, each with
# the advisory it closes in a comment here. `cargo update` takes one under
# `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`.
young_crates := ""

# Cargo leaves a version that Cargo.lock already holds alone, whatever its age, so this asks the
# crates.io index when each was published. pnpm checks web/pnpm-lock.yaml itself on every install.
# Check that no crate in Cargo.lock is younger than a week.
[private]
crate-age:
    folder="$(mktemp -d)"; trap 'rm -r "$folder"' EXIT; \
    locked="$(cargo metadata --locked --format-version 1 | jq -c '[.packages[] | select(.source == "registry+https://github.com/rust-lang/crates.io-index") | {name, version}]')"; \
    jq -r '[.[].name | ascii_downcase] | unique[] \
        | (if length < 3 then "\(length)" elif length == 3 then "3/\(.[:1])" else "\(.[:2])/\(.[2:4])" end) as $folder \
        | "url = https://index.crates.io/\($folder)/\(.)\noutput = \(.)"' <<<"$locked" \
        | curl -sS --fail --retry 3 --parallel --output-dir "$folder" --config -; \
    young="$(cat "$folder"/* | jq -rn --argjson locked "$locked" --arg allowed "{{young_crates}}" ' \
        (now - 7 * 86400) as $week_ago | ([inputs | {"\(.name)@\(.vers)": .pubtime}] | add) as $published \
        | $locked[] | "\(.name)@\(.version)" | select(($published[.] | fromdate) > $week_ago and (IN($allowed | splits(" +")) | not)) \
        | "\(.), published \($published[.])"')"; \
    [ -z "$young" ] || { echo "Cargo.lock holds versions younger than a week:"; echo "$young"; echo "take an older one with \`cargo update -p <crate> --precise <version>\`, or list a security fix in the justfile's young_crates"; exit 1; }

# Each crate is audited by Mozilla, Google or the Bytecode Alliance, whose lists cargo-vet reads, or
# by us (supply-chain/audits.toml), or it is one of the crates nobody had audited when the list in
# supply-chain/config.toml was made. No crate joins that list, so it only gets shorter; a listed
# crate's new version takes the old one's place with `cargo vet regenerate exemptions`.
# Check that every crate is audited, or was listed as not from the start.
[private]
crate-audits:
    cargo vet --locked
    git rev-parse -q --verify origin/main >/dev/null || { echo "no origin/main to compare supply-chain/config.toml with: run \`git fetch origin main\`"; exit 1; }
    listed() { sed -n 's/^\[\[exemptions\.\(.*\)\]\]$/\1/p' | sort -u; }; \
    if before="$(git show origin/main:supply-chain/config.toml 2>/dev/null)"; then \
        added="$(comm -13 <(listed <<<"$before") <(listed < supply-chain/config.toml))"; \
        [ -z "$added" ] || { echo "crates newly listed as not audited in supply-chain/config.toml:" $added; echo "read each with \`cargo vet inspect <crate> <version>\` and record it with \`cargo vet certify\`, or do without it"; exit 1; }; \
    fi

# Web: build first, which regenerates the route tree, so the type check never reads a stale one;
# the prerendered SPA shell showing the pending page, not an empty body, until the bundle loads;
# format, lint and type check (tsrs); unused files, exports and dependencies
# (knip); the packages' advisories, and the licences of those the app ships; the generated client
# current and type-checked under the strict tsconfig; tests, under an English locale, since the app
# formats with the default locale and the tests assert English.
# Run everything CI's web job runs.
[working-directory: 'web']
web-check:
    vp run -r build
    grep -qF '<output>Loading…</output>' apps/app/dist/client/_shell.html || { echo "the SPA shell lacks RoutePending's <output>Loading…</output>: check getRouter's defaultPendingComponent and route-pending.tsx"; exit 1; }
    ! grep -qE '[0-9]{13}' apps/app/dist/client/_shell.html || { echo "the SPA shell holds a time, so no two builds are alike: check the prerender step in apps/app/vite.config.ts"; exit 1; }
    git diff --quiet -- apps/app/src/routeTree.gen.ts || { echo "the route tree changed: stage or commit apps/app/src/routeTree.gen.ts"; exit 1; }
    vp check
    pnpm exec knip
    pnpm audit
    ../deploy/third-party-licenses.sh web >/dev/null
    vp run @scry/api#generate >/dev/null && test -z "$(git status --porcelain -- packages/api/src/generated)" || { echo "the generated client is stale: run just openapi"; exit 1; }
    pnpm exec tsrs -p packages/api/tsconfig.json
    LC_ALL=en_US.UTF-8 vp test run --passWithNoTests ${CI:+--reporter=default --reporter=junit --outputFile.junit=tests.xml}

# Load every route in Chromium on the synthetic data sets at phone, laptop and desktop widths, as
# CI's browser job does, against the static build. The first run downloads Chromium's headless shell
# into Playwright's cache; CI also installs its system packages.
[working-directory: 'web/apps/app']
web-browser shard='1/1':
    pnpm exec playwright install ${CI:+--with-deps} --only-shell chromium
    pnpm run build
    if command -v portless >/dev/null; then portless run --name scry-browser pnpm exec playwright test --shard={{quote(shard)}}; else PLAYWRIGHT_JUNIT_OUTPUT_FILE="$PWD/tests.xml" LD_PRELOAD="${BROWSER_CLOCK:-}" pnpm exec playwright test --shard={{quote(shard)}} --reporter=list,github,junit ${SHUFFLE_SEED:+--shuffle="$SHUFFLE_SEED"}; fi

# Apply formatter and lint autofixes. Leftover warnings must not block fixes; rust-check denies them.
fix: fix-web
    CARGO_BUILD_WARNINGS=warn cargo clippy --workspace --all-targets --locked --fix --allow-dirty
    cargo fmt --all

# Apply web formatter and lint autofixes (also the pre-commit hook for web/), then fail on unused
# files, exports and dependencies (knip), as CI's web job does.
# Format and lint the web workspace with fixes, then report unused code.
[working-directory: 'web']
fix-web:
    vp check --fix
    pnpm exec knip

# Run the tests for one crate (`just test scry-schema`) or a web path (`just test web/apps/app`),
# web tests under the English locale web-check uses.
# Run the tests of one crate or one web path.
test target:
    if [[ "{{target}}" == web/* ]]; then [ -e "{{target}}" ] || { echo "{{target}}: no such path"; exit 1; }; cd web && LC_ALL=en_US.UTF-8 vp test run --passWithNoTests "${PWD%/web}/{{target}}"; else cargo nextest run --locked -p "{{target}}" --no-tests=pass; fi

# Run one crate's integration tests against the dev stores (`just test-int scry-store`).
# They are #[ignore = "needs the services"]; each test uses this worktree's `_test` databases.
# Run one crate's integration tests against the dev stores.
test-int crate: services-up sweep-leftover-databases
    set -a; . "{{dev_dir}}/secrets.env"; set +a; SCRY_WORKTREE="$(basename "$PWD")" cargo nextest run --locked -p "{{crate}}" --run-ignored only --no-tests=pass

# Every crate's integration tests, or the named crates' (`check-changed` names them), in one
# nextest run, so a new feature, harness or connector crate's tests run in CI with no change to the
# workflow, and one crate's slow tests overlap the others'. The run keeps going after a test fails,
# locally as in CI, and fails if any did. A crate that fails to build stops the run; CI's rust job
# builds every test target and reports it. The end-to-end tests run in `test-e2e`. With no crates
# named, as CI's stores job runs it, the data-health scorecard's tests run too, so a migration that
# breaks one of its queries fails CI.
# Run every crate's integration tests, or the named crates', against the dev stores.
test-int-all *crates: services-up sweep-leftover-databases
    set -a; . "{{dev_dir}}/secrets.env"; set +a; export SCRY_WORKTREE="$(basename "$PWD")"; \
    packages=(--workspace); crates="{{crates}}"; [ -z "$crates" ] || { packages=(); for crate in $crates; do packages+=(-p "$crate"); done; }; \
    cargo nextest run ${SHUFFLE_CONFIG:+--config-file "$SHUFFLE_CONFIG"} --locked "${packages[@]}" --run-ignored only --no-tests=pass --no-fail-fast -E 'not binary(e2e)'; \
    [ -n "$crates" ] || just test-data-health

# The end-to-end test and the `scry up` smoke test: each runs `scry up` as a worktree of its own
# (`<slug>-e2e`, `<slug>-smoke`) against the dev stores, and deletes its data at the end.
# Run the end-to-end tests.
test-e2e: services-up sweep-leftover-databases
    set -a; . "{{dev_dir}}/secrets.env"; set +a; SCRY_WORKTREE="$(basename "$PWD")" cargo nextest run ${SHUFFLE_CONFIG:+--config-file "$SHUFFLE_CONFIG"} --locked -p scry-cli --test e2e --run-ignored only

# A fresh GitHub runner per release: restore uses the install's own volumes.
test-upgrade tag:
    #!/usr/bin/env bash
    set -euo pipefail
    test "${GITHUB_ACTIONS:-}" = true
    tag={{quote(tag)}}
    digest="$(awk -v tag="$tag" '$1 == tag { print $2 }' tools/upgrade-releases.tsv)"
    [[ "$digest" =~ ^[a-f0-9]{64}$ ]]
    mkdir -p .context
    export XDG_STATE_HOME="$PWD/.context/state"
    archive=scry-x86_64-unknown-linux-musl.tar.gz
    curl -fsSL --max-time 120 "https://github.com/Amorphic-Labs/scry/releases/download/$tag/$archive" -o ".context/$archive"
    printf '%s  %s\n' "$digest" ".context/$archive" | sha256sum -c -
    tar -xzf ".context/$archive" -C .context scry
    git fetch -q --depth 1 --no-tags origin "refs/tags/$tag"
    git diff --name-only --diff-filter=A FETCH_HEAD HEAD -- 'crates/**/migrations/*.sql' 'crates/store/migrations/**/*.sql' >.context/migrations
    (cd web/apps/app && pnpm run build && pnpm exec playwright install --with-deps --only-shell chromium)
    cargo build --locked -p scry-cli --bin scry --example upgrade-history
    just services-up
    node tools/upgrade.mjs "$tag"

# Start the dev stores: ClickHouse and Postgres for every worktree and test, apart from the
# install's (compose project `scry-dev`, on their own ports, network and volumes), creating their
# secrets.env on the first start. Refuses when the volumes exist without it. A secrets.env written
# before a key existed gets its password appended. A lock in the dev folder (flock, from util-linux:
# developing scry is Linux-only for now) makes concurrent runs write the file and run compose one
# at a time. Running stores are never recreated: worktrees on other branches would each recreate
# them with their own settings and fail each other's running tests. The recipe says when a running
# store's settings differ from this checkout's; apply a change by rerunning the compose command
# under the lock with `--force-recreate <store>` in place of `--no-recreate clickhouse postgres`.
# Start the dev stores, ClickHouse and Postgres.
services-up:
    mkdir -p "{{dev_dir}}" && chmod 700 "{{dev_dir}}"
    exec 9>"{{dev_dir}}/stores.lock"; flock 9; \
    if [ ! -f "{{dev_dir}}/secrets.env" ] && docker volume inspect scry-dev_postgres-data >/dev/null 2>&1; then echo "the dev store volumes exist but {{dev_dir}}/secrets.env doesn't: restore it, or remove the volumes"; exit 1; fi; \
    (umask 077 && touch "{{dev_dir}}/secrets.env"); \
    for key in {{secret_keys}}; do grep -q "^$key=" "{{dev_dir}}/secrets.env" || printf '%s=%s\n' "$key" "$(openssl rand -hex 24)" >> "{{dev_dir}}/secrets.env"; done; \
    {{dev_compose}} up -d --wait --no-recreate clickhouse postgres; \
    for store in clickhouse postgres; do \
        want="$({{dev_compose}} config --hash "$store" | cut -d' ' -f2)"; \
        have="$(docker inspect -f '{{{{index .Config.Labels "com.docker.compose.config-hash"}}' "scry-dev-$store-1")"; \
        [ "$want" = "$have" ] || echo "the dev $store runs other settings than this checkout's deploy/compose.yaml and deploy/compose.dev.yaml; recreating it applies them (see the services-up comment in the justfile)"; \
    done

# Drop the databases tests made for themselves (`DedicatedDatabase`) and left in the dev stores
# when a run was killed, of any worktree, and both databases of each site of a worktree `git
# worktree list` no longer shows, once made over an hour ago,
# unless a store connection or query is open on them or another sweep is running (`plan_sweep`;
# `just sweep-leftover-databases --dry-run` lists them and drops nothing). The example reads `git
# worktree list` itself and drops nothing where git can't list them, as in a copy of a checkout
# without its `.git`, so a live worktree's own test databases always stay; it says why and the tests
# still run. Every integration-test recipe and `worktree-prune` run it first.
[private]
sweep-leftover-databases *flags: services-up
    set -a; . "{{dev_dir}}/secrets.env"; set +a; \
    cargo run --locked -q -p scry-store --example sweep_leftover_databases -- {{flags}}

# Stop the dev stores; their data stays. Other worktrees use them too.
services-down:
    {{dev_compose}} stop clickhouse postgres

# CI's stores job runs it on failure. Each command may fail without failing the recipe, and
# `sudo -n` never waits for a password.
# Explain a crashed dev store: whether either was OOM-killed, Postgres's whole log and the kernel's OOM lines.
services-report:
    -docker inspect -f '{{{{.Name}} {{{{.State.Status}} OOMKilled={{{{.State.OOMKilled}}' scry-dev-postgres-1 scry-dev-clickhouse-1
    -docker logs scry-dev-postgres-1
    -sudo -n dmesg | grep -iE 'out of memory|oom-kill|killed process'

# Every crate's Cargo.toml inherits the workspace lints.
[private]
lints-inherited:
    cargo metadata --no-deps --format-version 1 --locked | jq -r '.packages[].manifest_path' | while read -r f; do grep -qx 'workspace = true' <(sed -n '/^\[lints\]/,/^\[/p' "$f") || { echo "$f: add [lints] workspace = true"; exit 1; }; done

# Run Clippy on one crate (`just clippy scry-schema`); warnings fail as in rust-check.
clippy crate:
    cargo clippy --locked -p "{{crate}}" --all-targets

# The same test, run without the variable by `test scry-cli`, fails when the file is stale.
# Rewrite the list of config.toml's keys, which scry promises to keep.
write-promised:
    SCRY_WRITE_PROMISED=1 cargo nextest run --locked -p scry-cli -E 'test(the_promised_keys_are_the_ones_config_toml_takes)'

# Check that nothing the last release promised is gone without a new minor version.
promised:
    deploy/release/promised.sh

# The release workflow's scripts (deploy/release/) and the dependency checks above, against stand-ins
# for GitHub and crates.io.
# Test the release scripts.
test-release:
    deploy/release/test.sh

# Write the server's OpenAPI document to web/packages/api/openapi.json and regenerate the client.
openapi:
    cargo run --locked -q -p scry-server --example openapi > web/packages/api/openapi.json
    cd web && vp run @scry/api#generate
    just fix-web

# Count on two processors and enforce the weekly time and size limits.
count-budget:
    SCRY_COUNT_STRICT=1 taskset -c 0,1 cargo test --release --locked -p scry-count --lib seven_hundred_thousand_calls_fit_the_budget -- --nocapture

# Write the server's catalogs (metrics, SQL schema, built-in monitors, seed prices, pipeline) to
# web/apps/app/dev-data/catalog/, which the dev server's synthetic data reads. The same test, run
# without the variable by `test-int scry-server` and CI's stores job, fails when they are stale.
# Rewrite the catalogs the web dev server's synthetic data reads.
dev-catalog: services-up sweep-leftover-databases
    set -a; . "{{dev_dir}}/secrets.env"; set +a; SCRY_WORKTREE="$(basename "$PWD")" SCRY_WRITE_DEV_CATALOG=1 cargo nextest run --locked -p scry-server --run-ignored only -E 'test(the_dev_catalog_is_what_the_server_answers)'
    just fix-web

# Merge the price sources into the catalog embedded in the binary.
prices:
    SCRY_WRITE_PRICES=1 cargo test --locked -p scry-count --lib the_bundled_prices_are_current

# Two public lists against this checkout's catalog. Models released before September 2026 that scry
# doesn't price are old or never met in an agent, so they aren't listed.
# List models scry has no price for and rates that changed; any line fails.
check-prices:
    #!/usr/bin/env bash
    set -euo pipefail
    lists="$(mktemp -d)"; trap 'rm -rf "$lists"' EXIT
    curl -fsSL --max-time 60 --retry 3 --retry-max-time 180 -o "$lists/models.json" https://models.dev/api.json
    curl -fsSL --max-time 60 --retry 3 --retry-max-time 180 -o "$lists/litellm.json" https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json
    jq -nr --slurpfile prices web/apps/app/dev-data/catalog/prices.json --arg today "$(date -u +%F)" \
        --arg settled "$(date -u -d '3 days ago' +%F)" --arg since 2026-09-01 -f .github/check-prices.jq "$lists/models.json" "$lists/litellm.json" >"$lists/report"
    [ -s "$lists/report" ] || exit 0
    # Only a complete comparison can trigger an issue. Keep list contents out of workflow commands.
    if [ -n "${GITHUB_OUTPUT:-}" ]; then printf 'differences=true\n' >>"$GITHUB_OUTPUT"; fi
    sed 's/##\[/#%23[/g' "$lists/report"
    echo "Read each maker's price page, then correct crates/count/prices/supplement.toml."
    exit 1

# `scry up` runs as this worktree: its own collector and ports, against its own databases in the
# dev stores. The web app's dev server runs through Portless, which gives it a free port and
# the URL `https://<branch>.scry.localhost` in a worktree. It answers `/api` from the synthetic
# data set the dev data menu picks, and proxies it to this worktree's server, with its sign-in key,
# only for the Live set (`?dataset=live`). Either one ending stops the other, and the recipe exits with the dev
# server's status.
# `stop` signals this recipe's own process tree: `vp run` leaves its task running on SIGTERM, and
# `kill 0` would reach a caller that shares the recipe's process group.
# Run the web app's dev server beside this worktree's `scry up`.
dev: services-up
    stop() { local pid; for pid in $(pgrep -P "$1"); do [ "$pid" = "$BASHPID" ] || { stop "$pid"; kill "$pid" 2>/dev/null || true; }; done; }; \
    trap 'stop $$' EXIT; \
    export SCRY_WORKTREE="$(basename "$PWD")"; \
    server="$(cargo run --locked -p scry-cli -- status --server-url)"; \
    { cargo run --locked -p scry-cli -- up || true; stop $$; } & \
    cd web/apps/app && SCRY_SERVER_URL="$server" SCRY_SIGN_IN_KEY="$(sed -n 's/^SCRY_SIGN_IN_KEY=//p' "{{dev_dir}}/secrets.env")" portless run --name scry

# The databases are `scry_wt_<slug>` and its `_test`, in the dev stores, which must be
# running. `scry down --delete-data` drops them as that worktree, refusing a slug that breaks
# WorktreeSlug's rules. The slug arrives as `$1`, so the shell reads it as data, never as code.
# Drop a worktree's databases, collector and queue volume.
[positional-arguments]
worktree-clean slug:
    SCRY_WORKTREE="$1" cargo run --locked -q -p scry-cli -- down --delete-data --yes

# Removing a worktree leaves its sites behind: `scry_wt_<slug>` and `scry_wt_<slug>_test` in the
# dev stores, and for a site that ran `scry up`, the compose project `scry-wt-<slug>` with its
# collector and queue volume. This lists every site there, keeps those of a worktree `git worktree
# list` names (its end-to-end sites and tests' own databases included, by
# `WorktreeSlug::is_site_of`; the `dead_sites` example reads the list, and stops if git fails), and
# cleans the rest: a site that ran `scry up` as `worktree-clean` does, any other by dropping its
# databases alone, since `scry down` would also delete the spool of whichever live site shares its
# hook port; those drops wait for any running sweep, which may be dropping the same test databases,
# under its advisory lock. A site with a store connection open on its databases (a test or server
# still running) is skipped.
# `inherit_errexit` makes a failed store query stop the recipe, so a site is never taken for idle.
# The sed patterns read back names declared elsewhere: the databases' in crates/store/src/naming.rs,
# the compose project's in crates/cli/src/site.rs and the queue volume's in
# crates/cli/src/docker.rs; a rename there changes them here too. `sweep-leftover-databases`, which
# runs first, already drops dead sites' idle databases made over an hour ago, and a live worktree's
# tests' leftover databases.
# Clean the sites of every worktree that no longer exists, and tests' leftover databases.
worktree-prune: services-up sweep-leftover-databases
    shopt -s inherit_errexit; set -a; . "{{dev_dir}}/secrets.env"; set +a; \
    ch() { curl -sS --fail-with-body -u "scry:$SCRY_CLICKHOUSE_PASSWORD" "http://127.0.0.1:$SCRY_CLICKHOUSE_PORT/" --data-binary "$1"; }; \
    pg() { PGPASSWORD="$SCRY_POSTGRES_PASSWORD" psql -h 127.0.0.1 -p "$SCRY_POSTGRES_PORT" -U scry -d postgres -Atc "$1"; }; \
    sites() { sed -E 's/^scry_wt_//; s/_test$//; s/_/-/g'; }; \
    busy="$({ pg "SELECT datname FROM pg_stat_activity WHERE starts_with(datname, 'scry_wt_')"; ch "SELECT current_database FROM system.processes WHERE startsWith(current_database, 'scry_wt_')"; } | sites | sort -u)"; \
    ran_up="$({ docker ps -a --format '{{{{.Label "com.docker.compose.project"}}' | sed -n 's/^scry-wt-//p'; docker volume ls --format '{{{{.Name}}' | sed -n 's/^scry-wt-\(.*\)_collector-queue$/\1/p'; } | sort -u)"; \
    dead="$({ ch "SELECT name FROM system.databases WHERE startsWith(name, 'scry_wt_')"; pg "SELECT datname FROM pg_database WHERE starts_with(datname, 'scry_wt_')"; } | sites | cat - <(echo "$ran_up") | sort -u | sed '/^$/d' | cargo run --locked -q -p scry-store --example dead_sites)"; \
    databases_only=""; \
    for site in $dead; do \
        if grep -qxF "$site" <<<"$busy"; then echo "skipping $site: a store connection is open on its databases"; \
        elif grep -qxF "$site" <<<"$ran_up"; then echo "cleaning $site"; SCRY_WORKTREE="$site" cargo run --locked -q -p scry-cli -- down --delete-data --yes; \
        else databases_only="$databases_only $site"; fi; \
    done; \
    [ -z "$databases_only" ] || { echo "dropping the databases of$databases_only"; cargo run --locked -q -p scry-store --example drop_site_databases -- $databases_only; }

# Builds the web app first, so the binary embeds it rather than the placeholder page
# (crates/server/src/web.rs). CI's build-binary workflow runs it on each push to main. The binary
# holds its own C library, musl, so one file starts on every Linux distribution, however old its C
# library and whichever it uses. zig links it, not musl-gcc: its memory copies replace musl's,
# which took a fifth of scry's time on a large import. The binary reports the commit it was built
# from as `SCRY_BUILD`, with `-dirty` when tracked files differed from it, read before the web
# build can touch any. A tree git can't read fails the build, unless `SCRY_BUILD` is already set,
# which names the build instead: the install rehearsal builds from a git archive and sets it to
# the archived commit. A build of the same commit gives the same bytes anywhere: the folders of this
# checkout, of Cargo's downloads and, where it is installed, of the standard library's source are
# written as /scry, /cargo and /rustc in the binary's messages, and the debug info and numbered symbols
# of zig's C library, which hold its folder and change with the build's threads, are taken out with the
# objcopy that comes with the Rust toolchain.
# Build the release scry binary, static, into target/<architecture>-unknown-linux-musl/release.
build-release:
    rustup target add {{release_target}}
    if [ -z "${SCRY_BUILD:-}" ]; then \
        commit="$(git rev-parse HEAD)"; \
        dirty=; git diff --quiet HEAD || { status=$?; [ "$status" -eq 1 ] || exit "$status"; dirty=-dirty; }; \
        export SCRY_BUILD="$commit$dirty"; \
    fi; \
    (cd web && vp install --frozen-lockfile && vp run -r build); \
    cargo="${CARGO_HOME:-$HOME/.cargo}"; rust="$(rustc --print sysroot)"; \
    std="$rust/lib/rustlib/src/rust=/rustc/$(rustc -vV | sed -n 's/^commit-hash: //p')"; \
    export RUSTFLAGS="--remap-path-prefix=$PWD=/scry --remap-path-prefix=$cargo=/cargo --remap-path-prefix=$std" CFLAGS="-ffile-prefix-map=$PWD=/scry -ffile-prefix-map=$cargo=/cargo"; \
    cargo zigbuild --release --locked -p scry-cli --target {{release_target}}; \
    LD_LIBRARY_PATH="$rust/lib" "$rust"/lib/rustlib/*/bin/rust-objcopy --strip-debug --wildcard --strip-symbol='__anon_*' target/{{release_target}}/release/scry

# The licence notices of what the binary holds, from the crates in Cargo.lock and the packages the
# web build of `build-release` bundled. It fails when one has no licence text, or a licence that
# deny.toml doesn't accept.
# Write THIRD_PARTY_LICENSES into target/dist.
third-party-licenses:
    mkdir -p target/dist
    deploy/third-party-licenses.sh > target/dist/THIRD_PARTY_LICENSES

# The archive the Release workflow publishes for this machine's architecture, its files at the top
# so a download unpacks the binary alone with `tar -xzf <archive> scry`. Each file carries the
# commit's time and the same rights whoever builds it, so the archive too has the same bytes anywhere.
# Pack the release binary and its licences into target/dist.
dist: build-release third-party-licenses
    time="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}"; \
    tar -c --owner=0 --group=0 --numeric-owner --mode=u=rwX,go=rX --mtime="@$time" LICENSE -C target/dist THIRD_PARTY_LICENSES -C ../{{release_target}}/release scry \
        | gzip -n > target/dist/scry-{{release_target}}.tar.gz

# What a release is made of, in CycloneDX's standard form, for tools that look for known
# vulnerabilities. Run it after `build-release`, which installs web/'s packages.
# Write the release's component list into target/dist.
component-list:
    mkdir -p target/dist
    deploy/release/component-list.sh > target/dist/scry.cdx.json

# Fetches origin/main, then downloads the build CI's build-binary workflow made for `commit`
# (`origin/main` unless named; an earlier main commit is the version rollback), puts it in place
# with `put-in-place` and prints the commit, which names the build to go back from
# (deploy/sandbox/ROLLBACK.md). CI builds only pushes to main and keeps the newest 500 builds,
# as assets of the `ci-builds` draft release; the commit arrives as `$1`, so the shell reads it
# as data. GitHub shows a draft release only to people who can push to the repository; everyone else,
# and anyone while CI is down, builds here with `install-from-source`.
# Maintainers: install CI's build of a main commit into ~/.local/bin.
[positional-arguments]
install commit="origin/main":
    git fetch -q origin main
    sha="$(git rev-parse --verify -q "$1^{commit}")" || { echo "$1: no such commit in this checkout"; exit 1; }; \
    fallback="install another main commit's build with \`just install <commit>\`, or build here with \`just install-from-source\`"; \
    build="$(gh run list --workflow build-binary.yml --branch main --event push --commit "$sha" --json databaseId,status,conclusion,url --jq '.[0] // empty | "\(.databaseId)|\(.status)|\(.conclusion)|\(.url)"')"; \
    IFS='|' read -r run status conclusion url <<<"$build"; \
    [ -n "$run" ] || { echo "CI has no build of $sha: it builds each commit pushed to main since the build-binary workflow was added, starting a few seconds after the push; $fallback"; exit 1; }; \
    [ "$status" = completed ] || { echo "CI is still building $sha: wait with \`gh run watch $run\` and run this again, or $fallback"; exit 1; }; \
    [ "$conclusion" = success ] || { echo "CI's build of $sha ended $conclusion ($url): rerun it with \`gh run rerun $run --failed\`, or $fallback"; exit 1; }; \
    root="$(git rev-parse --path-format=absolute --git-common-dir)/scratch"; mkdir -p "$root"; \
    download="$(mktemp -d "$root/install.XXXXXX")"; trap 'rm -rf "$download"' EXIT; \
    gh release download ci-builds --pattern "scry-$sha" --dir "$download" || { echo "can't download CI's build of $sha: CI keeps the newest 500 builds, and GitHub shows them only to people who can push to this repository; $fallback"; exit 1; }; \
    just put-in-place "$download/scry-$sha"; \
    echo "installed CI's build of $sha; after restarting scry, wait as deploy/sandbox/ROLLBACK.md shows until \`scry status\` finds every part healthy, then run \`just data-health\` and look into its red cells"

# The fallback for when CI or its runners are down: builds here, which takes minutes on every
# core. The install rehearsal installs this way, since it tests commits CI never built.
# Build scry from this checkout and install it into ~/.local/bin.
install-from-source: build-release
    just put-in-place target/{{release_target}}/release/scry

# Copies `source` to a fresh name beside ~/.local/bin/scry, checks that the copy runs and reads
# this install's config, and renames it over scry. A build that can't read the config would fail
# every start after the next restart, so it is refused and the installed scry stays. A rename is
# atomic, so a harness hook never runs a half-written file, and the fresh name keeps two installs
# at once from moving each other's copy. mktemp makes the copy 0600, so it gets 755 before it runs.
# The path arrives as `$1`, so the shell reads it as data.
# Put a scry binary in place as ~/.local/bin/scry.
[private]
[positional-arguments]
put-in-place source:
    mkdir -p "$HOME/.local/bin"
    staged="$(mktemp "$HOME/.local/bin/.scry.XXXXXX")"; trap 'rm -f "$staged"' EXIT; \
    cp "$1" "$staged"; chmod 755 "$staged"; "$staged" --version; \
    "$staged" status --server-url >/dev/null || { echo "this build can't read the install's config (the error above), so it wasn't installed and the installed scry is unchanged: fix the config as the error says, then install again"; exit 1; }; \
    mv -f "$staged" "$HOME/.local/bin/scry"

# Copies the install's raw rows that arrived in the `hours` whole hours before the last one into
# this worktree's database in the dev ClickHouse, then compares the row counts per table. The
# install is read only over GET with `readonly=2`, which ClickHouse refuses to write under, on its
# default port 8123. Every query, on either server, runs on one thread under a 300 MB cap (`just
# hooks` checks each one carries the cap), and the install sends 200-row blocks, so a spike fails
# this copy, never the install's own reads. The rows stream across in Native format
# (`--upload-file`, since `--data-binary` would hold the whole window in memory) and land
# synchronously in blocks of 4 MiB or more. Each table is copied one hour per query, since an
# insert's memory grows with the parts it writes, and a day of traces in one insert passed the cap.
# A failed count prints ClickHouse's message. An install read refused before its first row fails
# with curl's status alone; one that fails mid-stream (its cap, say) ends the insert with the dev
# server's parse error. Each copied row gets this worktree's tenant as its `scry.tenant_id`, so the
# worktree's readers see it; that tenant is the one `scry up` drew in the worktree's Postgres
# database, so run `just dev` once first. The window is whole hours. An hour already holding every
# source row is left alone, so a rerun copies only the hours an earlier copy didn't reach; an hour
# holding some (an interrupted copy, or rows that reached the install after the copy) fails the
# recipe, since only `just worktree-clean <slug>` and a fresh copy repair it. One copy runs at a
# time: the lock sits in the git common dir's scratch/, which every worktree shares.
# Copy a window of the install's raw rows into this worktree's database.
raw-sample hours: services-up
    [[ "{{hours}}" =~ ^[1-9][0-9]*$ ]] || { echo "hours must be a positive whole number"; exit 1; }; \
    root="$(git rev-parse --path-format=absolute --git-common-dir)/scratch"; mkdir -p "$root"; \
    exec 9>"$root/raw-sample.lock"; flock -n 9 || { echo "waiting for another worktree's raw-sample to finish"; flock 9; }; \
    install_password="$(sed -n 's/^SCRY_CLICKHOUSE_PASSWORD=//p' "{{state_dir}}/secrets.env")"; \
    set -a; . "{{dev_dir}}/secrets.env"; set +a; \
    target="scry_wt_$(basename "$PWD" | tr '-' '_')"; \
    tenant="$(PGPASSWORD="$SCRY_POSTGRES_PASSWORD" psql -h 127.0.0.1 -p "$SCRY_POSTGRES_PORT" -U scry -d "$target" -Atc 'SELECT tenant_id FROM tenants ORDER BY created_at, tenant_id LIMIT 1' 2>/dev/null)" || true; \
    [[ "$tenant" =~ ^[0-9a-f-]{36}$ ]] || { echo "this worktree has no tenant yet: run \`just dev\` once first"; exit 1; }; \
    end="$(( $(date +%s) / 3600 * 3600 - 3600 ))"; start="$(( end - {{hours}} * 3600 ))"; \
    install_url="http://127.0.0.1:8123/"; dev_url="http://127.0.0.1:$SCRY_CLICKHOUSE_PORT/"; \
    count_window_rows() { local password="$1" url="$2" table="$3" window="$4" count; count="$(curl -sSG --fail-with-body --user "scry:$password" --data-urlencode "query=SELECT count() FROM $table WHERE $window" "$url?readonly=2&max_threads=1&max_memory_usage=300000000")" || { echo "$count" >&2; return 1; }; echo "$count"; }; \
    for table in raw_otel_logs:Timestamp raw_otel_traces:Timestamp raw_otel_metrics_sum:TimeUnix raw_otel_metrics_gauge:TimeUnix raw_otel_metrics_histogram:TimeUnix raw_otel_metrics_exponential_histogram:TimeUnix raw_otel_metrics_summary:TimeUnix; do \
        name="${table%%:*}"; time="${table##*:}"; rows=0; \
        for (( hour = start; hour < end; hour += 3600 )); do \
            window="$time >= toDateTime($hour) AND $time < toDateTime($(( hour + 3600 )))"; \
            source="$(count_window_rows "$install_password" "$install_url" "scry.$name" "$window")"; held="$(count_window_rows "$SCRY_CLICKHOUSE_PASSWORD" "$dev_url" "$target.$name" "$window")"; \
            if [ "$held" = "$source" ]; then rows=$(( rows + held )); continue; fi; \
            [ "$held" = 0 ] || { echo "$name: holds $held of the $source rows of the hour from $(date -d "@$hour" -Iseconds); run \`just worktree-clean $(basename "$PWD")\` and copy again"; exit 1; }; \
            curl -sSGf --user "scry:$install_password" --data-urlencode "query=SELECT * REPLACE (mapUpdate(ResourceAttributes, map('scry.tenant_id', '$tenant')) AS ResourceAttributes) FROM scry.$name WHERE $window FORMAT Native" "${install_url}?readonly=2&max_threads=1&max_memory_usage=300000000&max_block_size=200" \
                | curl -sS --fail-with-body --user "scry:$SCRY_CLICKHOUSE_PASSWORD" --url-query "query=INSERT INTO $target.$name FORMAT Native" --request POST --upload-file - "${dev_url}?max_threads=1&max_memory_usage=300000000&min_insert_block_size_rows=0&min_insert_block_size_bytes=4194304&async_insert=0&insert_deduplicate=0"; \
            copied="$(count_window_rows "$SCRY_CLICKHOUSE_PASSWORD" "$dev_url" "$target.$name" "$window")"; \
            [ "$source" = "$copied" ] || { echo "$name: copied $copied of the $source rows of the hour from $(date -d "@$hour" -Iseconds)"; exit 1; }; \
            rows=$(( rows + copied )); \
        done; \
        echo "$name: $rows rows"; \
    done

# Grades every stream at every stage of the install green, yellow, red, grey, accepted, not graded
# or not used, prints the cells, the summary and the reds, and appends one row per cell to
# data-health-history.md beside the install's secrets.env, or to the file DATA_HEALTH_HISTORY names
# (deploy/data-health/README.md).
# The install is read as `raw-sample` reads it, GET with `readonly=2` under a 300 MB cap, one query
# at a time, on two threads.
# Print and record the install's data-health scorecard.
data-health:
    DATA_HEALTH_SECRETS="{{state_dir}}/secrets.env" deploy/data-health/run.sh

# Compare offline readers on invented sessions (Linux x86-64, bubblewrap, Python 3.12+).
# To refresh a pin and print changed entries, run e.g. `just other-counters ccusage@20.1.4`.
other-counters update="":
    @command -v bwrap >/dev/null || { echo 'Install bubblewrap to run other-counters on Linux. No readers ran.' >&2; exit 1; }
    python3 -B -m unittest discover -s tools/counters
    python3 -B tools/counters/run.py {{quote(update)}}

# Counts Claude Code's and Codex's session files on this machine with a program that shares no code
# with scry's readers, and prints both totals and, for each session they part on, the file and line
# of the first call that differs. It fails when one does, and compares nothing when the install's
# rows can't be read. It leaves out the calls of the last ten minutes, which scry may still be adding
# up. The install is read through the data-health scorecard's read-only query.sh.
# Compare the install's totals with a separate count of this machine's session files.
verify-totals:
    read_at="$(date +%s)"; rows="$(mktemp)"; trap 'rm "$rows"' EXIT; \
    DATA_HEALTH_SECRETS="{{state_dir}}/secrets.env" crates/known-totals/examples/scry-calls.sh > "$rows"; \
    cargo run --locked -q --release -p scry-known-totals --example verify-totals -- "$read_at" "${CLAUDE_CONFIG_DIR:-$HOME/.claude}" "${CODEX_HOME:-$HOME/.codex}" < "$rows"

# Writes deploy/data-health/declared-fields.tsv. The same test, run without the variable by
# `test scry-cli`, fails when it is stale.
# Rewrite the declared fields the scorecard reads.
declared-fields:
    SCRY_WRITE_DECLARED_FIELDS=1 cargo nextest run --locked -p scry-cli -E 'test(the_scorecards_declared_fields_are_the_inventories)'

# Installs the version from npm into target/recorder/, plays every scripted session against a
# stand-in for the model's API in a sandbox without a network (tools/recorder/record.py), and keeps
# the session files with every text replaced in the harness crate's tests/recordings/<version>/,
# which the crate's tests check from then on. It fails, naming the harness, the version and the
# record, when scry has no rule for a record, a record that holds a call's tokens has an unknown
# field, or scry reads a reply in the session files otherwise than the stand-in sent it. `version`
# is `latest` or a number; it needs npm, bubblewrap and python3. `cargo test`, since nextest's
# default filter leaves the recording's own check out.
# Record a version's scripted sessions and check that scry reads them in full.
record harness version:
    python3 -B tools/recorder/record.py "{{harness}}" "{{version}}"
    SCRY_RECORDINGS="$PWD/target/recordings/{{harness}}" cargo test --locked -p "scry-harness-{{harness}}" --test recordings -- --ignored
    cargo test --locked -p scry-known-totals --test recordings
    cargo test --locked -p scry-agent --lib recorded_calls_belong_to_the_sessions_the_counter_found

# The scorecard's checks: every metric query against synthetic rows in a scratch database of the
# dev stores, the runner end to end against a stand-in API, and the grading from fixed rows.
# Test the data-health scorecard.
test-data-health: services-up
    deploy/data-health/test/test.sh "{{dev_dir}}/secrets.env"

# Runs one case of the install rehearsal in a sandbox container (deploy/sandbox/rehearse.sh).
# Rehearse one install case in a sandbox.
install-rehearsal case:
    deploy/sandbox/rehearse.sh "{{case}}"
