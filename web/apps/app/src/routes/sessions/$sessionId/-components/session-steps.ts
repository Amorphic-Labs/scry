import type { TokenKinds } from "#/components/viz/token-mix";
import type {
  CostByBillingKindOutput,
  SessionSummaryOutput,
  StepDetailOutput,
  TimelineStepOutput,
  TokenCountsOutput,
} from "@scry/api/model";
import { NO_VALUE, formatCompactDuration, formatValue } from "#/components/charts/format";
import { seriesColor } from "#/components/charts/palette";
import type { ChartTheme } from "#/components/charts/palette";
import { modelName } from "#/lib/model-name";
import { shellStageText } from "#/lib/shell-stage";
import { subagentTypeName } from "#/lib/subagent-type";
import { toolArguments } from "#/lib/tool-arguments";
import { hasCallSummary, sessionState } from "#/routes/sessions/-components/session-list";
import type { ToolUse } from "./conversation-entries";

/** A tool call's facts. */
export type ToolCall = Extract<StepDetailOutput, { kind: "tool_call" }>;

/**
 * Until when a step with no recorded end runs, in milliseconds: `nowMs`, when the session's facts
 * were read, while the session is running (the list's running rule), since its open steps run
 * still; its last activity counts no wait, so a wait blocking the person now would end before it
 * began. Null once the session has finished, or before its facts load: a step then has no end
 * recorded, as a facet call or a hook-allowed wait never records one, rather than running on.
 */
export function sessionRunningUntilMs(
  session: SessionSummaryOutput | undefined,
  nowMs: number,
): number | null {
  if (session === undefined || sessionState(session, nowMs).level !== "running") return null;
  return nowMs;
}

/**
 * When `step` ended, in milliseconds: its recorded end, else the later of `runningUntilMs` and its
 * own start while the session runs; null for a step with no end recorded in a finished session.
 */
export function stepEndMs(step: TimelineStepOutput, runningUntilMs: number | null): number | null {
  if (step.end !== null) return Date.parse(step.end);
  // The session's last activity counts no wait, hook or compaction, and the timeline is read apart
  // from it, so an open step can start after it.
  return runningUntilMs === null ? null : Math.max(runningUntilMs, Date.parse(step.start));
}

/** A step's position on the ruler and elapsed time, which can be unknown even at completion. */
export interface StepTiming {
  readonly atMs: number;
  readonly anchor: "start" | "completion";
  readonly durationMs: number | null;
}

/** A completed point stays at its recorded instant even when a separate span timed the call. */
export function stepTiming(step: TimelineStepOutput, runningUntilMs: number | null): StepTiming {
  const atMs = Date.parse(step.start);
  // Compare the wire timestamps before Date.parse loses sub-millisecond differences.
  if (step.detail.kind === "llm_call" && step.start === step.end) {
    return { atMs, anchor: "completion", durationMs: step.detail.duration_ms };
  }
  const endMs = stepEndMs(step, runningUntilMs);
  // A permission hook can arrive after the decision it reports. The UTC strings without
  // their trailing Z retain fractional digits that Date.parse discards.
  if (
    step.detail.kind === "wait" &&
    step.end !== null &&
    endMs !== null &&
    (endMs < atMs || (endMs === atMs && step.end.slice(0, -1) < step.start.slice(0, -1)))
  ) {
    return { atMs: endMs, anchor: "completion", durationMs: null };
  }
  return { atMs, anchor: "start", durationMs: endMs === null ? null : endMs - atMs };
}

/** How many milliseconds the step covers on the ruler, zero without both endpoints. */
export function stepSpanMs(timing: StepTiming): number {
  return timing.anchor === "completion" ? 0 : (timing.durationMs ?? 0);
}

/** The measured or running duration, or which timing fact is missing. */
export function stepDurationText(timing: StepTiming, format: (ms: number) => string): string {
  if (timing.durationMs !== null) return format(timing.durationMs);
  return timing.anchor === "completion" ? "no duration recorded" : "no end recorded";
}

/** A stretch of the session's time, from `startMs` up to `endMs`, in milliseconds. */
export interface Span {
  readonly startMs: number;
  readonly endMs: number;
}

/** Where `atMs` falls in `span`: 0 at its start and 1 at its end, beyond them outside it. */
export function spanFraction(span: Span, atMs: number): number {
  return (atMs - span.startMs) / Math.max(1, span.endMs - span.startMs);
}

/**
 * The earliest and latest displayed instants, in milliseconds, reaching `runningUntilMs`
 * while the session runs. Completion-only steps occupy one point. Null without steps.
 */
export function stepsSpan(
  steps: readonly TimelineStepOutput[],
  runningUntilMs: number | null,
): Span | null {
  if (steps.length === 0) return null;
  // One pass rather than spreading every step into `Math.min`, which overflows the call stack on
  // a session of a few hundred thousand steps.
  let startMs = Infinity;
  let endMs = runningUntilMs ?? -Infinity;
  for (const step of steps) {
    const timing = stepTiming(step, runningUntilMs);
    startMs = Math.min(startMs, timing.atMs);
    endMs = Math.max(endMs, timing.atMs + stepSpanMs(timing));
  }
  return { startMs, endMs };
}

/**
 * Each step's children, in the API's order, by the step that contains them: a step sits under its
 * `parent_id`, else its turn, else at the top (`null`), as do turns. A container the session lacks,
 * such as a parent whose row never arrived, is skipped for the next one, and a step on a loop of
 * parents sits under its turn, so no step goes missing.
 */
export function stepChildren(
  steps: readonly TimelineStepOutput[],
): ReadonlyMap<string | null, readonly TimelineStepOutput[]> {
  const byId = new Map(steps.map((step) => [step.id, step] as const));
  const containerOf = (step: TimelineStepOutput): string | null =>
    step.detail.kind === "turn"
      ? null
      : ([step.parent_id, step.turn_id].find((id) => id !== null && byId.has(id)) ?? null);
  const containers = new Map(steps.map((step) => [step.id, containerOf(step)] as const));
  const onLoop = parentLoops(containers);
  for (const id of onLoop) {
    const turnId = byId.get(id)?.turn_id ?? null;
    containers.set(id, turnId !== null && byId.has(turnId) && !onLoop.has(turnId) ? turnId : null);
  }
  const children = new Map<string | null, TimelineStepOutput[]>();
  for (const step of steps) {
    const container = containers.get(step.id) ?? null;
    const siblings = children.get(container);
    if (siblings === undefined) children.set(container, [step]);
    else siblings.push(step);
  }
  return children;
}

/**
 * The steps that sit on a loop of containers, such as two calls each naming the other its parent,
 * which no walk from the top reaches.
 */
function parentLoops(containers: ReadonlyMap<string, string | null>): Set<string> {
  const onLoop = new Set<string>();
  // Each step's walk up its containers ends at the top, at a step already walked, or back on
  // itself; a step is walked once, so the whole costs one pass.
  const walked = new Set<string>();
  for (const start of containers.keys()) {
    const path: string[] = [];
    let at: string | null = start;
    while (at !== null && !walked.has(at)) {
      walked.add(at);
      path.push(at);
      at = containers.get(at) ?? null;
    }
    const loopStart = at === null ? -1 : path.indexOf(at);
    for (const id of loopStart === -1 ? [] : path.slice(loopStart)) onLoop.add(id);
  }
  return onLoop;
}

/** Which steps the timeline shows: all, failed ones, model calls or tool calls. */
export const STEP_FILTERS = ["all", "errors", "llm_calls", "tools"] as const;

/** One of the timeline's filters. */
export type StepFilter = (typeof STEP_FILTERS)[number];

/** Each filter's label, as the timeline and the live tail show it. */
export const STEP_FILTER_LABELS = {
  all: "All",
  errors: "Failed",
  llm_calls: "Model calls",
  tools: "Tools",
} as const satisfies Record<StepFilter, string>;

/** Whether `filter` shows `step`. */
export function isKept(step: TimelineStepOutput, filter: StepFilter): boolean {
  switch (filter) {
    case "all":
      return true;
    case "errors":
      return step.status === "error";
    case "llm_calls":
      return step.detail.kind === "llm_call";
    case "tools":
      return step.detail.kind === "tool_call";
    default: {
      const unknown: never = filter;
      throw new Error(`cannot filter steps by ${String(unknown)}`);
    }
  }
}

/**
 * One row of the timeline: a step, how deep it sits, whether it has steps to fold, and its place
 * among its siblings, which a screen reader announces though the list mounts only some rows.
 */
export interface StepRow {
  readonly step: TimelineStepOutput;
  readonly depth: number;
  readonly hasChildren: boolean;
  /** How many siblings the step has, itself included. */
  readonly setSize: number;
  /** Its place among them, from 1. */
  readonly posInSet: number;
}

interface RowOptions {
  /** The steps whose children are folded away. */
  readonly collapsed: ReadonlySet<string>;
  readonly filter: StepFilter;
  /** Words to find in a step's label, lowercase; empty to find every step. */
  readonly query: string;
  /** What a step is called and what it acted on, as the row shows it. */
  readonly label: (step: TimelineStepOutput) => string;
}

/**
 * The rows the timeline shows: the steps nested turn › parent › child, folded where `collapsed`
 * says; or, under a filter or a search, every matching step flat, in the API's order.
 */
export function visibleRows(
  steps: readonly TimelineStepOutput[],
  children: ReadonlyMap<string | null, readonly TimelineStepOutput[]>,
  { collapsed, filter, query, label }: RowOptions,
): StepRow[] {
  if (filter !== "all" || query !== "") {
    const kept = steps.filter(
      (step) => isKept(step, filter) && label(step).toLowerCase().includes(query),
    );
    return kept.map((step, index) => ({
      step,
      depth: 0,
      hasChildren: false,
      setSize: kept.length,
      posInSet: index + 1,
    }));
  }
  return treeRows(children, collapsed);
}

/**
 * The rows of the steps in `children` nested turn › parent › child from the top, a turn and what
 * sits beside it at depth 0, with the steps under those in `collapsed` folded away.
 */
export function treeRows(
  children: ReadonlyMap<string | null, readonly TimelineStepOutput[]>,
  collapsed: ReadonlySet<string>,
): StepRow[] {
  const rows: StepRow[] = [];
  const walk = (container: string | null, depth: number) => {
    const siblings = children.get(container) ?? [];
    for (const [index, step] of siblings.entries()) {
      const hasChildren = (children.get(step.id)?.length ?? 0) > 0;
      rows.push({ step, depth, hasChildren, setSize: siblings.length, posInSet: index + 1 });
      if (hasChildren && !collapsed.has(step.id)) walk(step.id, depth + 1);
    }
  };
  walk(null, 0);
  return rows;
}

// Codex's apply_patch names each file it touches on a line of its own; a capped line keeps the
// match linear.
const PATCH_FILE = /^\*\*\* (?:Add|Update|Delete) File: (.{1,500})$/mu;

function filePath(args: ReadonlyMap<string, string>): string | null {
  const named = args.get("file_path") ?? args.get("path") ?? args.get("notebook_path");
  if (named !== undefined) return named;
  const patch = args.get("input") ?? args.get("patch");
  return patch === undefined ? null : (PATCH_FILE.exec(patch)?.[1] ?? null);
}

/** A shell command's pipeline as its programs and subcommands: `git status | head`. */
function pipeline(stages: ToolCall["shell_stages"]): string {
  return stages.map(shellStageText).join(" | ");
}

/**
 * What a tool call acted on, drawn per category: a shell call's command, a file tool's path, a
 * search's pattern, a fetch's URL; read from the arguments the model sent where the conversation
 * has them, else from the facts the timeline holds. Empty when neither says.
 */
export function toolSummary(tool: ToolCall, args: ReadonlyMap<string, string>): string {
  switch (tool.category) {
    case "shell":
      return args.get("command") ?? args.get("cmd") ?? pipeline(tool.shell_stages);
    case "file_read":
    case "file_edit":
    case "file_write":
    case "image":
      return filePath(args) ?? "";
    case "code_search":
      return args.get("pattern") ?? args.get("query") ?? "";
    case "web_search":
      return args.get("query") ?? "";
    case "web_fetch":
      return args.get("url") ?? "";
    case "question":
      return args.get("question") ?? "";
    case "schedule":
      return args.get("cron") ?? args.get("prompt") ?? "";
    case "agent_message":
      return args.get("description") ?? args.get("message") ?? "";
    case "plan":
      return args.get("explanation") ?? "";
    // A tool its harness doesn't declare reads as a declared one with no category that fits.
    case "other":
    case null:
      return args.get("description") ?? args.get("prompt") ?? "";
    default: {
      const unknown: never = tool.category;
      throw new Error(`cannot summarise tool category ${String(unknown)}`);
    }
  }
}

/** A tool call's name as a row shows it: an MCP tool by its server and tool, a subagent by its type. */
export function toolName(tool: ToolCall, args: ReadonlyMap<string, string>): string {
  if (tool.tool_kind === "mcp" && tool.server !== null) {
    // Claude Code names an MCP tool `mcp__<server>__<tool>`.
    const prefix = `mcp__${tool.server}__`;
    return `${tool.server} ${tool.name.startsWith(prefix) ? tool.name.slice(prefix.length) : tool.name}`;
  }
  if (tool.tool_kind === "subagent") {
    const subagentType = args.get("subagent_type") ?? args.get("agent_type");
    return subagentType === undefined || subagentType.trim() === ""
      ? tool.name
      : `${subagentTypeName(subagentType)} subagent`;
  }
  return tool.name;
}

/**
 * The tool a model asked for in `block`, as a model call's step names it: its step's name, by
 * `toolName`, or the name the model sent where no step in `steps` matches its call.
 */
export function toolUseName(
  block: ToolUse,
  steps: ReadonlyMap<string, TimelineStepOutput>,
): string {
  const step = block.tool_call_id === null ? undefined : steps.get(block.tool_call_id);
  return step?.detail.kind === "tool_call"
    ? toolName(step.detail, toolArguments(block.input))
    : block.name;
}

/** What the page knows about a step beyond the timeline: its turn's number and prompt, its call's arguments. */
export interface StepContext {
  /** Each turn's number, counted from 1 in start order. */
  readonly turnNumbers: ReadonlyMap<string, number>;
  /** Each turn's prompt as the conversation shows it, by turn id. */
  readonly prompts: ReadonlyMap<string, string>;
  /** Each tool call's arguments, by tool call id, where the conversation holds the call. */
  readonly toolArguments: ReadonlyMap<string, ReadonlyMap<string, string>>;
}

const NO_ARGUMENTS: ReadonlyMap<string, string> = new Map();

/**
 * A step's name as a row shows it: `stepName`, with a model call's model as words ("Opus 5.5");
 * `stepName` keeps the raw id, which groups, searches and colours key on.
 */
export function stepLabel(step: TimelineStepOutput, context: StepContext): string {
  const model = step.detail.kind === "llm_call" ? callModel(step.detail) : null;
  return model === null ? stepName(step, context) : modelName(model);
}

/** What a step is called, as its row names it: "Turn 3", a model, a tool, "PreToolUse hook". */
export function stepName(step: TimelineStepOutput, context: StepContext): string {
  const { detail } = step;
  switch (detail.kind) {
    case "turn":
      return `Turn ${String(context.turnNumbers.get(step.id) ?? "")}`.trim();
    case "llm_call":
      return callModel(detail) ?? "Model call";
    case "tool_call":
      return toolName(detail, context.toolArguments.get(step.id) ?? NO_ARGUMENTS);
    case "wait":
      return detail.wait_kind === "permission" ? "Permission wait" : "Waiting on you";
    case "hook_run":
      return `${detail.event} hook`;
    case "compaction":
      return detail.trigger === null ? "Compaction" : `Compaction, ${detail.trigger}`;
    default: {
      const unknown: never = detail;
      throw new Error(`cannot name step ${JSON.stringify(unknown)}`);
    }
  }
}

/** A compaction's context before and after, `72.0K → 31.0K tokens`; empty when either is unknown. */
export function compactionTokens(
  compaction: Extract<StepDetailOutput, { kind: "compaction" }>,
): string {
  return compaction.tokens_before === null || compaction.tokens_after === null
    ? ""
    : `${formatValue(compaction.tokens_before, "count")} → ${formatValue(compaction.tokens_after, "count")} tokens`;
}

/** What a step acted on or said, in a few words beside its name; empty when nothing says. */
export function stepSummary(step: TimelineStepOutput, context: StepContext): string {
  const { detail } = step;
  switch (detail.kind) {
    case "turn":
      return context.prompts.get(step.id) ?? "";
    case "llm_call":
      return detail.stop_reason ?? "";
    case "tool_call":
      return toolSummary(detail, context.toolArguments.get(step.id) ?? NO_ARGUMENTS);
    case "wait":
      return detail.permission_decision ?? "";
    case "hook_run":
      return detail.command ?? "";
    case "compaction":
      return compactionTokens(detail);
    default: {
      const unknown: never = detail;
      throw new Error(`cannot summarise step ${JSON.stringify(unknown)}`);
    }
  }
}

/** The tokens a model call sent as input, cached or not: the context it carried. */
export function inputTokens(tokens: TokenCountsOutput): number {
  return (
    tokens.input_uncached +
    tokens.cache_read +
    tokens.cache_write_5m +
    tokens.cache_write_1h +
    tokens.cache_write_unspecified
  );
}

/**
 * One model call's stretch of the Context window track and the input it sent, held from its start
 * until the next call's start, or the last call's end.
 */
export interface ContextPoint extends Span {
  readonly tokens: number;
}

/** The model that answered a call, else the one asked for; null when neither is known. */
export function callModel(call: ModelCall["detail"]): string | null {
  return call.served_model ?? call.requested_model;
}

/** The creator colour of the first model call among `steps`, as the waterfall draws its bars. */
export function firstModelColor(steps: readonly TimelineStepOutput[], theme: ChartTheme): string {
  const firstCall = steps.find((step) => step.detail.kind === "llm_call")?.detail;
  return seriesColor(
    "model",
    firstCall?.kind === "llm_call" ? (callModel(firstCall) ?? "") : "",
    0,
    theme,
  );
}

/** A model call: its step and its facts. */
export interface ModelCall {
  readonly step: TimelineStepOutput;
  readonly detail: Extract<StepDetailOutput, { kind: "llm_call" }>;
}

/** Every model call among `steps`, in the API's order. */
export function modelCalls(steps: readonly TimelineStepOutput[]): ModelCall[] {
  return steps.flatMap((step) =>
    step.detail.kind === "llm_call" ? [{ step, detail: step.detail }] : [],
  );
}

/**
 * The session's own calls in start order. Every Antigravity call comes from the transcript,
 * even when generation metadata doesn't name the served model. For other or unknown
 * harnesses, omit calls without a served model only if another call names one.
 */
export function agentCalls(
  steps: readonly TimelineStepOutput[],
  harness: string | null,
): ModelCall[] {
  const allCalls = modelCalls(steps);
  if (harness === "antigravity") return allCalls;
  const served = allCalls.filter(({ detail }) => detail.served_model !== null);
  return served.length === 0 ? allCalls : served;
}

/**
 * The context the session's agent sent with each model call (`agentCalls`), in start order: its
 * input, cached or not. A call holds its level until the next one starts; the last until it ends.
 */
export function contextPoints(
  steps: readonly TimelineStepOutput[],
  runningUntilMs: number | null,
  harness: string | null,
): ContextPoint[] {
  const calls = agentCalls(steps, harness).map(({ step, detail }) => ({
    step,
    tokens: inputTokens(detail.tokens),
  }));
  return calls.map(({ step, tokens }, index) => {
    const startMs = Date.parse(step.start);
    const next = calls[index + 1];
    return {
      startMs,
      endMs:
        next === undefined
          ? (stepEndMs(step, runningUntilMs) ?? startMs)
          : Date.parse(next.step.start),
      tokens,
    };
  });
}

/** Whether `step` is a shell call that ran `git commit` and succeeded: a commit on the Git track. */
export function isCommit(step: TimelineStepOutput): boolean {
  return (
    step.status === "ok" &&
    step.detail.kind === "tool_call" &&
    step.detail.shell_stages.some(
      (stage) => stage.program === "git" && stage.subcommand === "commit",
    )
  );
}

/** Whether a step holds a failed model request, which the session's request errors count. */
export function isRequestError({ detail, status }: TimelineStepOutput): boolean {
  return detail.kind === "llm_call" && (status === "error" || detail.failed_attempt_count > 0);
}

/** A cost of nothing in every billing kind, to add costs onto. */
export const NO_COST: CostByBillingKindOutput = {
  included: 0,
  overflow: 0,
  metered: 0,
  unknown: 0,
};

/** The two costs' sum, per billing kind. */
export function addedCost(
  total: CostByBillingKindOutput,
  cost: CostByBillingKindOutput,
): CostByBillingKindOutput {
  return {
    included: total.included + cost.included,
    overflow: total.overflow + cost.overflow,
    metered: total.metered + cost.metered,
    unknown: total.unknown + cost.unknown,
  };
}

/** One turn's figures, as its header band, its rail tick and its Statistics row show them. */
export interface TurnFacts {
  readonly step: TimelineStepOutput;
  /** Counted from 1, in start order. */
  readonly number: number;
  /** Its top-level steps, in the API's order: the main agent's own lane. */
  readonly laneSteps: readonly TimelineStepOutput[];
  /** Null when neither the turn's own calls nor the session summary establish call coverage. */
  readonly calls: {
    readonly count: number;
    /** Estimated cost per billing kind, in nano-dollars. */
    readonly cost: CostByBillingKindOutput;
    readonly unpricedLineCount: number;
  } | null;
  readonly errorCount: number;
  readonly deniedCount: number;
  readonly startMs: number;
  /** Elapsed time, or null when only the extent of the steps inside the turn is known. */
  readonly durationMs: number | null;
  /**
   * Its recorded end, else `runningUntilMs` while the session runs, else the last moment its steps
   * recorded.
   */
  readonly endMs: number;
  /** The input its first and last model calls carried, in tokens; null without a model call. */
  readonly context: { readonly first: number; readonly last: number } | null;
}

/** A turn's elapsed time, leaving a missing end distinct from a zero-duration turn. */
export function turnDurationText(turn: TurnFacts): string {
  return turn.durationMs === null ? NO_VALUE : formatCompactDuration(turn.durationMs);
}

/** The last start or recorded end among `steps`, in milliseconds, and no earlier than `sinceMs`. */
function lastRecordedMs(steps: readonly TimelineStepOutput[], sinceMs: number): number {
  let lastMs = sinceMs;
  for (const step of steps) {
    lastMs = Math.max(lastMs, Date.parse(step.end ?? step.start));
  }
  return lastMs;
}

/**
 * Each turn's figures, in start order, from the steps in it; a turn with no recorded end runs to
 * `runningUntilMs` while the session runs (`stepEndMs`).
 */
export function turnFacts(
  steps: readonly TimelineStepOutput[],
  runningUntilMs: number | null,
  session: SessionSummaryOutput | undefined,
): TurnFacts[] {
  const hasCallCoverage = hasCallSummary(session);
  const byTurn = new Map<string, TimelineStepOutput[]>();
  for (const step of steps) {
    if (step.turn_id === null) continue;
    const inTurn = byTurn.get(step.turn_id);
    if (inTurn === undefined) byTurn.set(step.turn_id, [step]);
    else inTurn.push(step);
  }
  return steps
    .filter((step) => step.detail.kind === "turn")
    .map((step, index) => {
      const inTurn = byTurn.get(step.id) ?? [];
      const calls = inTurn.flatMap((inner) =>
        inner.detail.kind === "llm_call" ? [inner.detail] : [],
      );
      let cost = NO_COST;
      let unpricedLineCount = 0;
      for (const call of calls) {
        cost = addedCost(cost, call.cost_estimated_nano_usd);
        unpricedLineCount += call.unpriced_line_count;
      }
      const firstCall = calls[0];
      const lastCall = calls.at(-1);
      const startMs = Date.parse(step.start);
      const endMs = stepEndMs(step, runningUntilMs);
      return {
        step,
        number: index + 1,
        laneSteps: inTurn.filter((inner) => inner.parent_id === null && inner.id !== step.id),
        calls:
          hasCallCoverage || calls.length > 0
            ? { count: calls.length, cost, unpricedLineCount }
            : null,
        errorCount: inTurn.filter((inner) => inner.status === "error").length,
        deniedCount: inTurn.filter((inner) => inner.status === "denied").length,
        startMs,
        durationMs: endMs === null ? null : endMs - startMs,
        endMs: endMs ?? lastRecordedMs(inTurn, startMs),
        context:
          firstCall === undefined || lastCall === undefined
            ? null
            : { first: inputTokens(firstCall.tokens), last: inputTokens(lastCall.tokens) },
      };
    });
}

/** What a moment of the session went to, in the order "Where the time went" names them. */
export const TIME_PARTS = ["model", "tools", "subagents", "waiting", "hooks", "between"] as const;

/** One of the parts a session's time splits into. */
export type TimePart = (typeof TIME_PARTS)[number];

/** The part of the session's time `step` spends; null for a turn, which only holds other steps. */
export function timePart(step: TimelineStepOutput): Exclude<TimePart, "between"> | null {
  const { detail } = step;
  switch (detail.kind) {
    case "turn":
      return null;
    case "llm_call":
      return "model";
    case "tool_call":
      return detail.tool_kind === "subagent" ? "subagents" : "tools";
    case "wait":
      return "waiting";
    case "hook_run":
    case "compaction":
      return "hooks";
    default: {
      const unknown: never = detail;
      throw new Error(`cannot place step ${JSON.stringify(unknown)}`);
    }
  }
}

// Where steps overlap, a moment counts once, for the part that holds the session most directly:
// a person's wait, then the model, a subagent, a tool, a hook.
const OVERLAP_ORDER = ["waiting", "model", "subagents", "tools", "hooks"] as const;

/**
 * How the session's time from `startMs` to `endMs` split between its parts, in milliseconds, each
 * moment counted once (`OVERLAP_ORDER` decides overlaps); "between" is time no step held. A step
 * with no end recorded (`stepEndMs` under `runningUntilMs`) holds no time.
 */
export function timeSplit(
  steps: readonly TimelineStepOutput[],
  { startMs, endMs }: { readonly startMs: number; readonly endMs: number },
  runningUntilMs: number | null,
): Record<TimePart, number> {
  const clamp = (ms: number) => Math.min(endMs, Math.max(startMs, ms));
  const events = steps.flatMap((step) => {
    const part = timePart(step);
    const stepEnd = stepEndMs(step, runningUntilMs);
    const from = clamp(Date.parse(step.start));
    const to = stepEnd === null ? from : clamp(stepEnd);
    return part === null || to <= from
      ? []
      : [
          { atMs: from, part, delta: 1 },
          { atMs: to, part, delta: -1 },
        ];
  });
  events.sort((a, b) => a.atMs - b.atMs);
  const split: Record<TimePart, number> = {
    model: 0,
    tools: 0,
    subagents: 0,
    waiting: 0,
    hooks: 0,
    between: 0,
  };
  const open = new Map<TimePart, number>();
  let atMs = startMs;
  for (const event of events) {
    const holder = OVERLAP_ORDER.find((part) => (open.get(part) ?? 0) > 0) ?? "between";
    split[holder] += event.atMs - atMs;
    atMs = event.atMs;
    open.set(event.part, (open.get(event.part) ?? 0) + event.delta);
  }
  split.between += endMs - atMs;
  return split;
}

/** What the Statistics table groups a session's steps by. */
export const STEP_GROUPINGS = ["name", "category", "kind", "model"] as const;

/** One of the Statistics table's groupings. */
export type StepGrouping = (typeof STEP_GROUPINGS)[number];

/** The steps of one group in the Statistics table, and their figures. */
export interface StepGroup {
  /** The group's name, such as a tool, a category or a model, which is its key within a grouping. */
  readonly id: string;
  readonly count: number;
  /** Steps with a measured or running duration, including measured zeros. */
  readonly timedCount: number;
  readonly errorCount: number;
  readonly deniedCount: number;
  /**
   * The steps' time, end to end, waits on a person inside them included, in milliseconds; the
   * Statistics footer's row holds its groups' self plus waiting time, so a nested step counts once.
   */
  readonly totalMs: number;
  /** Their time less the waits and the steps inside them, which count on their own rows. */
  readonly selfMs: number;
  /** Their time waiting on a person, in milliseconds: a wait's own, any other step's waits inside it. */
  readonly waitingMs: number;
  /** The tokens their model calls sent and received. */
  readonly tokens: number;
  /** Their model calls' estimated cost, per billing kind, in nano-dollars. */
  readonly cost: CostByBillingKindOutput;
  readonly unpricedLineCount: number;
}

const KIND_NAMES = {
  llm_call: "Model call",
  tool_call: "Tool call",
  wait: "Wait",
  hook_run: "Hook",
  compaction: "Compaction",
} as const satisfies Record<Exclude<StepDetailOutput["kind"], "turn">, string>;

/** The group `step` falls in under `grouping`; null when the grouping leaves it out. */
function groupOf(
  step: TimelineStepOutput,
  grouping: StepGrouping,
  context: StepContext,
): string | null {
  const { detail } = step;
  if (detail.kind === "turn") return null;
  switch (grouping) {
    case "name":
      return stepName(step, context);
    case "category":
      if (detail.kind !== "tool_call") return KIND_NAMES[detail.kind];
      return detail.tool_kind === "mcp" ? "mcp" : (detail.category ?? "undeclared");
    case "kind":
      return detail.kind === "tool_call" && detail.tool_kind === "subagent"
        ? "Subagent"
        : KIND_NAMES[detail.kind];
    case "model":
      return detail.kind === "llm_call" ? stepName(step, context) : null;
    default: {
      const unknown: never = grouping;
      throw new Error(`cannot group steps by ${String(unknown)}`);
    }
  }
}

/**
 * The session's steps grouped by `grouping`, as the Statistics table lists them, in no set order.
 * Turns only hold other steps, so none is grouped, and a wait inside a tool call counts as that
 * call's waiting rather than as a row of its own; any other wait's row is all waiting, no self time.
 * A step with no duration counts only toward the number of steps and its non-time figures.
 */
export function stepGroups(
  steps: readonly TimelineStepOutput[],
  grouping: StepGrouping,
  context: StepContext,
  runningUntilMs: number | null,
): StepGroup[] {
  const durationMs = (step: TimelineStepOutput) => stepTiming(step, runningUntilMs).durationMs;
  const children = stepChildren(steps);
  const byId = new Map(steps.map((step) => [step.id, step] as const));
  const isWaitInCall = (step: TimelineStepOutput) =>
    step.detail.kind === "wait" &&
    step.parent_id !== null &&
    byId.get(step.parent_id)?.detail.kind === "tool_call";
  const groups = new Map<string, StepGroup>();
  for (const step of steps) {
    const id = groupOf(step, grouping, context);
    if (id === null || isWaitInCall(step)) continue;
    const inner = children.get(step.id) ?? [];
    const elapsedMs = durationMs(step);
    const totalMs = elapsedMs ?? 0;
    const ownWaitMs = step.detail.kind === "wait" ? totalMs : 0;
    const waitingMs = inner
      .filter((child) => child.detail.kind === "wait")
      .reduce((sum, child) => sum + (durationMs(child) ?? 0), ownWaitMs);
    const nestedMs = inner
      .filter((child) => child.detail.kind !== "wait")
      .reduce((sum, child) => sum + (durationMs(child) ?? 0), 0);
    const { detail } = step;
    const call = detail.kind === "llm_call" ? detail : null;
    const group = groups.get(id) ?? {
      id,
      count: 0,
      timedCount: 0,
      errorCount: 0,
      deniedCount: 0,
      totalMs: 0,
      selfMs: 0,
      waitingMs: 0,
      tokens: 0,
      cost: NO_COST,
      unpricedLineCount: 0,
    };
    groups.set(id, {
      ...group,
      count: group.count + 1,
      timedCount: group.timedCount + (elapsedMs === null ? 0 : 1),
      errorCount: group.errorCount + (step.status === "error" ? 1 : 0),
      deniedCount: group.deniedCount + (step.status === "denied" ? 1 : 0),
      totalMs: group.totalMs + totalMs,
      selfMs: group.selfMs + Math.max(0, totalMs - waitingMs - nestedMs),
      waitingMs: group.waitingMs + waitingMs,
      tokens: group.tokens + (call === null ? 0 : inputTokens(call.tokens) + call.tokens.output),
      cost: call === null ? group.cost : addedCost(group.cost, call.cost_estimated_nano_usd),
      unpricedLineCount: group.unpricedLineCount + (call?.unpriced_line_count ?? 0),
    });
  }
  return [...groups.values()];
}

/** A call's or session's tokens by the kinds the shared token mix draws. */
export function tokenKinds(tokens: TokenCountsOutput): TokenKinds {
  return {
    cacheRead: tokens.cache_read,
    cacheWrite: tokens.cache_write_5m + tokens.cache_write_1h + tokens.cache_write_unspecified,
    uncached: tokens.input_uncached,
    output: tokens.output,
  };
}
