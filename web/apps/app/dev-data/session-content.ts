import type {
  CallRequestPage,
  ContentBlock,
  CostByBillingKind,
  Message,
  SessionTurnCosts,
  TimelineStep,
  ToolContent,
  TurnCostGroup,
} from "@scry/api/model";
import { BILLING_KINDS, iso, linePrice, rngFor, sumCosts, sumOf } from "./world.ts";
import type { SessionRecord, World } from "./world.ts";

/** The most turns a session's timeline and transcript show, so a huge session stays quick to build. */
const TURN_CAP = 80;

const PROMPTS = [
  "The settlement export drops rows when a batch spans midnight UTC. Find out why and fix it with a test.",
  "Review the open PR's feedback and address each comment, then push.",
  "Profile the cold start of the SSR worker and cut it under 400 ms.",
  "Split the reconciliation job so each stage can retry on its own.",
  "Why does the CSV importer allocate so much on wide files? Stream it instead.",
  "Bump the Terraform providers and run a plan against staging.",
];

const LONG_PROMPT_TAIL =
  " While you are there, check every consumer of the ledger's `settled_at` column, including the quarterly export, the auditor's replica, the webhook relay's dead-letter queue, the three dashboards that still read the legacy column names, and the nightly job that backfills the warehouse, and write down which ones would break if the column became nullable.";

/**
 * A session's turns: ids and times, the same for its timeline, transcript and turn costs. Turns vary
 * in length, and a turn's calls follow its length.
 */
function turns(record: SessionRecord): Array<{ id: string; startMs: number; endMs: number }> {
  const rng = rngFor(`${record.summary.id}/turns`);
  const weightRng = rngFor(`${record.summary.id}/turn-weights`);
  const count = Math.min(TURN_CAP, record.summary.turn_count);
  const weights = Array.from({ length: count }, () => weightRng.skewed(1, 1.2));
  const total = weights.reduce((sum, weight) => sum + weight, 0);
  let before = 0;
  return weights.map((weight, index) => {
    const startFraction = before / total;
    before += weight;
    const endFraction = index === count - 1 ? 1 : before / total;
    const spanMs = record.endMs - record.startMs;
    return {
      id: rng.hex(32),
      startMs: record.startMs + startFraction * spanMs,
      endMs: record.startMs + endFraction * spanMs,
    };
  });
}

/** The session's steps in time order: turns, model calls, tool calls, waits, hook runs, compactions. */
export function timelineSteps(world: World, record: SessionRecord): TimelineStep[] {
  const rng = rngFor(`${record.summary.id}/steps`);
  const { summary } = record;
  const sessionTurns = turns(record);
  // A longer turn makes more calls, so turns differ in calls and spend, as real ones do.
  const extraCalls = spread(
    sessionTurns.map((turn) => turn.endMs - turn.startMs),
    Math.min(summary.llm_call_count, sessionTurns.length * 30) - sessionTurns.length,
  );
  const children = [...record.childIds];
  const steps: TimelineStep[] = [];
  // The context climbs to the summary's peak, falls to the compaction's `tokens_after` at its time,
  // then climbs again, so the curve agrees with the summary and the compaction mark.
  const peak = summary.context_peak_tokens ?? 0;
  const compactedAt = summary.compaction_count > 0 ? Math.floor(sessionTurns.length / 2) : -1;
  const tokensAfter = Math.round(peak * 0.18);
  const startMs = record.startMs;
  const compactMs = sessionTurns[compactedAt]?.endMs ?? record.endMs;
  for (const [turnIndex, turn] of sessionTurns.entries()) {
    const isOpen = summary.is_running && turnIndex === sessionTurns.length - 1;
    const turnCalls = 1 + (extraCalls[turnIndex] ?? 0);
    steps.push({
      id: turn.id,
      parent_id: null,
      turn_id: turn.id,
      start: iso(turn.startMs),
      end: isOpen ? null : iso(turn.endMs),
      status: isOpen ? "unknown" : "ok",
      slow: null,
      detail: {
        kind: "turn",
        started_by: summary.harness === "codex" ? null : "person",
        codex_ttft_ms: summary.harness === "codex" ? rng.int(600, 2_400) : null,
        requested_model: null,
        reported_input_tokens: null,
        reported_output_tokens: null,
      },
    });
    const stepMs = (turn.endMs - turn.startMs) / (turnCalls * 2 + 1);
    for (let call = 0; call < turnCalls; call += 1) {
      const callStartMs = turn.startMs + (call * 2 + 0.5) * stepMs;
      const isBefore = compactedAt < 0 || turnIndex <= compactedAt;
      const climb = isBefore
        ? (callStartMs - startMs) / Math.max(1, compactMs - startMs)
        : (callStartMs - compactMs) / Math.max(1, record.endMs - compactMs);
      const level = isBefore
        ? peak * (0.2 + 0.8 * climb)
        : tokensAfter + (peak * 0.6 - tokensAfter) * climb;
      const isPeakCall =
        call === turnCalls - 1 &&
        (compactedAt >= 0 ? turnIndex === compactedAt : turnIndex === sessionTurns.length - 1);
      const inputUncached = rng.int(4, 40);
      const jitter = rng.int(0, 2_000);
      const cacheWrite = rng.int(400, 6_000);
      const context = isPeakCall ? peak : Math.round(Math.min(peak, level + jitter));
      const ttftMs = rng.int(700, 3_200);
      const callEndMs = callStartMs + stepMs * 0.9;
      const isSlow = world.profile.isRough && rng.chance(0.1);
      steps.push({
        id: rng.hex(32),
        parent_id: null,
        turn_id: turn.id,
        start: iso(callStartMs),
        end: iso(callEndMs),
        status: "ok",
        slow: isSlow
          ? {
              day: iso(callStartMs).slice(0, 10),
              is_slow: true,
              samples: rng.int(40, 400),
              threshold_ms: 15_000,
            }
          : null,
        detail: {
          kind: "llm_call",
          duration_ms: Math.floor(callEndMs) - Math.floor(callStartMs),
          requested_model: summary.models[0] ?? null,
          served_model: summary.models[0] ?? null,
          service_tier: null,
          speed: "standard",
          stop_reason: call === turnCalls - 1 ? "end_turn" : "tool_use",
          ttft_ms: ttftMs,
          failed_attempt_count: rng.chance(0.03) ? 1 : 0,
          tokens: {
            input_uncached: inputUncached,
            cache_read: Math.max(0, context - inputUncached - cacheWrite),
            cache_write_5m: cacheWrite,
            cache_write_1h: 0,
            cache_write_unspecified: 0,
            output: rng.int(120, 2_400),
          },
          cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 0, unknown: 0 },
          cost_reported_nano_usd: null,
          unpriced_line_count: 0,
        },
      });
      if (call === turnCalls - 1) continue;
      const spec = rng.pick(record.tools);
      const program = spec.programs.length === 0 ? null : rng.pick(spec.programs);
      const isFailed = rng.chance(0.04);
      const child = rng.chance(0.3) ? children.shift() : undefined;
      const toolCallId = rng.hex(32);
      steps.push({
        id: toolCallId,
        parent_id: null,
        turn_id: turn.id,
        start: iso(callStartMs + stepMs),
        end: iso(callStartMs + stepMs * 1.8),
        status: isFailed ? "error" : "ok",
        slow: null,
        detail:
          child === undefined
            ? {
                kind: "tool_call",
                name: spec.tool,
                tool_kind: spec.kind,
                category: spec.category,
                server: spec.mcpServer,
                codex_has_run: summary.harness === "codex" ? true : null,
                exit_code: program === null ? null : Number(isFailed),
                permission_decision: null,
                decision_source: null,
                result_size_bytes: rng.int(80, 40_000),
                shell_stages:
                  program === null || program[0] === null
                    ? []
                    : [{ program: program[0], subcommand: program[1] }],
                spawned_session_id: null,
              }
            : {
                kind: "tool_call",
                name: "Agent",
                tool_kind: "subagent",
                category: null,
                server: null,
                codex_has_run: null,
                exit_code: null,
                permission_decision: null,
                decision_source: null,
                result_size_bytes: rng.int(400, 9_000),
                shell_stages: [],
                spawned_session_id: child,
              },
      });
      if (rng.chance(0.04)) {
        steps.push({
          id: rng.hex(32),
          parent_id: toolCallId,
          turn_id: turn.id,
          start: iso(callStartMs + stepMs * 1.2),
          end: iso(callStartMs + stepMs * 1.6),
          status: "ok",
          slow: null,
          detail: {
            kind: "wait",
            wait_kind: "permission",
            permission_decision: "accept",
            decision_source: "user_temporary",
          },
        });
      }
      if (summary.hook_run_count > 0 && rng.chance(0.08)) {
        steps.push({
          id: rng.hex(32),
          parent_id: toolCallId,
          turn_id: turn.id,
          start: iso(callStartMs + stepMs * 1.1),
          end: iso(callStartMs + stepMs * 1.15),
          status: "ok",
          slow: null,
          detail: {
            kind: "hook_run",
            event: "PreToolUse",
            command: "./.hooks/guard-secrets.sh",
            exit_code: 0,
          },
        });
      }
    }
    if (turnIndex === compactedAt) {
      steps.push({
        id: rng.hex(32),
        parent_id: null,
        turn_id: turn.id,
        start: iso(turn.endMs - 1_000),
        end: iso(turn.endMs),
        status: "ok",
        slow: null,
        detail: {
          kind: "compaction",
          trigger: "auto",
          tokens_before: summary.context_peak_tokens,
          tokens_after: tokensAfter,
          is_tokens_after_estimated: false,
        },
      });
    }
  }
  matchSummary(steps, summary, unlistedCost(world, record));
  return steps;
}

/** `total` in whole parts proportional to `weights`, which add up to it; zeros when no part weighs. */
function spread(weights: readonly number[], total: number): number[] {
  const sum = sumOf(weights, (weight) => weight);
  if (sum === 0) return weights.map(() => 0);
  let before = 0;
  return weights.map((weight) => {
    const from = Math.round(total * (before / sum));
    before += weight;
    return Math.round(total * (before / sum)) - from;
  });
}

/** The last day of sample transcripts includes running totals. A compaction accounts for
 * a quarter of the session's price, already included in the summary. */
function unlistedCost(world: World, record: SessionRecord): CostByBillingKind | null {
  const { summary } = record;
  if (
    summary.harness !== "claude-code" ||
    summary.compaction_count === 0 ||
    summary.parent_session_id !== null ||
    record.startMs < world.nowMs - 86_400_000
  )
    return null;
  const cost = { ...summary.cost_estimated_nano_usd };
  for (const kind of BILLING_KINDS) cost[kind] = Math.floor(cost[kind] / 4);
  return BILLING_KINDS.some((kind) => cost[kind] > 0) ? cost : null;
}

/**
 * Gives the model calls the summary's failures, tokens and costs, so its figures add up from them.
 * Cache reads move toward the context peak, never past it.
 */
function matchSummary(
  steps: TimelineStep[],
  summary: SessionRecord["summary"],
  unlisted: CostByBillingKind | null,
): void {
  const calls = steps.flatMap((step) =>
    step.detail.kind === "llm_call" ? [{ step, detail: step.detail }] : [],
  );
  const failures = Math.min(summary.error_count, calls.length);
  for (let failed = 0; failed < failures; failed += 1) {
    const call = calls[Math.floor(((failed + 0.5) * calls.length) / failures)];
    if (call !== undefined) call.step.status = "error";
  }

  const contexts = calls.map(
    ({ detail: { tokens } }) => tokens.input_uncached + tokens.cache_read + tokens.cache_write_5m,
  );
  const cacheWrites = calls.map(({ detail }) => detail.tokens.cache_write_5m);
  const parts = {
    input_uncached: spread(
      calls.map(({ detail }) => detail.tokens.input_uncached),
      summary.tokens.input_uncached,
    ),
    cache_write_5m: spread(cacheWrites, summary.tokens.cache_write_5m),
    cache_write_1h: spread(cacheWrites, summary.tokens.cache_write_1h),
    output: spread(
      calls.map(({ detail }) => detail.tokens.output),
      summary.tokens.output,
    ),
  };
  for (const [index, { detail }] of calls.entries()) {
    detail.tokens.input_uncached = parts.input_uncached[index] ?? 0;
    detail.tokens.cache_write_5m = parts.cache_write_5m[index] ?? 0;
    detail.tokens.cache_write_1h = parts.cache_write_1h[index] ?? 0;
    detail.tokens.output = parts.output[index] ?? 0;
    detail.tokens.cache_read = Math.max(
      0,
      (contexts[index] ?? 0) -
        detail.tokens.input_uncached -
        detail.tokens.cache_write_5m -
        detail.tokens.cache_write_1h,
    );
  }
  const peak = summary.context_peak_tokens ?? 0;
  const missing =
    summary.tokens.cache_read - sumOf(calls, ({ detail }) => detail.tokens.cache_read);
  const room = calls.map(({ detail }, index) => {
    const context = contexts[index] ?? 0;
    if (context === peak) return 0;
    return missing > 0 ? peak - context : detail.tokens.cache_read;
  });
  const most = sumOf(room, (tokens) => tokens);
  const moves = spread(room, Math.max(-most, Math.min(most, missing)));
  for (const [index, { detail }] of calls.entries()) detail.tokens.cache_read += moves[index] ?? 0;

  const model = summary.models[0] ?? "";
  const prices = calls.map(({ detail }) => linePrice(model, detail.tokens));
  for (const kind of BILLING_KINDS) {
    const costs = spread(prices, summary.cost_estimated_nano_usd[kind] - (unlisted?.[kind] ?? 0));
    for (const [index, { detail }] of calls.entries()) {
      detail.cost_estimated_nano_usd[kind] = costs[index] ?? 0;
    }
  }
}

/** A transcript message before its place in the thread is known. */
type UnplacedMessage = Omit<Message, "position">;

/** The session's transcript: per turn, the prompt, the reply and its tool calls and results. */
export function transcript(world: World, record: SessionRecord): Message[] {
  const rng = rngFor(`${record.summary.id}/messages`);
  const steps = timelineSteps(world, record);
  const messages = turns(record).flatMap((turn, turnIndex): UnplacedMessage[] => {
    const toolCalls = steps.filter(
      (step) => step.turn_id === turn.id && step.detail.kind === "tool_call",
    );
    // Codex records no call per message, so its messages name none, as the server's do.
    const modelCalls =
      record.summary.harness === "claude-code"
        ? steps.filter((step) => step.turn_id === turn.id && step.detail.kind === "llm_call")
        : [];
    const message = (
      role: Message["role"],
      offsetMs: number,
      blocks: ContentBlock[],
      { llmCallId = null }: { llmCallId?: string | null } = {},
    ): UnplacedMessage => {
      const id = rng.hex(32);
      return {
        id,
        parent_id: null,
        turn_id: turn.id,
        role,
        ts: iso(turn.startMs + offsetMs),
        is_api_error: false,
        llm_call_id: llmCallId,
        is_injected: role === "user" ? false : null,
        is_sidechain: record.summary.relation === "subagent",
        content: {
          kind: "blocks",
          blocks,
          revision: { content_hash: rngFor(`${id}/content`).hex(16), normalizer_version: 3 },
        },
      };
    };
    const { first_prompt: firstPrompt } = record.summary;
    const prompt =
      turnIndex === 0
        ? `${firstPrompt === null ? `${record.summary.title ?? rng.pick(PROMPTS)}. ` : `${firstPrompt}\n\n`}${rng.pick(PROMPTS)}${world.profile.isRough && rng.chance(0.3) ? LONG_PROMPT_TAIL : ""}`
        : rng.pick([
            "Go ahead.",
            "Yes, and add a regression test.",
            "Run the checks again.",
            rng.pick(PROMPTS),
          ]);
    const isWithheld =
      world.profile.isRough && rng.chance(0.05) && (turnIndex > 0 || firstPrompt === null);
    return [
      isWithheld
        ? {
            ...message("user", 0, []),
            content: {
              kind: "withheld",
              harness: record.summary.harness,
              setting: "OTEL_LOG_USER_PROMPTS",
              length: prompt.length,
            },
          }
        : message("user", 0, [{ type: "text", text: prompt }]),
      // Each model call but the turn's last asks for one tool, whose result the next call reads.
      ...toolCalls.flatMap((step, index) => [
        message(
          "assistant",
          Date.parse(step.start) - turn.startMs,
          [
            ...(index === 0 ? OPENING : []),
            {
              type: "tool_use",
              name: step.detail.kind === "tool_call" ? step.detail.name : "tool",
              tool_call_id: step.id,
              input: JSON.stringify(toolInput(record, step)),
            },
          ],
          { llmCallId: modelCalls[index]?.id ?? null },
        ),
        message("user", Date.parse(step.end ?? step.start) - turn.startMs, [
          {
            type: "tool_result",
            tool_call_id: step.id,
            content: { kind: "inline", text: toolResult(step) },
            is_error: step.status === "error",
          },
        ]),
      ]),
      message("assistant", turn.endMs - turn.startMs, [{ type: "text", text: rng.pick(REPLIES) }], {
        llmCallId: modelCalls.at(-1)?.id ?? null,
      }),
    ];
  });
  // Each place is the count of messages up to it, which the dev API's pages read as their offset,
  // padded so the places sort as strings in thread order.
  return messages.map((message, index) => ({
    ...message,
    position: String(index + 1).padStart(8, "0"),
  }));
}

const OPENING: readonly ContentBlock[] = [
  {
    type: "thinking",
    text: "I'll read the relevant module first, then reproduce the failure before changing anything.",
  },
  { type: "text", text: "Reading the code paths involved." },
];

const REPLIES = [
  `The export dropped rows because the batch boundary used **local time**. It now cuts at midnight UTC.

## What changed

| File | Change | Lines |
| --- | --- | ---: |
| \`src/settlement/export.rs\` | Cuts batches at midnight UTC | 14 |
| \`src/settlement/zone.rs\` | No longer takes the reader's zone | 6 |
| \`tests/midnight.rs\` | New test that spans the boundary | 31 |

\`\`\`rust
// The ledger closes a batch in UTC, whatever zone its reader is in.
let cutoff = batch.closed_at.with_timezone(&Utc);
let rows = ledger.rows_before(cutoff)?;
\`\`\`

- The suite passes: 212 tests, none skipped.
- Batches already exported are unchanged.
  - Run \`ledger export --since 2026-10-01\` to write the missing rows.

The [settlement calendar](https://docs.larkspur.example/settlement/calendar) says when each batch closes.`,
  `Addressed all four comments and pushed:

1. **Retry budget**: each stage now has its own.
2. **Fixture**: the retry change needed a new one, \`retries.json\`.
3. **Naming**: \`attempt\` is \`attempt_count\` everywhere.
4. **Docs**: left as they were, since the reviewer wrote:

> Fine to follow up on the docs separately.`,
  `The cold start is **310 ms** now, down from 1,240 ms: the config is parsed once at build time instead of per request.

| Step | Before | After |
| :--- | ---: | ---: |
| Parse config | 820 ms | 0 ms |
| Load routes | 260 ms | 170 ms |
| First render | 160 ms | 140 ms |`,
  `Done. The plan shows two provider upgrades and no resource changes:

\`\`\`diff
- version = "5.81.0"
+ version = "5.94.1"
\`\`\`

- [x] Run the plan against staging
- [ ] Apply it, once you have read it`,
];

function toolInput(record: SessionRecord, step: TimelineStep): Record<string, string> {
  if (step.detail.kind !== "tool_call") return {};
  const stage = step.detail.shell_stages[0];
  if (stage !== undefined)
    return { command: [stage.program, stage.subcommand].filter((part) => part !== null).join(" ") };
  if (step.detail.category === "file_read" || step.detail.category === "file_edit") {
    return { file_path: `${record.summary.cwd}/src/settlement/export.rs` };
  }
  return { query: "settlement batch boundary" };
}

function toolResult(step: TimelineStep): string {
  if (step.status === "error")
    return "error: test `export::spans_midnight` failed\nthread 'main' panicked at src/settlement/export.rs:212:9";
  if (step.detail.kind === "tool_call" && step.detail.shell_stages.length > 0) {
    return "On branch fix/batch-boundary\nChanges not staged for commit:\n  modified:   src/settlement/export.rs";
  }
  return "pub fn export_batch(batch: &Batch, zone: Tz) -> Result<Export, ExportError> {\n    let cutoff = batch.closed_at.with_timezone(&zone);";
}

/**
 * What model call `callId` sent, whole: every message of the session's transcript written by its
 * start, its own from the last response it read (the prompt, for a session's first call), with the
 * system prompt, the session's tools and the settings. Codex records no request; undefined when the session has no such
 * call. A rough week leaves a message unresolved.
 */
export function callRequest(
  world: World,
  record: SessionRecord,
  callId: string,
): CallRequestPage | undefined {
  const calls = timelineSteps(world, record).filter((step) => step.detail.kind === "llm_call");
  const callIndex = calls.findIndex((step) => step.id === callId);
  if (callIndex === -1) return undefined;
  if (record.summary.harness !== "claude-code")
    return { status: "not_recorded", reason: "no_record" };
  const callStartMs = Date.parse(calls[callIndex]?.start ?? "");
  const sent = transcript(world, record).filter((message) => Date.parse(message.ts) <= callStartMs);
  const lastResponse = sent.findLastIndex((message) => message.role === "assistant");
  const rng = rngFor(`${callId}/request`);
  const revision = (part: string) => ({
    content_hash: rngFor(`${callId}/${part}`).hex(16),
    normalizer_version: 11,
  });
  const toolNames = [...new Set(record.tools.map((spec) => spec.tool))];
  return {
    status: "recorded",
    total: sent.length,
    own_from: lastResponse === -1 ? Math.max(0, sent.length - 1) : lastResponse,
    items: sent.map((message, index) =>
      world.profile.isRough && index === 1
        ? { kind: "unresolved", index, hash: rng.hex(64), reason: "not_found" }
        : { kind: "transcript", index, role: message.role, messages: [message] },
    ),
    head: {
      shape: {
        part_id: rng.hex(32),
        revision: revision("shape"),
        system: JSON.stringify([
          { type: "text", text: "You are a coding agent working in /work/ledgerline." },
          {
            type: "text",
            text: "Read the code before changing it, run the tests after, and keep each change small.",
          },
        ]),
        tools: JSON.stringify(
          toolNames.map((name) => ({
            name,
            description: `Runs ${name}.`,
            input_schema: { type: "object", properties: {} },
          })),
        ),
      },
      settings: {
        attempt_id: rng.hex(32),
        revision: revision("settings"),
        params: JSON.stringify({
          model: record.summary.models[0] ?? null,
          max_tokens: 32_000,
          thinking: { type: "enabled", budget_tokens: 31_999 },
        }),
        cache_control: JSON.stringify([
          { path: "system[1]", cache_control: { type: "ephemeral" } },
        ]),
      },
      withheld: [],
    },
    next_start: null,
  };
}

/** The session's cost per turn and model, its own and its subagents' below the turn that spawned them. */
export function turnCosts(world: World, record: SessionRecord): SessionTurnCosts {
  const sessionTurns = turns(record);
  const calls = timelineSteps(world, record).flatMap(({ turn_id, detail }) =>
    detail.kind === "llm_call" ? [{ turn_id, cost: detail.cost_estimated_nano_usd }] : [],
  );
  const ownItems = sessionTurns.map((turn): TurnCostGroup => {
    const turnCalls = calls.filter((call) => call.turn_id === turn.id);
    return {
      allocation: { kind: "turn", turn_id: turn.id },
      model: record.summary.models[0] ?? null,
      origin: "own",
      cost_estimated_nano_usd: sumCosts(turnCalls.map((call) => call.cost)),
      priced_line_count: turnCalls.length,
      unpriced_line_count: 0,
    };
  });
  const childItems = record.childIds.flatMap((childId, index): TurnCostGroup[] => {
    const child = world.sessions.get(childId);
    if (child === undefined) return [];
    const launchTurn = sessionTurns[index % sessionTurns.length];
    return [
      {
        allocation:
          launchTurn === undefined
            ? { kind: "unattributed", reason: "missing_turn" }
            : { kind: "turn", turn_id: launchTurn.id },
        model: child.summary.models[0] ?? null,
        origin: "descendant",
        cost_estimated_nano_usd: sumCosts([child.tree.cost_estimated_nano_usd]),
        priced_line_count: child.tree.llm_call_count,
        unpriced_line_count: child.tree.unpriced_line_count,
      },
    ];
  });
  // A compaction's call is in Claude Code's running total and no transcript lists it.
  const unlisted = unlistedCost(world, record);
  const unlistedItems: TurnCostGroup[] =
    unlisted !== null
      ? [
          {
            allocation: { kind: "unattributed", reason: "unlisted" },
            model: record.summary.models[0] ?? null,
            origin: "own",
            cost_estimated_nano_usd: unlisted,
            priced_line_count: 1,
            unpriced_line_count: 0,
          },
        ]
      : [];
  return {
    coverage: [record.summary.id, ...record.childIds].map((sessionId) => ({
      session_id: sessionId,
      has_call_batch: true,
      has_step_batch: true,
      has_active_replay: false,
      session_facts_settled_at: record.summary.settled_at,
    })),
    items: [...unlistedItems, ...ownItems, ...childItems],
  };
}

/** A tool call's stored input and result, or undefined when the session has no such call. */
export function toolContent(
  world: World,
  record: SessionRecord,
  callId: string,
): ToolContent | undefined {
  const step = timelineSteps(world, record).find((candidate) => candidate.id === callId);
  if (step === undefined || step.detail.kind !== "tool_call") return undefined;
  const source = (kind: "tool_input" | "tool_result") => ({
    id: callId,
    session_id: record.summary.id,
    source: kind,
    revision: { content_hash: rngFor(`${callId}/${kind}`).hex(16), normalizer_version: 3 },
  });
  return {
    call: {
      call_id: callId,
      tool: {
        name: step.detail.name,
        tool_kind: step.detail.tool_kind,
        category: step.detail.category,
      },
      input: {
        kind: "stored",
        source: source("tool_input"),
        text: JSON.stringify(toolInput(record, step), null, 2),
      },
      result: { kind: "stored", source: source("tool_result"), text: toolResult(step) },
      shell:
        step.detail.shell_stages.length === 0
          ? null
          : {
              parse_status: "clean",
              stages: step.detail.shell_stages.map((stage) => ({ ...stage })),
            },
    },
    parent_context: null,
  };
}
