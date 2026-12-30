# Review rules

Flag only with a concrete case: this input or situation leads to this wrong result. Leave what the Enforced table covers to its checks, and skip everything under Known non-issues.

1. Raw is lost or can't be replayed: a capture path that drops, rewrites or filters a record before it lands in the raw tables (`scry.raw_*`), or a normalizer whose output depends on the clock, the environment or arrival order, so a replay gives different rows or a different `event_id`. The canonical tables are rebuilt from raw alone.
2. Counts that double: a write into a table that a materialized view reads, where a retried or replayed batch can arrive twice (no deterministic `event_id`, no insert deduplication token, or batch boundaries that differ between attempts), or a count that relies on a ReplacingMergeTree merge having run. A materialized view fires on every insert, and nothing says when a merge runs.
3. A cursor ahead of delivery: an agent cursor (a file offset or row watermark) advanced before the collector acknowledged the records behind it.
4. Tenancy: a canonical or feature table whose sort key doesn't lead with `tenant_id`, a query without a `tenant_id` filter, or a `tenant_id` that doesn't come from `TenantResolver`.
5. Data classes and content: a new field without a data class, or prompt, response, tool or body content stored in a metadata table instead of `scry.core_content_*`. Classes and separate tables let content be withheld, masked or expired while the metadata stays.
6. Sanitizing: a record that leaves the host without passing the sanitizer policy, or a secret that reaches a log line, an error message or an API response.
7. The harness keeps working: a harness request that fails or waits when scry is down, or a change to a harness's configuration that no user action asked for.
8. Panics on input: `expect`, indexing or `unwrap` on data from a transcript, an OTLP payload, an API request or a CLI argument. Bad input keeps its raw record, counts as malformed and lets the rest continue; a well-formed record no rule covers counts as unmapped.
9. Validation in the wrong place: a new entry point (an API handler, a CLI flag, a config key, an environment variable) that isn't parsed where it enters, or validation repeated deep inside code a boundary already validated.
10. Crate boundaries: a harness, connector or feature crate that depends on another harness, connector or feature crate instead of only on stem crates.
11. The web data path: API data fetched outside the generated client and TanStack Query, or a hand-written type for an API shape.
12. Preemptive scaling: an optimization that costs flexibility or can't be undone, with no measurement showing the need. Raw is kept and can be replayed, so most storage choices can still change once a measurement asks for it.
13. Publishability: in any tracked file, a person's real transcript or data, a hostname, a personal path or an account id.
14. Test integrity: a change that edits code and its tests together and loosens an assertion, an expected value or an input without saying why, or a test that would still pass if the code returned a constant.

## Enforced

| Rule | Enforced by |
| --- | --- |
| `unwrap()` outside tests | Clippy `unwrap_used`, in `just rust-check` |
| A lint exception without a stated reason, or with `#[allow]` | Clippy `allow_attributes_without_reason` and `allow_attributes`, in `just rust-check` |
| A crate that doesn't inherit the workspace lints | the `[lints]` check in `just rust-check` |
| A dependency change without a matching `Cargo.lock` | `--locked` on every cargo command |
| A dependency license incompatible with Apache-2.0, a known advisory, a banned or unknown source | `cargo deny check`, in `just rust-check` |
| Imports of `@tanstack/react-start/server*` and of Start's server functions from the package root (except through a dynamic `import("@tanstack/react-start")` of the root) | Oxlint `no-restricted-imports`, in `just web-check` |
| A Start server route (a `server` option on a file route) | the route-tree test (`web/apps/app/src/router.test.tsx`), in `just web-check` |
| `any`, `!`, unchecked index reads, floating promises | the tsconfig flags and Oxlint type-aware rules on tsrs, in `just web-check` |
| Secrets, tailnet hostnames and home paths | betterleaks and the private-path guard: on staged files in the pre-commit hook, and on every tracked file in `just hooks` (CI's Rust job) |

## Known non-issues

These claims have been checked and do not hold. Raise one again only with new evidence.

- `--no-tests=pass` and `--passWithNoTests` hide missing tests. They let a recipe pass for a crate or path that has none.
- Vite+ should own the git hooks. `vp hooks` sets `core.hooksPath`, which makes git skip the pre-commit hook.
- `lazyPlugins(...) ?? []` in `web/apps/app/vite.config.ts` drops the plugins. `lazyPlugins` returns `undefined` only while Oxlint reads the file for its lint block; builds and the dev server get the plugins.
- `web/apps/app/src/routeTree.gen.ts` is generated and should not be committed. TanStack Router expects it committed; the type check needs it before any build runs.
