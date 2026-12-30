# How a reply becomes a cost

The first call in the Claude Code [retry fixture](../crates/harnesses/claude-code/src/link/conversation/retry/tests.rs) takes three attempts. When the third succeeds, Claude Code adds an `assistant` line to the session file. The line reports 9 input tokens in `message.usage` and the same 9 in its one iteration. **Usage** should count one call and 9 input tokens.

```mermaid
flowchart TD
    F[Claude Code assistant line] --> A[Tailer]
    A -->|log record| C[OpenTelemetry Collector]
    C --> R[(raw_otel_logs)]
    R --> N[TranscriptNormalizer]
    N --> M[(Call and iteration rows)]
    M --> L[Retry linker]
    P[Earlier request attempts] --> L
    L -->|attempt_of links| B[core.call_lines]
    M --> B
    B --> D[(core_llm_call_line)]
    D --> V[llm_usage_lines]
    H[(Postgres price history)] -->|dict_prices| V
    V --> Q[FiguresQuery]
    Q --> S[usage_figures]
    S --> W[UsagePage]
```

## From the file to ClickHouse

In [capture.rs](../crates/harnesses/claude-code/src/capture.rs), the Claude Code harness declares a `JsonlTail` for `projects/*/*.jsonl` under its config folder. The agent's [`Tailer::send_lines`](../crates/agent/src/tail.rs) waits for the newline. [`Envelope::wrap_line`](../crates/agent/src/envelope.rs) puts the line without that newline in the log body and records the file path and byte offset as attributes. The local [`Sanitizer`](../crates/agent/src/sanitize.rs) tags secrets and leaves the body intact.

[`Delivery::send`](../crates/agent/src/deliver.rs) forwards a batch of lines to the OpenTelemetry Collector. The collector commits the batch to the disk queue configured by [`collector` in files.rs](../crates/cli/src/files.rs). Only after the collector acknowledges that write does `Delivery::acknowledge` advance the [file cursor](../crates/agent/src/state.rs), the byte position to resume from. Saving it earlier could skip undelivered lines after a crash.

The collector writes the log to [`raw_otel_logs`](../crates/store/migrations/clickhouse/20261228105801_raw_tables.sql) in ClickHouse. Keep raw as it arrived, even when a line fails to parse. [`Log::try_into_record`](../crates/store/src/clickhouse/raw.rs) reads the stored body back into a `RawRecord`, so a later replay can use a corrected parser.

## Which rows count

Core gives features a common set of rows across harnesses. The server's [`Scan::pass`](../crates/server/src/scan.rs) reads a range of raw blocks. [`map_records`](../crates/server/src/normalize.rs) selects normalizers by table and stream. On the [`claude-code.transcript` stream](../crates/harnesses/claude-code/src/lib.rs), [`TranscriptNormalizer::map`](../crates/harnesses/claude-code/src/normalize/conversation/transcript.rs) sends this line to `Line::assistant`. It produces a message and a `core_llm_call` row. Because the line has a `stop_reason`, `Line::call` also records the final output count and each iteration.

A streamed reply can span several lines. [`call_id`](../crates/harnesses/claude-code/src/normalize/conversation.rs) passes the harness and `requestId` to [`EventId::derive`](../crates/schema/src/event_id.rs). The call ID stays the same across lines and on replay. [`ClickHouse::insert_new_core`](../crates/store/src/clickhouse.rs) skips IDs already in that tenant's table. An ID based on the file offset would count each line as a call.

[`Normalizer::map`](../crates/pipeline/src/normalize.rs) must produce the same rows from one record on every replay. Use a linker to join facts from different records. Here `requestRef` names the successful attempt. [`Retry::link`](../crates/harnesses/claude-code/src/link/conversation/retry.rs) matches the two earlier failures to that call by prompt and request digest. [`LinkConsumer::link_unit`](../crates/server/src/link.rs) stores both `attempt_of` links in `core_link` and queues the session to recalculate its usage lines.

The `core.call_lines` consumer runs [`call_lines_insert_sql`](../crates/query/src/call_sql.rs). It writes one [usage line](../crates/store/migrations/clickhouse/20261228105807_stored_facts.sql) in `core_llm_call_line` with `attempts` set to 3. Each iteration gets a line with its own model and token counts. Only a call without iterations gets a line for its top-level usage.

## What Usage adds up

The [`llm_usage_lines` view](../crates/store/migrations/clickhouse/20261228105809_records_views.sql) reads each session's newest batch of lines and prices them at query time. The ClickHouse dictionary [`dict_prices`](../crates/store/migrations/clickhouse/20261228105808_prices_and_people.sql) supplies the rates from Postgres for the date of the call.

At the [bundled rate](../crates/query/prices/supplement.toml) of $0.10 per million uncached input tokens for `claude-haiku-5-5`, the 9 input tokens contribute 900 billionths of a dollar. The test puts 3 output tokens in the top-level counts alone, so they add nothing to this estimate.

In the usage-cost feature, [`FiguresQuery::compile`](../crates/features/usage-cost/src/figures.rs) builds the query that sums the estimates by billing kind for `usage.cost_estimated`. [`usage_figures`](../crates/server/src/api/usage_cost.rs) runs it for `GET /api/v0/usage/figures` and returns all five headline figures together.

[`useUsageFigures`](../web/apps/app/src/routes/usage/-components/usage-queries.ts) fetches them through the [generated client](../web/packages/api/src/generated/endpoints/usage-cost/usage-cost.ts). [`UsagePage`](../web/apps/app/src/routes/usage/-components/usage-page.tsx) uses [`basisAnswer`](../web/apps/app/src/routes/usage/-components/usage-data.ts) to select the billing kinds. **Total** includes them all. [`metricTotal`](../web/apps/app/src/lib/metric-reads.ts) adds the amounts and converts the sum to dollars for [`FigureValue`](../web/apps/app/src/components/charts/figure-tabs.tsx) to display.

## What a replay replaces

Postgres keeps the server's [scan cursors and link queue](../crates/store/migrations/postgres/20261228104702_cursors_and_link_queue.sql) and [replay progress](../crates/store/migrations/postgres/20261228104703_replays_and_purges.sql). When a mapping changes, bump the normalizer's `version` so the server reprocesses history at startup. In [replay.rs](../crates/server/src/replay.rs), `Runner::replay_sessions` stages new core rows from raw, swaps them in and queues links and derived rows such as call lines for recalculation. `replay_blocks` handles records outside those sessions. A price correction needs no replay.

## Who can read the reply

Keep the role and call ID in `core_message` and the text in `core_content_messages` under the same message ID. [message.rs](../crates/schema/src/entity/message.rs) declares the columns and their data classes. This lets SQL count messages without exposing the conversation.

In [migrate.rs](../crates/store/src/migrate.rs), `Readers::of` and `grant_readers` give only the feature reader access to `core_content_*`. The [`query_sql` reader](../crates/store/src/server/mcp.rs) can read metadata. Neither reader can select raw tables, and `grant_select` excludes secret columns from both readers' grants. API handlers that read message text call [`content_reader_tenant`](../crates/server/src/lib.rs) to check permission and tenant.

## Where to start

Harnesses, connectors and features can't depend on one another. [Code review](../REVIEW_RULES.md) checks this rule in each crate's `Cargo.toml`. Keep shared row types in `scry-schema` and shared queries in `scry-query`. The server runs the queries through [`scry-store`](../crates/store/src/lib.rs) so features don't need database drivers. [Integration tests](../crates/features/usage-cost/Cargo.toml) can use `scry-store` as a dev-dependency.

Define a view that only one feature reads in [that feature's migrations](../crates/features/usage-cost/migrations/20261228105811_records_views.sql). Views that several features read, such as `llm_usage_lines`, belong in core.

| Change | Start here | Check |
|---|---|---|
| Support a new harness version | For Claude Code, add a [fixture](../crates/harnesses/claude-code/src/normalize/conversation/tests.rs). Update the [record kinds](../crates/harnesses/claude-code/src/normalize/inventory.rs), [fields](../crates/harnesses/claude-code/src/normalize/inventory/fields.rs) and their normalizer. | `just test scry-harness-claude-code` |
| Add a harness | Implement [`Harness`](../crates/pipeline/src/harness.rs) under [`crates/harnesses/`](../crates/harnesses/) and register it in [`harnesses`](../crates/cli/src/up.rs). | `just check-changed` |
| Add a metric or page | Add a `MetricDef` to the feature's [`metrics`](../crates/features/usage-cost/src/lib.rs). [`metrics_with_paths`](../crates/server/src/features.rs) pairs metrics with pages. For a page, follow the [Usage route](../web/apps/app/src/routes/usage/index.tsx). | `just test scry-feature-usage-cost` for Usage metrics, `just web-check` for pages |
| Fix the web app | Start with the component's test, such as [usage-page.test.tsx](../web/apps/app/src/routes/usage/-components/usage-page.test.tsx). | `just test web/apps/app/src/routes/usage` |
