# How a reply becomes a cost

To see how scry works, follow one Claude Code reply from the session file to **Usage**. If you know what you want to change, [start with the code and checks](#where-to-start).

The first call in the [retry fixture](../crates/harnesses/claude-code/src/link/conversation/retry/tests.rs) succeeds on the third attempt. Claude Code appends an `assistant` line with 9 input tokens in `message.usage` and the same 9 in its one iteration. **Usage** should count one call and 9 input tokens.

```mermaid
flowchart TD
    F[Claude Code session file] -->|Tailer| C[OpenTelemetry Collector]
    C --> R[(raw_otel_logs)]
    R -->|TranscriptNormalizer| M[(Call, iteration and attempt rows)]
    M --> L[Retry linker]
    M -->|core.call_lines| D[(core_llm_call_line)]
    L -.->|recount attempts| D
    D -->|attempts| T[Latency]
    D -->|tokens| V[llm_usage_lines]
    H[(Postgres prices)] -->|dict_prices| V
    V --> Q[FiguresQuery and usage_figures]
    Q --> W[UsagePage]
```

## From the file to ClickHouse

In [capture.rs](../crates/harnesses/claude-code/src/capture.rs), the harness declares a `JsonlTail` for `projects/*/*.jsonl` under its config folder. The agent's [`Tailer::send_lines`](../crates/agent/src/tail.rs) waits for the newline. [`Envelope::wrap_line`](../crates/agent/src/envelope.rs) puts the line without that newline in the log body and records the path and byte offset as attributes. The local [`Sanitizer`](../crates/agent/src/sanitize.rs) tags secrets without changing the body.

[`Delivery::send`](../crates/agent/src/deliver.rs) forwards the batch to the OpenTelemetry Collector. The collector acknowledges the batch after saving it to [the disk queue configured by `collector`](../crates/cli/src/files.rs), before ClickHouse receives it. Only then does `Delivery::acknowledge` advance the [file cursor](../crates/agent/src/state.rs). Advancing it sooner could skip undelivered lines after a crash.

ClickHouse keeps the original log in [`raw_otel_logs`](../crates/store/migrations/clickhouse/20261228105801_raw_tables.sql) even if parsing fails. [`Log::try_into_record`](../crates/store/src/clickhouse/raw.rs) reads the body back unchanged so a replay can use a corrected parser.

## Which rows count

Features read the same core tables across harnesses. The server's [`Scan::pass`](../crates/server/src/scan.rs) reads raw blocks. [`map_records`](../crates/server/src/normalize.rs) selects normalizers by table and stream. On [`claude-code.transcript`](../crates/harnesses/claude-code/src/lib.rs), [`TranscriptNormalizer::map`](../crates/harnesses/claude-code/src/normalize/conversation/transcript.rs) sends this line to `Line::assistant`. It produces a message and a `core_llm_call` row. Because the line has a `stop_reason`, `Line::call` also records the final output count and each iteration.

[`Normalizer::map`](../crates/pipeline/src/normalize.rs) must produce the same core rows from the same record on replay. A streamed reply can span several lines, so [`call_id`](../crates/harnesses/claude-code/src/normalize/conversation.rs) uses [`EventId::derive`](../crates/schema/src/event_id.rs) with the harness and `requestId`. Within a pass, [`TableRows::group`](../crates/schema/src/entity.rs) keeps the first row per table, tenant and event ID. [`insert_new_core`](../crates/store/src/clickhouse.rs) skips rows earlier passes stored.

[`LinkConsumer::is_first_call`](../crates/server/src/link.rs) flags a live session's first call for immediate calculation. [`call_lines_insert_sql`](../crates/query/src/call_sql.rs) builds the SQL that stores one [usage line](../crates/store/migrations/clickhouse/20261228105807_stored_facts.sql) per iteration with its model and token counts. Only calls without iterations use top-level counts.

The reply's `requestRef` identifies the successful attempt. To count retries, scry also needs the earlier `api-request` lines. At session end or after [10 minutes of inactivity](../crates/server/src/lib.rs), [`Retry::link`](../crates/harnesses/claude-code/src/link/conversation/retry.rs) matches two failures by prompt and request digest. [`LinkConsumer::link_unit`](../crates/server/src/link.rs) stores `attempt_of` links in `core_link` and queues the session again. Recalculating the line can raise `attempts` from 1 to 3 for [Latency](../crates/features/latency/src/lib.rs). The failures add no tokens or cost.

## What Usage adds up

The [`llm_usage_lines` view](../crates/store/migrations/clickhouse/20261228105809_records_views.sql) prices each session's newest batch of lines at query time. [`dict_prices`](../crates/store/migrations/clickhouse/20261228105808_prices_and_people.sql) supplies the rates from Postgres for the call's date. A price correction needs no replay.

At the [bundled rate](../crates/query/prices/supplement.toml) of $0.10 per million uncached input tokens for `claude-haiku-5-5`, 9 tokens contribute 900 billionths of a dollar. The fixture's 3 output tokens appear only in the top-level counts, so they add nothing here.

[`FiguresQuery::compile`](../crates/features/usage-cost/src/figures.rs) builds the query that sums estimates by billing kind for `usage.cost_estimated`. [`usage_figures`](../crates/server/src/api/usage_cost.rs) runs it for `GET /api/v0/usage/figures`.

[`useUsageFigures`](../web/apps/app/src/routes/usage/-components/usage-queries.ts) fetches the figures. [`UsagePage`](../web/apps/app/src/routes/usage/-components/usage-page.tsx) displays **Total** across all billing kinds. [`metricTotal`](../web/apps/app/src/lib/metric-reads.ts) converts the sum to dollars.

## What a replay replaces

Postgres tracks [scan cursors and the link queue](../crates/store/migrations/postgres/20261228104702_cursors_and_link_queue.sql) and [replay progress](../crates/store/migrations/postgres/20261228104703_replays_and_purges.sql). Bump a normalizer's `version` to replay its raw streams at startup. In [replay.rs](../crates/server/src/replay.rs), `Runner::replay_sessions` replaces core rows and queues links and usage lines for recalculation. `replay_blocks` handles harness records without a session and all connector records.

If you change retry matching, bump [the linker's `version`](../crates/harnesses/claude-code/src/link/conversation/retry.rs). If you change how scry builds usage lines, bump [`CALL_LINES_VERSION`](../crates/query/src/call_sql.rs). Both trigger recalculation from core without replaying raw.

## Who can read the reply

[message.rs](../crates/schema/src/entity/message.rs) separates role and call ID in `core_message` from text in `core_content_messages` under the same message ID. SQL can count messages without exposing their text.

In [migrate.rs](../crates/store/src/migrate.rs), `Readers::of` and `grant_readers` give only the feature reader access to `core_content_*`. The [`query_sql` reader](../crates/store/src/server/mcp.rs) can read all other core tables, including [email addresses, paths and session titles](../crates/schema/src/session_fact.rs) and [commands](../crates/schema/src/session_step.rs). Neither reader can select raw tables or secret columns. [`content_reader_tenant`](../crates/server/src/lib.rs) checks the tenant. [Every caller](../crates/server/src/caller.rs) currently has content permission.

## Where to start

[Review](../REVIEW_RULES.md) checks that harnesses, connectors and features never depend on one another. Share rows through `scry-schema` and queries through `scry-query`. The server runs queries through [`scry-store`](../crates/store/src/lib.rs) so features need no database drivers.

Change tables or views in a new migration file. Put views that only one feature reads in [that feature's migrations](../crates/features/usage-cost/migrations/20261228105811_records_views.sql). The [migration runner](../crates/store/src/migrate.rs) rejects edits to applied files. To change the price formula, update [`priced_rows_sql`](../crates/query/src/call_sql.rs) and its copy in `llm_usage_lines`.

| Change | Start here | Check |
|---|---|---|
| Support a harness version | For Claude Code, add a [fixture](../crates/harnesses/claude-code/src/normalize/conversation/tests.rs) and update [kinds](../crates/harnesses/claude-code/src/normalize/inventory.rs), [fields](../crates/harnesses/claude-code/src/normalize/inventory/fields.rs) and mappings. A maintainer runs the harness suite and checks that every record maps before raising [`TESTED_VERSION`](../crates/harnesses/claude-code/src/capture.rs). | `just test scry-harness-claude-code` |
| Add a built-in harness | Implement [`Harness`](../crates/pipeline/src/harness.rs) under [`crates/harnesses/`](../crates/harnesses/), add a [`HarnessKind`](../crates/schema/src/harness.rs) variant and register it in [`harnesses`](../crates/cli/src/up.rs) and [`roles`](../crates/server/src/dev_catalog.rs). | `just check-changed` |
| Add a metric or page | Add a `MetricDef` to [`metrics`](../crates/features/usage-cost/src/lib.rs). [`metrics_with_paths`](../crates/server/src/features.rs) pairs metrics with pages like [Usage](../web/apps/app/src/routes/usage/index.tsx). | `just test scry-feature-usage-cost` for Usage metrics, `just web-check` for pages |
| Fix the web app | Start with the component's test, such as [usage-page.test.tsx](../web/apps/app/src/routes/usage/-components/usage-page.test.tsx). | `just test web/apps/app/src/routes/usage` |

Run `just declared-fields` after changing harness fields and `just dev-catalog` after changing a metric, migration, normalizer version or linker version. `just dev-catalog` starts the development databases in Docker, as does `just check-changed` for Rust changes.
