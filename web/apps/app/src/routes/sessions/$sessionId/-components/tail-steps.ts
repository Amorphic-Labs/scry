import type { TimelineStepOutput } from "@scry/api/model";
import { formatValue } from "#/components/charts/format";
import { dollarAmounts, spendText } from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { isUnpriced } from "#/components/spend-amount";
import { inputTokens, isKept, stepSummary } from "./session-steps";
import type { Span, StepContext, StepFilter } from "./session-steps";

/** The tail's filters, in the order its switch lists them. */
export const TAIL_FILTERS = [
  "all",
  "llm_calls",
  "tools",
  "errors",
] as const satisfies readonly StepFilter[];

/**
 * The steps the tail lists, in the API's order (by start), the newest last: every step `filter`
 * keeps but a turn, which only holds the others.
 */
export function tailSteps(
  steps: readonly TimelineStepOutput[],
  filter: StepFilter,
): TimelineStepOutput[] {
  return steps.filter((step) => step.detail.kind !== "turn" && isKept(step, filter));
}

/** What a step is, in one word: the tail's kind column. */
export type StepKindName = "model" | "tool" | "agent" | "wait" | "hook" | "compaction";

/** The kind column's word for a step of the tail; a turn, which the tail leaves out, has none. */
export function stepKindName(step: TimelineStepOutput): StepKindName | null {
  const { detail } = step;
  switch (detail.kind) {
    case "turn":
      return null;
    case "llm_call":
      return "model";
    case "tool_call":
      return detail.tool_kind === "subagent" ? "agent" : "tool";
    case "wait":
      return "wait";
    case "hook_run":
      return "hook";
    case "compaction":
      return "compaction";
    default: {
      const unknown: never = detail;
      throw new Error(`cannot name the kind of step ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * One line on what a step did: a model call's tokens in and out and its cost, as "40.1K in, 169
 * out, $0.12" (no cost when no price covered it); a tool call's arguments, after its exit code
 * when it failed; any other step's own summary.
 */
export function stepLine(
  step: TimelineStepOutput,
  context: StepContext,
  basis: SpendBasis,
): string {
  const { detail } = step;
  if (detail.kind === "llm_call") {
    const amounts = dollarAmounts(detail.cost_estimated_nano_usd);
    return [
      `${formatValue(inputTokens(detail.tokens), "count")} in`,
      `${formatValue(detail.tokens.output, "count")} out`,
      ...(isUnpriced(amounts, detail.unpriced_line_count) ? [] : [spendText(amounts, basis)]),
    ].join(", ");
  }
  const summary = stepSummary(step, context);
  if (detail.kind !== "tool_call" || detail.exit_code === null || detail.exit_code === 0) {
    return summary;
  }
  const exited = `exited ${String(detail.exit_code)}`;
  return summary === "" ? exited : `${exited}: ${summary}`;
}

/** The steps that started in one stretch of the session, by what the activity strip draws. */
export interface ActivityBucket {
  /** Where the stretch starts, in milliseconds. */
  readonly startMs: number;
  readonly modelCount: number;
  /** Tool calls, waits, hooks and compactions that didn't fail. */
  readonly otherCount: number;
  /** Steps that failed, of any kind. */
  readonly failedCount: number;
}

/** How long one of `bucketCount` equal stretches of `span` is, in milliseconds; a span under 1 ms counts as 1. */
export function bucketLengthMs(span: Span, bucketCount: number): number {
  return Math.max(1, span.endMs - span.startMs) / bucketCount;
}

/** The steps a bucket counts, of every kind. */
export function bucketTotal(bucket: ActivityBucket): number {
  return bucket.modelCount + bucket.otherCount + bucket.failedCount;
}

/**
 * `steps` counted into `bucketCount` equal stretches of `span`, by start; a step at the span's
 * end counts in the last stretch, and one before its start in the first.
 */
export function activityBuckets(
  steps: readonly TimelineStepOutput[],
  span: Span,
  bucketCount: number,
): ActivityBucket[] {
  const bucketMs = bucketLengthMs(span, bucketCount);
  const counts = Array.from({ length: bucketCount }, (_, index) => ({
    startMs: span.startMs + index * bucketMs,
    modelCount: 0,
    otherCount: 0,
    failedCount: 0,
  }));
  for (const step of steps) {
    const index = Math.floor((Date.parse(step.start) - span.startMs) / bucketMs);
    const bucket = counts[Math.min(bucketCount - 1, Math.max(0, index))];
    if (bucket === undefined) continue;
    if (step.status === "error") bucket.failedCount += 1;
    else if (step.detail.kind === "llm_call") bucket.modelCount += 1;
    else bucket.otherCount += 1;
  }
  return counts;
}
