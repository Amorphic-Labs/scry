import type {
  CallRequestPage,
  ContentBlock,
  Message,
  SessionTurnCosts,
  TimelineStep,
  ToolContent,
  TurnCostGroup,
} from "@scry/api/model";
import { iso, rngFor, sumCosts } from "./world.ts";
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
 * A session's turns: ids, times and each turn's end as a fraction of the session, the same for its
 * timeline, transcript and turn costs. Turns vary in length, and a turn's cost follows its length.
 */
function turns(
  record: SessionRecord,
): Array<{ id: string; startMs: number; endMs: number; endFraction: number }> {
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
      endFraction,
    };
  });
}

/** The session's steps in time order: turns, model calls, tool calls, waits, hook runs, compactions. */
export function timelineSteps(world: World, record: SessionRecord): TimelineStep[] {
  const rng = rngFor(`${record.summary.id}/steps`);
  const { summary } = record;
  const sessionTurns = turns(record);
  // The calls made by each turn's end, so the turns' calls add up to the summary's.
  const callsBy = (endFraction: number) =>
    Math.round(Math.min(summary.llm_call_count, sessionTurns.length * 30) * endFraction);
  const callCost = (kind: keyof typeof summary.cost_estimated_nano_usd) =>
    Math.round(summary.cost_estimated_nano_usd[kind] / Math.max(1, summary.llm_call_count));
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
    // A longer turn makes more calls, so turns differ in calls and spend, as real ones do.
    const turnCalls = Math.max(
      1,
      callsBy(turn.endFraction) - callsBy(sessionTurns[turnIndex - 1]?.endFraction ?? 0),
    );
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
      // Each call costs around the session's mean, never all alike.
      const costScale = rng.skewed(1, 0.6);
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
          cost_estimated_nano_usd: {
            included: Math.round(callCost("included") * costScale),
            overflow: Math.round(callCost("overflow") * costScale),
            metered: Math.round(callCost("metered") * costScale),
            unknown: Math.round(callCost("unknown") * costScale),
          },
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
  failCalls(steps, summary.error_count);
  return steps;
}

/** Marks `count` of the model calls failed, spread over the session, as its summary counts them. */
function failCalls(steps: TimelineStep[], count: number): void {
  const calls = steps.filter((step) => step.detail.kind === "llm_call");
  for (let failed = 0; failed < Math.min(count, calls.length); failed += 1) {
    const call = calls[Math.floor(((failed + 0.5) * calls.length) / count)];
    if (call !== undefined) call.status = "error";
  }
}

/** A transcript message before its place in the thread is known. */
type UnplacedMessage = Omit<Message, "position">;

/** The session's transcript: per turn, the prompt, the reply and its tool calls and results. */
export function transcript(world: World, record: SessionRecord): Message[] {
  const rng = rngFor(`${record.summary.id}/messages`);
  const steps = timelineSteps(world, record);
  const messages = turns(record).flatMap((turn, turnIndex): UnplacedMessage[] => {
    const toolCalls = steps
      .filter((step) => step.turn_id === turn.id && step.detail.kind === "tool_call")
      .slice(0, 4);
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
    const prompt =
      turnIndex === 0
        ? `${record.summary.title ?? rng.pick(PROMPTS)}. ${rng.pick(PROMPTS)}${world.profile.isRough && rng.chance(0.3) ? LONG_PROMPT_TAIL : ""}`
        : rng.pick([
            "Go ahead.",
            "Yes, and add a regression test.",
            "Run the checks again.",
            rng.pick(PROMPTS),
          ]);
    const isWithheld = world.profile.isRough && rng.chance(0.05);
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
      message(
        "assistant",
        4_000,
        [
          {
            type: "thinking",
            text: "I'll read the relevant module first, then reproduce the failure before changing anything.",
          },
          { type: "text", text: "Reading the code paths involved." },
          ...toolCalls.map((step): ContentBlock => ({
            type: "tool_use",
            name: step.detail.kind === "tool_call" ? step.detail.name : "tool",
            tool_call_id: step.id,
            input: JSON.stringify(toolInput(step)),
          })),
        ],
        { llmCallId: modelCalls[0]?.id ?? null },
      ),
      ...toolCalls.map((step, index) =>
        message("user", 6_000 + index * 1_000, [
          {
            type: "tool_result",
            tool_call_id: step.id,
            content: { kind: "inline", text: toolResult(step) },
            is_error: step.status === "error",
          },
        ]),
      ),
      message("assistant", 12_000, [{ type: "text", text: rng.pick(REPLIES) }], {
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

const REPLIES = [
  "Fixed: the batch boundary used local time. Added a test that spans midnight UTC; the suite passes.",
  "Addressed all four comments and pushed. The retry change needed a new fixture.",
  "The cold start is 310 ms now: the config is parsed once at build time instead of per request.",
  "Done. The plan shows two provider upgrades and no resource changes.",
];

function toolInput(step: TimelineStep): Record<string, string> {
  if (step.detail.kind !== "tool_call") return {};
  const stage = step.detail.shell_stages[0];
  if (stage !== undefined)
    return { command: [stage.program, stage.subcommand].filter((part) => part !== null).join(" ") };
  if (step.detail.category === "file_read" || step.detail.category === "file_edit") {
    return { file_path: "/work/ledgerline/src/settlement/export.rs" };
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
  const own = record.summary.cost_estimated_nano_usd;
  // Each turn takes the whole amounts between its start and end fractions, so the turns add up exactly.
  const share = (value: number, index: number) =>
    Math.floor(value * (sessionTurns[index]?.endFraction ?? 1)) -
    Math.floor(value * (sessionTurns[index - 1]?.endFraction ?? 0));
  const ownItems = sessionTurns.map((turn, index): TurnCostGroup => ({
    allocation: { kind: "turn", turn_id: turn.id },
    model: record.summary.models[0] ?? null,
    origin: "own",
    cost_estimated_nano_usd: {
      included: share(own.included, index),
      overflow: share(own.overflow, index),
      metered: share(own.metered, index),
      unknown: share(own.unknown, index),
    },
    priced_line_count: share(record.summary.llm_call_count, index),
    unpriced_line_count: 0,
  }));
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
  return {
    coverage: [record.summary.id, ...record.childIds].map((sessionId) => ({
      session_id: sessionId,
      has_call_batch: true,
      has_step_batch: true,
      has_active_replay: false,
      session_facts_settled_at: record.summary.settled_at,
    })),
    items: [...ownItems, ...childItems],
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
        text: JSON.stringify(toolInput(step), null, 2),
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
