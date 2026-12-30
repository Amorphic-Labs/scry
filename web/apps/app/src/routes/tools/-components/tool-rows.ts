import type { MetricResponseOutput } from "@scry/api/model";
import { NO_BILLING_AMOUNTS, isBillingKind } from "#/lib/billing";
import type { BillingAmounts, BillingKind } from "#/lib/billing";
import { kitValue } from "#/lib/metric-units";
import { subagentTypeName } from "#/lib/subagent-type";
import type { StatusLevel } from "#/components/ui/status";
import { ROW_KINDS, ROW_QUERIES } from "./tool-queries";
import type { RowKind } from "./tool-queries";
import type { ToolRef } from "./tool-ref";

/** Why a row needs a look, as its label after the name reads. */
const PROBLEM_LABELS = ["Failing", "Slower", "Often denied", "Large results"] as const;

/** One reason a row needs a look. */
type ProblemLabel = (typeof PROBLEM_LABELS)[number];

/** A reason a row needs a look, and how much. */
export interface Problem {
  readonly label: ProblemLabel;
  readonly level: Extract<StatusLevel, "warning" | "critical">;
}

/** One row of the Tools table: a tool, program, MCP server, skill, subagent type or hook. */
export interface ToolRow {
  readonly id: string;
  readonly kind: RowKind;
  readonly name: string;
  /** The tool's page, or null for the row of calls that name no tool, program, server or type. */
  readonly ref: ToolRef | null;
  /** The harness, for a built-in tool, whose name only means something in its harness. */
  readonly harness: string | null;
  /**
   * Calls in the range, or runs for a program or hook (its kind's `countValue`); null where none
   * are recorded per row.
   */
  readonly calls: number | null;
  readonly failures: number | null;
  /** Failures over the calls that ran with a known outcome; null when none did. */
  readonly failureRate: number | null;
  readonly denied: number | null;
  /** Durations in milliseconds, including any wait for a permission decision. */
  readonly totalMs: number | null;
  readonly p50Ms: number | null;
  readonly p95Ms: number | null;
  readonly p99Ms: number | null;
  /**
   * The tool's own run time in milliseconds, without permission waits or hooks, over the calls that
   * report one; null for a kind whose metric doesn't measure it, or when no call reported one.
   */
  readonly executionP50Ms: number | null;
  readonly executionP95Ms: number | null;
  readonly executionP99Ms: number | null;
  /**
   * The p95 of the time Claude Code's permission check took on the row's calls, by a rule, a hook
   * or the person; null for a kind whose metric doesn't measure it, or when no call reported one.
   */
  readonly permissionCheckP95Ms: number | null;
  /** The compared period's p95, or null when nothing is compared or it had no calls. */
  readonly previousP95Ms: number | null;
  readonly resultBytesP95: number | null;
  /**
   * The permission waits on the row's calls, and their time in milliseconds; null for a kind whose
   * waits aren't told apart, which only built-in tools' and MCP servers' are.
   */
  readonly wait: Wait | null;
  /**
   * How the row's calls were decided, or null where waits aren't told apart or the row has no
   * call.
   */
  readonly decisions: Decisions | null;
  /** How the row's calls ended, or null before that read loaded or when the row has no call. */
  readonly outcome: Outcome | null;
  /** The spend the harness attributes, per billing kind, in dollars; null when it names none. */
  readonly attributed: AttributedCost | null;
  /**
   * The context tokens the row's calls' results added to the model calls that read them; null when
   * the row has none of its own: a skill only attributed spend names, or no measured call;
   * a program shares the context of its enclosing calls and can overlap other programs;
   * or when the row was built before the context read loaded.
   */
  readonly contextTokens: number | null;
  /**
   * What the context the row's calls' results took up cost; null when the row has no context tokens
   * of its own, or was built before the cost read loaded.
   */
  readonly contextCost: ContextCost | null;
  /** Calls per bucket over the last 7 days, oldest first. Empty for zero calls, null without a reading. */
  readonly trend: ReadonlyArray<number | null> | null;
  readonly problems: readonly Problem[];
}

/** A row's metric values by name, from one series of a table answer. */
export type Values = ReadonlyMap<string, number | null>;

/** `series`' dimension values by name. */
function dimensionsOf(
  response: MetricResponseOutput,
  series: MetricResponseOutput["series"][number],
): ReadonlyMap<string, string | null> {
  return new Map(response.dimensions.map((name, i) => [name, series.dimensions[i] ?? null]));
}

/**
 * Each series of `response` as its dimension values by name, and its first point's values and
 * samples.
 */
export function seriesRows(response: MetricResponseOutput): Array<{
  dimensions: ReadonlyMap<string, string | null>;
  values: Values;
  samples: number;
}> {
  return response.series.map((series) => ({
    dimensions: dimensionsOf(response, series),
    samples: series.points[0]?.samples ?? 0,
    values: new Map(
      response.values.map((value, i) => [value.name, series.points[0]?.values[i] ?? null]),
    ),
  }));
}

/** What names a row within its kind: its key, the name it shows, and its harness if any. */
interface Identity {
  readonly key: string;
  readonly name: string;
  readonly harness: string | null;
  /** The tool the name opens, or null when a dimension that names it is missing. */
  readonly ref: ToolRef | null;
}

/**
 * A program's name as its row shows it, from a group's dimension values: the program and its
 * subcommand, or "Unparsed command" for a run whose command the parser could not read.
 */
export function programNameOf(dimensions: ReadonlyMap<string, string | null>): string {
  const program = dimensions.get("program") ?? null;
  if (program === null) return "Unparsed command";
  return [program, dimensions.get("subcommand") ?? null].filter((word) => word !== null).join(" ");
}

/** The identity of a group of `kind`, from its dimension values. */
function identity(kind: RowKind, dimensions: ReadonlyMap<string, string | null>): Identity {
  const at = (name: string) => dimensions.get(name) ?? null;
  switch (kind) {
    case "builtin": {
      const tool = at("tool");
      return {
        key: `${at("harness")}/${tool}`,
        name: tool ?? "Unknown tool",
        harness: at("harness"),
        ref: tool === null ? null : { kind, name: tool },
      };
    }
    case "shell": {
      const name = programNameOf(dimensions);
      return {
        key: name,
        name,
        harness: null,
        ref: at("program") === null ? null : { kind, name },
      };
    }
    case "mcp": {
      const server = at("mcp_server");
      return {
        key: server ?? "",
        name: server ?? "Unknown server",
        harness: null,
        ref: server === null ? null : { kind, name: server },
      };
    }
    case "skill": {
      const skill = at("skill");
      return {
        key: skill ?? "",
        name: skill ?? "Unknown skill",
        harness: null,
        ref: skill === null ? null : { kind, name: skill },
      };
    }
    case "subagent": {
      const type = at("subagent_type");
      return {
        key: type ?? "",
        name: subagentTypeName(type),
        harness: null,
        ref: type === null || type.trim() === "" ? null : { kind, name: type },
      };
    }
    case "hook": {
      const event = at("event");
      const command = at("command");
      const name = `${event ?? "Unknown event"}: ${command ?? "unknown command"}`;
      return {
        key: name,
        name,
        harness: null,
        ref: event === null || command === null ? null : { kind, name },
      };
    }
    default: {
      const unknown: never = kind;
      throw new Error(`cannot name a row of kind ${String(unknown)}`);
    }
  }
}

/** A kind's table answers: over the range, over the compared period and per trend bucket. */
export interface KindAnswers {
  readonly kind: RowKind;
  readonly current: MetricResponseOutput;
  /** The compared period's table, or null when nothing is compared. */
  readonly previous: MetricResponseOutput | null;
  /** Seven days of counts, or null while the column is hidden or loading. */
  readonly trend: MetricResponseOutput | null;
}

/** Permission waits on a row's calls: how many, and their time in milliseconds. */
interface Wait {
  readonly count: number;
  readonly ms: number;
  /**
   * The p95 of one wait in milliseconds, for a built-in tool; null when it has none that ended, and
   * for an MCP server, whose waits are served per tool and whose tools' p95s don't combine into
   * the server's.
   */
  readonly p95Ms: number | null;
}

const NO_WAIT: Wait = { count: 0, ms: 0, p95Ms: null };

/** How a row's calls were decided: let through unasked, asked of the person and allowed, or denied. */
interface Decisions {
  /** Calls let through without asking the person. */
  readonly unasked: number;
  /** Calls the person was asked about and allowed. */
  readonly asked: number;
  readonly denied: number;
}

/** How a call can end, in the order every view lists the outcomes. */
export const OUTCOME_KEYS = ["succeeded", "failed", "refused", "cancelled", "unknown"] as const;

export type OutcomeKey = (typeof OUTCOME_KEYS)[number];

/** What each outcome is called. */
export const OUTCOME_NAMES = {
  succeeded: "Succeeded",
  failed: "Failed",
  refused: "Refused",
  cancelled: "Cancelled",
  unknown: "No outcome",
} as const satisfies Record<OutcomeKey, string>;

/** The outcomes that count as unsuccessful, in the order their bar draws them. */
export const UNSUCCESSFUL_KEYS = [
  "failed",
  "refused",
  "cancelled",
] as const satisfies readonly OutcomeKey[];

/** A row's calls by how they ended, each a count. */
export type Outcome = Readonly<Record<OutcomeKey, number>>;

const NO_OUTCOME: Outcome = { succeeded: 0, failed: 0, refused: 0, cancelled: 0, unknown: 0 };

/** The calls of `outcome` that didn't succeed: failed, refused and cancelled. */
export function unsuccessful(outcome: Outcome): number {
  return UNSUCCESSFUL_KEYS.reduce((sum, key) => sum + outcome[key], 0);
}

/** The outcome each call status counts as: `denied` is a call a permission check refused, so it never ran. */
const OUTCOME_OF_STATUS: ReadonlyMap<string, OutcomeKey> = new Map([
  ["ok", "succeeded"],
  ["error", "failed"],
  ["denied", "refused"],
  ["cancelled", "cancelled"],
]);

/** The outcome a call's `status` counts as; any other status, or none recorded, is unknown. */
export function outcomeOf(status: string | null): OutcomeKey {
  return OUTCOME_OF_STATUS.get(status ?? "") ?? "unknown";
}

/** The permission waits a person ended with a denial, by what the denial does to the call. */
interface DeniedWaits {
  /** Waits ended by a rejection (Claude Code `reject`, Codex `denied`): the call's status is denied. */
  readonly rejected: number;
  /** Waits ended by an abort (Codex `abort`): the call's status is cancelled, not denied. */
  readonly aborted: number;
}

const NO_DENIED_WAITS: DeniedWaits = { rejected: 0, aborted: 0 };

/** Where each decision that ends a wait in a denial counts, as each harness spells it. */
const DENIAL_FIELDS: ReadonlyMap<string, keyof DeniedWaits> = new Map([
  ["reject", "rejected"],
  ["denied", "rejected"],
  ["abort", "aborted"],
]);

/**
 * The kinds of row `tools.waits` names by its `kind` dimension; a wait on a skill's or a subagent's
 * call names no skill or subagent type.
 */
const WAITED_KINDS = ["builtin", "mcp"] as const satisfies readonly RowKind[];

/** A row's facts from another metric, by its kind and then its identity's key. */
type ByRow<T> = ReadonlyMap<RowKind, ReadonlyMap<string, T>>;

/** Spend the harness attributes to a row, in dollars per billing kind, and the row it names. */
interface AttributedSpend {
  readonly identity: Identity;
  readonly cost: AttributedCost;
}

/** Known attributed dollars and coverage of actual usage-line records, rather than calls. */
export interface AttributedCost {
  /**
   * Dollars per billing kind; null when no priced usage line is known. Non-null zero is known
   * zero. With unpriced lines, these amounts are only the known-priced subtotal.
   */
  readonly amounts: BillingAmounts | null;
  readonly pricedLineCount: number;
  readonly unpricedLineCount: number;
  readonly unpricedKinds: ReadonlySet<BillingKind>;
}

/** What a row's calls' results' context cost, and the billing kinds it has no price in. */
interface ContextCost {
  /**
   * Dollars per billing kind, from the calls whose results only priced model calls of that billing
   * kind read; null when no billing kind's were.
   */
  readonly amounts: BillingAmounts | null;
  /**
   * The billing kinds in which a model call with no price read some of the calls' results, which
   * add nothing to that billing kind's entry of `amounts`.
   */
  readonly unpricedKinds: ReadonlySet<BillingKind>;
}

const NO_CONTEXT_COST: ContextCost = { amounts: null, unpricedKinds: new Set() };

/** The per-row facts other metrics add: waits, their denials, attributed spend, context and cost. */
export interface RowExtras {
  readonly waits: ByRow<Wait>;
  /**
   * Permission waits a person ended with a denial, per row; null before that read has loaded,
   * which leaves every row without decisions.
   */
  readonly deniedWaits: ByRow<DeniedWaits> | null;
  readonly attributed: ByRow<AttributedSpend>;
  readonly contextTokens: ByRow<number>;
  readonly contextCost: ByRow<ContextCost>;
  /** How each row's calls ended; null before every kind's outcome read has loaded. */
  readonly outcomes: ByRow<Outcome> | null;
}

/** A row's id: its kind and the key that names it within the kind. */
function rowId(kind: RowKind, key: string): string {
  return `${kind}:${key}`;
}

/** Sets `byRow`'s fact at `kind` and `key` to `next` of the fact there, or of undefined. */
function updateRow<T>(
  byRow: Map<RowKind, Map<string, T>>,
  kind: RowKind,
  key: string,
  next: (fact: T | undefined) => T,
): void {
  const byKey = byRow.get(kind) ?? new Map<string, T>();
  byKey.set(key, next(byKey.get(key)));
  byRow.set(kind, byKey);
}

/** Waits per row, for built-in tools and MCP servers, from `tools.waits` by tool and server. */
export function waitsByRow(response: MetricResponseOutput): RowExtras["waits"] {
  const waits = new Map<RowKind, Map<string, Wait>>();
  for (const { dimensions, values } of seriesRows(response)) {
    const kind = WAITED_KINDS.find((candidate) => candidate === dimensions.get("kind"));
    if (kind === undefined) continue;
    updateRow(waits, kind, identity(kind, dimensions).key, (sum) => ({
      count: (sum ?? NO_WAIT).count + (values.get("wait_count") ?? 0),
      ms: (sum ?? NO_WAIT).ms + (values.get("wait_ms") ?? 0),
      p95Ms: kind === "builtin" ? (values.get("wait_ms_p95") ?? null) : null,
    }));
  }
  return waits;
}

/**
 * The permission waits a person ended with a denial, per built-in tool and MCP server, from
 * `tools.waits` by tool, server and decision.
 */
export function deniedWaitsByRow(response: MetricResponseOutput): RowExtras["deniedWaits"] {
  const denied = new Map<RowKind, Map<string, DeniedWaits>>();
  for (const { dimensions, values } of seriesRows(response)) {
    const kind = WAITED_KINDS.find((candidate) => candidate === dimensions.get("kind"));
    const field = DENIAL_FIELDS.get(dimensions.get("permission_decision") ?? "");
    if (kind === undefined || field === undefined) continue;
    updateRow(denied, kind, identity(kind, dimensions).key, (sum = NO_DENIED_WAITS) => ({
      ...sum,
      [field]: sum[field] + (values.get("wait_count") ?? 0),
    }));
  }
  return denied;
}

/**
 * How each row of `kind` ended, from its table read grouped by `status` as well, counted by the
 * kind's `countValue`.
 */
export function outcomesByRow(
  kind: RowKind,
  response: MetricResponseOutput,
): ReadonlyMap<string, Outcome> {
  const outcomes = new Map<RowKind, Map<string, Outcome>>();
  for (const { dimensions, values } of seriesRows(response)) {
    const field = outcomeOf(dimensions.get("status") ?? null);
    updateRow(outcomes, kind, identity(kind, dimensions).key, (sum = NO_OUTCOME) => ({
      ...sum,
      [field]: sum[field] + (values.get(ROW_QUERIES[kind].countValue) ?? 0),
    }));
  }
  return outcomes.get(kind) ?? new Map();
}

/** The kinds of row `tools.context` names by its `kind` dimension: every kind of tool call. */
const MEASURED_KINDS = ROW_KINDS.filter((kind) => ROW_QUERIES[kind].metricId === "tools.calls");

/** The context tokens a row's calls added, and how many of its calls had a measure. */
interface MeasuredContext {
  readonly tokens: number;
  readonly callCount: number;
}

const NO_MEASURED_CONTEXT: MeasuredContext = { tokens: 0, callCount: 0 };

/**
 * Result tokens from `tools.context`, keyed by kind and its identity (harness/tool, mcp_server,
 * skill or subagent_type), or shared enclosing-call tokens from `tools.shell_context`, keyed by
 * program/subcommand. Shared program rows overlap and cannot be summed across programs. A row
 * without measured calls has no entry; measured zero remains zero.
 */
export function contextByRow(response: MetricResponseOutput): RowExtras["contextTokens"] {
  const measured = new Map<RowKind, Map<string, MeasuredContext>>();
  for (const { dimensions, values } of seriesRows(response)) {
    const kind =
      response.metric === "tools.shell_context"
        ? "shell"
        : MEASURED_KINDS.find((candidate) => candidate === dimensions.get("kind"));
    if (kind === undefined) continue;
    updateRow(measured, kind, identity(kind, dimensions).key, (sum = NO_MEASURED_CONTEXT) => ({
      tokens: sum.tokens + (values.get("context_tokens") ?? 0),
      callCount: sum.callCount + (values.get("measured_call_count") ?? 0),
    }));
  }
  return new Map(
    [...measured].map(([kind, byKey]) => [
      kind,
      new Map(
        [...byKey].filter(([, sum]) => sum.callCount > 0).map(([key, sum]) => [key, sum.tokens]),
      ),
    ]),
  );
}

/** The billing kind of a cost metric's series, which every money metric splits by. */
export function billingKindOf(
  response: MetricResponseOutput,
  dimensions: ReadonlyMap<string, string | null>,
): BillingKind {
  const billingKind = dimensions.get("billing_kind") ?? null;
  if (billingKind === null || !isBillingKind(billingKind)) {
    throw new Error(`cannot read billing kind ${billingKind} of metric ${response.metric}`);
  }
  return billingKind;
}

/**
 * Result-context dollars by kind and its identity from `tools.context_cost`, or by shared
 * program/subcommand from `tools.shell_context_cost`, each split by billing_kind. Shared program
 * rows overlap and cannot be summed across programs. Amounts are null when no call is priced;
 * known zero remains zero, and partial subtotals retain unpricedKinds. Throws for an invalid
 * billing kind or missing measured_call_count.
 */
export function contextCostByRow(response: MetricResponseOutput): RowExtras["contextCost"] {
  const costs = new Map<RowKind, Map<string, ContextCost>>();
  for (const { dimensions, values } of seriesRows(response)) {
    const kind =
      response.metric === "tools.shell_context_cost"
        ? "shell"
        : MEASURED_KINDS.find((candidate) => candidate === dimensions.get("kind"));
    if (kind === undefined) continue;
    const billingKind = billingKindOf(response, dimensions);
    updateRow(costs, kind, identity(kind, dimensions).key, (sum) =>
      combinedContextCost(sum, billingKind, values),
    );
  }
  return costs;
}

/**
 * A billing-kind result-context subtotal in dollars, reading cost_estimated in nano-dollars and
 * unpriced_call_count. Requires measured_call_count; throws when that coverage is missing or null.
 */
export function combinedContextCost(
  previous: ContextCost | undefined,
  billingKind: BillingKind,
  values: Values,
): ContextCost {
  const measuredCallCount = values.get("measured_call_count");
  if (measuredCallCount === undefined || measuredCallCount === null) {
    throw new Error("cannot read measured_call_count of result-context cost");
  }
  const sum = previous ?? NO_CONTEXT_COST;
  const dollars = kitValue(values.get("cost_estimated") ?? 0, "nano_usd");
  const unpricedCallCount = values.get("unpriced_call_count") ?? 0;
  const amounts =
    sum.amounts ?? (measuredCallCount > unpricedCallCount ? NO_BILLING_AMOUNTS : null);
  return {
    amounts:
      amounts === null ? null : { ...amounts, [billingKind]: amounts[billingKind] + dollars },
    unpricedKinds:
      unpricedCallCount > 0 ? new Set([...sum.unpricedKinds, billingKind]) : sum.unpricedKinds,
  };
}

/** The kinds of row a model call's attributed spend can name. */
const ATTRIBUTED_KINDS = ["skill", "mcp", "subagent"] as const satisfies readonly RowKind[];

/**
 * Attributed spend per row, in dollars per billing kind: a call names at most one skill, MCP
 * server and subagent type, and adds to the row of each it names.
 */
export function attributedByRow(response: MetricResponseOutput): RowExtras["attributed"] {
  const spend = new Map<RowKind, Map<string, AttributedSpend>>();
  for (const { dimensions, values } of seriesRows(response)) {
    const billingKind = billingKindOf(response, dimensions);
    for (const kind of ATTRIBUTED_KINDS) {
      const named = identity(kind, dimensions);
      // An empty key is a call that names no row of this kind.
      if (named.key === "") continue;
      updateRow(spend, kind, named.key, (sum) => {
        return {
          identity: named,
          cost: combinedAttributedCost(sum?.cost, billingKind, values),
        };
      });
    }
  }
  return spend;
}

/**
 * A known attributed subtotal in dollars with usage-line coverage, reading cost_estimated in
 * nano-dollars. Requires priced_line_count and unpriced_line_count; throws if either is missing or null.
 */
export function combinedAttributedCost(
  previous: AttributedCost | undefined,
  billingKind: BillingKind,
  values: Values,
): AttributedCost {
  const priced = values.get("priced_line_count");
  const unpriced = values.get("unpriced_line_count");
  if (priced === undefined || priced === null || unpriced === undefined || unpriced === null) {
    throw new Error("cannot read priced and unpriced usage-line coverage of attributed cost");
  }
  const amounts = previous?.amounts ?? NO_BILLING_AMOUNTS;
  const unpricedKinds = new Set(previous?.unpricedKinds);
  if (unpriced > 0) unpricedKinds.add(billingKind);
  return {
    amounts:
      priced > 0
        ? {
            ...amounts,
            [billingKind]:
              amounts[billingKind] + kitValue(values.get("cost_estimated") ?? 0, "nano_usd"),
          }
        : (previous?.amounts ?? null),
    pricedLineCount: (previous?.pricedLineCount ?? 0) + priced,
    unpricedLineCount: (previous?.unpricedLineCount ?? 0) + unpriced,
    unpricedKinds,
  };
}

// A row needs a look past these, with enough calls that one bad call doesn't flag it.
const FAILING_RATE = 0.1;
const FAILING_COUNT_MIN = 5;
const SLOWER_RATIO = 1.5;
const SLOWER_CALLS_MIN = 20;
const DENIED_SHARE = 0.1;
const DENIED_COUNT_MIN = 3;
const LARGE_RESULT_BYTES = 50_000;

/** What a row's own table and compared table say of its calls. */
export type CallFacts = Pick<
  ToolRow,
  | "calls"
  | "failures"
  | "failureRate"
  | "denied"
  | "totalMs"
  | "p50Ms"
  | "p95Ms"
  | "p99Ms"
  | "executionP50Ms"
  | "executionP95Ms"
  | "executionP99Ms"
  | "permissionCheckP95Ms"
  | "previousP95Ms"
  | "resultBytesP95"
>;

/** The facts of a row with no call in the range. */
const NO_CALL_FACTS: CallFacts = {
  calls: null,
  failures: null,
  failureRate: null,
  denied: null,
  totalMs: null,
  p50Ms: null,
  p95Ms: null,
  p99Ms: null,
  executionP50Ms: null,
  executionP95Ms: null,
  executionP99Ms: null,
  permissionCheckP95Ms: null,
  previousP95Ms: null,
  resultBytesP95: null,
};

/**
 * What one series' `values` say of its calls, counted by `countValue`, against the compared
 * period's p95.
 */
export function callFactsOf(
  values: Values,
  countValue: string,
  previousP95Ms: number | null,
): CallFacts {
  const p50Ms = values.get("duration_ms_p50") ?? null;
  return {
    calls: values.get(countValue) ?? null,
    failures: values.get("failure_count") ?? null,
    failureRate: values.get("failure_rate") ?? null,
    denied: values.get("denied_count") ?? null,
    // The sum reads 0 where no call has a duration.
    totalMs: p50Ms === null ? null : (values.get("duration_ms_total") ?? null),
    p50Ms,
    p95Ms: values.get("duration_ms_p95") ?? null,
    p99Ms: values.get("duration_ms_p99") ?? null,
    executionP50Ms: values.get("execution_ms_p50") ?? null,
    executionP95Ms: values.get("execution_ms_p95") ?? null,
    executionP99Ms: values.get("execution_ms_p99") ?? null,
    permissionCheckP95Ms: values.get("permission_check_ms_p95") ?? null,
    previousP95Ms,
    resultBytesP95: values.get("result_bytes_p95") ?? null,
  };
}

/** The problems of a row, the most severe first. */
export function problemsOf(row: CallFacts): Problem[] {
  const calls = row.calls ?? 0;
  const isFailing =
    (row.failureRate ?? 0) >= FAILING_RATE && (row.failures ?? 0) >= FAILING_COUNT_MIN;
  // Durations are whole milliseconds, so a p95 under a millisecond reads 0 and compares as 1 ms.
  const isSlower =
    calls >= SLOWER_CALLS_MIN &&
    row.p95Ms !== null &&
    row.previousP95Ms !== null &&
    row.p95Ms >= SLOWER_RATIO * Math.max(row.previousP95Ms, 1);
  const denied = row.denied ?? 0;
  const isOftenDenied = denied >= DENIED_COUNT_MIN && calls > 0 && denied / calls >= DENIED_SHARE;
  const hasLargeResults = (row.resultBytesP95 ?? 0) >= LARGE_RESULT_BYTES;
  return [
    ...(isFailing ? [{ label: "Failing", level: "critical" } as const] : []),
    ...(isSlower ? [{ label: "Slower", level: "warning" } as const] : []),
    ...(isOftenDenied ? [{ label: "Often denied", level: "warning" } as const] : []),
    ...(hasLargeResults ? [{ label: "Large results", level: "warning" } as const] : []),
  ];
}

/**
 * How a row's calls were decided, or null when it has none. A call a person was asked about and
 * denied is a denied call, not an asked one, so the three parts add up to the calls. A rejection
 * ends the call with status denied, so `denied` already counts it; an abort leaves the call
 * cancelled, so it adds to `denied`. A rule's denial has no wait, and `denied` alone counts it.
 */
function decisionsOf(
  { calls, denied }: Pick<CallFacts, "calls" | "denied">,
  wait: Wait,
  { rejected, aborted }: DeniedWaits,
): Decisions | null {
  if (calls === null || calls === 0) return null;
  const deniedCount = Math.min((denied ?? 0) + aborted, calls);
  const asked = Math.min(Math.max(wait.count - rejected - aborted, 0), calls - deniedCount);
  return { unasked: calls - deniedCount - asked, asked, denied: deniedCount };
}

/**
 * The share of a row's p95 duration that is waiting for a permission decision, 0 to 1, from the
 * p95 of its waits over the p95 of its calls; null when either is unknown or the row waited never.
 */
export function waitShare({ wait, p95Ms }: Pick<ToolRow, "wait" | "p95Ms">): number | null {
  if (wait === null || wait.count === 0 || wait.p95Ms === null || p95Ms === null || p95Ms <= 0) {
    return null;
  }
  return Math.min(wait.p95Ms / p95Ms, 1);
}

/** Each trend series of `trend` by its row's key, as its counts per bucket. */
function trendsByKey(
  kind: RowKind,
  trend: MetricResponseOutput,
): Map<string, Array<number | null>> {
  const index = trend.values.findIndex((value) => value.name === ROW_QUERIES[kind].countValue);
  return new Map(
    trend.series.map((series) => [
      identity(kind, dimensionsOf(trend, series)).key,
      series.points.map((point) => point.values[index] ?? null),
    ]),
  );
}

/** The rows of one kind, from its table, its compared table and trend, and the other metrics. */
export function kindRows(
  { kind, current, previous, trend }: KindAnswers,
  extras: RowExtras,
): ToolRow[] {
  const previousP95 = new Map(
    previous === null
      ? []
      : seriesRows(previous).map(({ dimensions, values }) => [
          identity(kind, dimensions).key,
          values.get("duration_ms_p95") ?? null,
        ]),
  );
  const trends = trend === null ? null : trendsByKey(kind, trend);
  const waits = WAITED_KINDS.some((waited) => waited === kind)
    ? (extras.waits.get(kind) ?? new Map<string, Wait>())
    : null;
  const deniedWaits =
    extras.deniedWaits === null
      ? null
      : (extras.deniedWaits.get(kind) ?? new Map<string, DeniedWaits>());
  const attributed = extras.attributed.get(kind);
  const contextTokens = extras.contextTokens.get(kind);
  const contextCost = extras.contextCost.get(kind);
  const outcomes = extras.outcomes?.get(kind);
  const rowOf = ({ key, name, harness, ref }: Identity, facts: CallFacts): ToolRow => {
    const wait = waits === null ? null : (waits.get(key) ?? NO_WAIT);
    return {
      id: rowId(kind, key),
      kind,
      name,
      ref,
      harness,
      ...facts,
      wait,
      decisions:
        wait === null || deniedWaits === null
          ? null
          : decisionsOf(facts, wait, deniedWaits.get(key) ?? NO_DENIED_WAITS),
      outcome:
        extras.outcomes === null || facts.calls === null || facts.calls === 0
          ? null
          : (outcomes?.get(key) ?? null),
      attributed: attributed?.get(key)?.cost ?? null,
      contextTokens: contextTokens?.get(key) ?? null,
      contextCost: contextCost?.get(key) ?? null,
      trend: trends === null ? null : (trends.get(key) ?? []),
      problems: problemsOf(facts),
    };
  };

  const called = seriesRows(current).map(({ dimensions, values }) => {
    const named = identity(kind, dimensions);
    return rowOf(
      named,
      callFactsOf(values, ROW_QUERIES[kind].countValue, previousP95.get(named.key) ?? null),
    );
  });
  // Spend the harness attributes to a row with no call in the range, such as a subagent whose
  // spawning call started before it, still shows.
  const calledIds = new Set(called.map((row) => row.id));
  const spendOnly = [...(attributed?.values() ?? [])]
    .filter((spend) => !calledIds.has(rowId(kind, spend.identity.key)))
    .map((spend) => rowOf(spend.identity, NO_CALL_FACTS));
  return [...called, ...spendOnly];
}

const LEVEL_RANK = { critical: 0, warning: 1 } as const satisfies Record<Problem["level"], number>;

/**
 * `rows` with the rows that have a problem first, the most severe and then the most called first,
 * and the rest after in their own order.
 */
export function problemsFirst(rows: readonly ToolRow[]): ToolRow[] {
  const severity = (row: ToolRow) =>
    Math.min(...row.problems.map((problem) => LEVEL_RANK[problem.level]));
  const pinned = rows.filter((row) => row.problems.length > 0);
  pinned.sort(
    (a, b) =>
      severity(a) - severity(b) || (b.calls ?? 0) - (a.calls ?? 0) || a.id.localeCompare(b.id),
  );
  return [...pinned, ...rows.filter((row) => row.problems.length === 0)];
}
