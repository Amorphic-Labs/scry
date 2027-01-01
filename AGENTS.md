# Workflow

1. Work on a branch, one change per pull request, titled in Conventional Commits form (`fix(agent): …`). The title becomes the squash commit on `main`.
2. Before pushing, run the checks under Commands that cover the change, and review the diff against `STYLE.md`, the changed language's style file and `REVIEW_RULES.md`.
3. CI's `rust` job runs on every push. The `stores`, `web` and `browser` jobs run once the pull request is ready for review.

Record a decision's reason in the pull request, and in the comment beside the code it shapes. Ask before restarting a running service or changing a harness's configuration on the machine.

# Vocabulary

- **Harness**: a coding agent scry observes, such as Claude Code or Codex, and the crate that knows it: how to detect it, what it writes, and how its records map to scry's tables.
- **Connector**: an optional source of context beside the harnesses, such as T3 Code or scry's own metrics.
- **Feature**: analytics over the stored data and their pages, such as sessions, usage and cost, or latency.
- **Source**: what a harness or connector captures from; it emits raw records on named streams.
- **Normalizer**: maps one stream's raw records to core rows, the same way on every replay.
- **Linker**: joins records that describe the same thing, such as a tool call and its approval.
- **Tested version**: a version of a harness whose output scry's normalizers were checked against and mapped in full. A newer one is marked untested.
- **Recording**: the session files of scripted runs of one version of a harness, played against a stand-in for the model's API, with the replies the stand-in sent. Its texts are replaced before it is committed.
- **Invented history**: session files that `scry-known-totals` writes as a harness would, with their calls, tokens and cost chosen first. A **trouble** is what one holds beside ordinary sessions, such as a fork or a cut line.
- **Call list**: the usage and tool calls found in one session, including its copies of calls made elsewhere.
- **Copy**: a call a fork or resume inherited from another session.
- **Holder**: a session whose list contains a call. One holder owns it and counts it.
- **Raw**: every record as it arrived. **Core**: the tables normalizers and linkers build from raw, rebuilt by a replay.
- **List of deleted sessions**: the file beside the stores, and in no backup, that says which sessions a person deleted or expiry did. Capture leaves out what it lists, and the server deletes it again wherever it comes back.

# Everything committed is public

Commit only fixtures that are synthetic or come from scripted runs, and no real transcripts, hostnames, tailnet names, personal paths or account ids. Commits carry no co-author or tool trailers. Outside contributors sign their commits off (`git commit -s`), which is a legal statement, so an agent adds it only when its user asks. The pre-commit hook rejects secrets, tailnet hostnames and home paths.

# Layout

- `crates/`: Rust. Stem crates (`schema`, `count`, `pipeline`, `sanitizer`, `query`, `platform`) plus `store`, `agent`, `server` and `cli` (the `scry` binary). Harnesses, connectors and features depend only on stem crates, never on each other. `store` holds the database clients and migration runners and is used only by `server` and `cli`, so no harness or feature compiles database drivers; a stem crate's integration tests (`tests/`) may use it as a dev-dependency, for its `test-util` helpers. `known-totals` says what sessions add up to without scry's readers: it writes invented histories and counts the files a harness really wrote. It depends on no other crate here, and only tests depend on it.
- `tools/recorder/`: Python. The stand-in for the model's APIs and the scripted runs `just record` plays against it.
- `web/`: the pnpm workspace. `apps/app` is the TanStack Start SPA, built to static files that `scry-server` embeds; `packages/api` holds the Orval-generated client.

# Commands

`just --list` shows every recipe; the justfile is the only place commands are declared.

| Command | Covers | Time |
|---|---|---|
| `just test scry-<crate>` / `just test web/<path>` | one crate's or one web path's tests | <1 s |
| `just clippy scry-<crate>` | one crate's lints | <1 s |
| `just fix-web` | web format, lint and type check, with fixes, then unused files, exports and dependencies (knip) | ~6 s |
| `just test-int scry-<crate>` | one crate's integration tests, against the dev stores `just services-up` starts | seconds |
| `just test-int-all [crates…]` | every crate's integration tests, as CI runs them, or the named crates' | minutes |
| `just test-data-health` | the data-health scorecard's metric queries, runner and grading, against a scratch database of the dev stores | ~30 s |
| `just verify-totals` | the install's calls and tokens per session against a separate count of this machine's Claude Code and Codex files, with the file and line where they part; reads the install, changes nothing | minutes |
| `just dev-catalog` | rewrites the web dev server's catalogs (`web/apps/app/dev-data/catalog/`) from this build's server, after a change to a metric, migration, built-in monitor, seed price or normalizer; scry-server's stored test fails while they are stale | ~2 min |
| `just declared-fields` | rewrites the declared fields the data-health scorecard reads (`deploy/data-health/declared-fields.tsv`), after a change to a harness's or connector's fields; scry-cli's test fails while they are stale | ~30 s |
| `just test-release` | the release workflow's scripts (`deploy/release/`) and the dependency checks, against stand-ins for GitHub and crates.io | seconds |
| `just rust-dependencies` | the crates' licences, advisories, ages and audits, and unused ones, after a change to `Cargo.toml` or `Cargo.lock` | seconds |
| `just record <harness> <version>` | that version of Claude Code or Codex (`latest` for npm's newest), installed from npm and played against a stand-in in a sandbox without a network: scry reads every record and counts each reply in the session files as the stand-in sent it. It writes the recording to the harness's `tests/recordings/`, which its tests check from then on; the Newest harnesses workflow runs it every night | ~2 min |
| `just write-promised` | rewrites the list of `config.toml`'s keys (`crates/cli/promised/config-keys.txt`), which a release promises to keep until the next minor version; scry-cli's test fails while it is stale | ~30 s |
| `just web-browser` | every route in Chromium on the synthetic data sets at 390, 1280 and 1440 px, as CI's `browser` job runs it | ~15 min |
| `just hooks` | every pre-commit hook and a secret scan over all tracked files | ~3 s |
| `just rust-check` / `just web-check` | one stack: everything CI's `rust` or `web` job runs | most of `just check`'s time / about a minute |
| `just check-changed` | what the branch changes since its merge base with `origin/main`, uncommitted files included: each changed crate and every crate that uses it (lints, docs, unit and integration tests), workspace formatting, and the web checks when `web/` changed; every crate, plus the dependency checks, when a workspace file changed | ~4 min after a one-line change to a leaf crate, ~19 min to a stem crate |
| `just check` | everything CI's `rust` and `web` jobs run; the `stores` job adds `test-int-all` and `test-e2e` | ~5 min after a one-line change |

Run the cheapest command that covers your change while iterating; CI's `rust` job checks every push, and the full suite runs once the pull request is ready. A change is finished when the checks pass with zero warnings for every crate or package it changes and every one that uses a public item it changed.

# Gotchas

- Keep a git worktree outside `.git/`. Vite serves no file under it, so the web tests can't load their setup file there.
- prek installs only the `pre-commit` hook. Don't set `core.hooksPath`, as `vp hooks` does: git would then skip it.
- CI installs only the tool versions whose hashes `.config/mise.lock` holds: after changing one in `.config/mise.toml`, run `mise lock`.
- A new version of a crate or npm package has to be a week old. A crate that is new to `Cargo.lock` also has to be audited (`cargo vet certify`), unless Mozilla, Google or the Bytecode Alliance did.
- A new migration is a new file named for the UTC time you write it, `$(date -u +%Y%m%d%H%M%S)_<slug>.sql`, in `crates/store/migrations/clickhouse/` or `crates/store/migrations/postgres/` for core, or in a feature crate's `migrations/` for its own; the build embeds every `.sql` file there in name order, so no list or number needs editing. Never edit an applied one: the runner refuses a changed checksum.
- A ClickHouse lightweight `DELETE` (or `UPDATE`) whose `IN` subquery joins the table it deletes from can delete nothing and raise no error (ClickHouse 26.3, `lightweight_update_force`). Read the rows first and delete by bound values; a subquery over a bound array (`arrayJoin({ids:Array(String)})`) is fine.
- `web/apps/app/src/routeTree.gen.ts` is generated by the TanStack Router plugin on `dev` and `build`; commit it, never edit it.
- pnpm 12's trust policy blocks packages whose publisher provenance looks downgraded. An exception goes in `trustPolicyExclude` in `web/pnpm-workspace.yaml`, names one package and carries its reason.
- scry-agent's tests damage other session files on each run, for up to 30 s. A failure names the `SCRY_DAMAGE_SEED` that makes the same files again.
- A change that makes scry count a listed trouble right fails scry-agent's tests until its entry leaves `MISCOUNTED` in `crates/known-totals/src/lib.rs`.

# Code

Before implementing and before any style review, read the root `STYLE.md` and the language's style file (`crates/STYLE.md` for Rust, `web/STYLE.md` for TypeScript); read `REVIEW_RULES.md` before reviewing. Name those files in the prompt of every subagent that writes or reviews code. No coding agent loads them on its own. Read a library's source at the pinned version (`~/.cargo/registry/src/`, `web/node_modules/`) or its docs online instead of guessing its API.
