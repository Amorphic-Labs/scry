import { MonitorCategory } from "@scry/api/model";
import type {
  AlertOutput,
  MonitorActivityOutput,
  MonitorCategoryOutput,
  MonitorOutput,
  SeverityOutput,
} from "@scry/api/model";
import { formatAxisMoment, formatSentenceDuration } from "#/components/charts/format";
import type { StatusLevel } from "#/components/ui/status";
import { DAY_MS } from "./time-range";

/** Where a monitor stands, as its row's state column names it. */
export type MonitorState =
  | { readonly kind: "firing"; readonly groupCount: number; readonly severity: SeverityOutput }
  | { readonly kind: "pending" }
  | { readonly kind: "failed" }
  | { readonly kind: "snoozed"; readonly until: string }
  | { readonly kind: "waiting" }
  | { readonly kind: "off" }
  | { readonly kind: "ok" };

/** A monitor state as the shared status icon and label describe it. */
export function monitorStatus(state: MonitorState): { level: StatusLevel; label: string } {
  switch (state.kind) {
    case "firing":
      return {
        level: state.severity,
        label: state.groupCount === 1 ? "Firing" : `Firing, ${state.groupCount} groups`,
      };
    case "pending":
      return { level: "warning", label: "Pending" };
    case "failed":
      return { level: "critical", label: "Query failed" };
    case "snoozed":
      return {
        level: "healthy",
        label: `Snoozed until ${formatAxisMoment(Date.parse(state.until), 7 * DAY_MS)}`,
      };
    case "waiting":
      return { level: "healthy", label: "Waiting for its metric" };
    case "off":
      return { level: "healthy", label: "Off" };
    case "ok":
      return { level: "healthy", label: "OK" };
    default: {
      const unknown: never = state;
      throw new Error(`unhandled monitor state ${JSON.stringify(unknown)}`);
    }
  }
}

/** One monitor's row: the monitor, where it stands, and its recent history. */
export interface MonitorRow {
  readonly monitor: MonitorOutput;
  readonly state: MonitorState;
  /** Its history; null while the activity read hasn't answered or failed. */
  readonly activity: MonitorActivityOutput | null;
}

/** Each severity as a person names it. */
export const SEVERITY_LABELS = {
  critical: "Critical",
  warning: "Warning",
} as const satisfies Record<SeverityOutput, string>;

/** Each category's title, which its filter and a monitor's facts read. */
const CATEGORY_TITLES = {
  behaviour: "Behaviour",
  data_loss: "Data loss",
  setup: "Setup",
  resource: "Resource",
} as const satisfies Record<MonitorCategoryOutput, string>;

/**
 * The Monitors page's groups in their order, each with the states it holds. A failed latest run
 * sits with Firing, since it needs a look now; a snoozed monitor sits with Off.
 */
export const MONITOR_GROUPS = [
  { title: "Firing", states: ["firing", "failed"] },
  { title: "Pending", states: ["pending"] },
  { title: "OK", states: ["ok", "waiting"] },
  { title: "Off", states: ["snoozed", "off"] },
] as const satisfies ReadonlyArray<{
  title: string;
  states: ReadonlyArray<MonitorState["kind"]>;
}>;

/** One of the table's filters: a category, or one that spans them. */
export type MonitorFilter = "all" | "needs-a-look" | MonitorCategoryOutput | "yours";

/** Each filter's label but the categories', whose label is their title. */
const SPANNING_FILTER_LABELS = {
  all: "All",
  "needs-a-look": "Needs a look",
  yours: "Yours",
} as const satisfies Record<Exclude<MonitorFilter, MonitorCategoryOutput>, string>;

/** Whether `filter` shows one category. */
function isCategoryFilter(filter: MonitorFilter): filter is MonitorCategoryOutput {
  return MonitorCategory.safeParse(filter).success;
}

/** A filter's label: a category's is its title. */
export function monitorFilterLabel(filter: MonitorFilter): string {
  return isCategoryFilter(filter) ? CATEGORY_TITLES[filter] : SPANNING_FILTER_LABELS[filter];
}

/**
 * Where `monitor` stands from its states in the alerts list and its latest run: off, snoozed or
 * waiting first, as the monitor says; then firing, with how many groups fire at the highest
 * level; then pending; then a latest run that failed; else OK.
 */
export function monitorState(
  monitor: MonitorOutput,
  alerts: readonly AlertOutput[],
  activity: MonitorActivityOutput | null,
): MonitorState {
  const states = alerts
    .filter((alert) => alert.monitor_id === monitor.id)
    .map((alert) => alert.state);
  for (const state of states) {
    if (state.kind === "disabled") return { kind: "off" };
    if (state.kind === "snoozed") return { kind: "snoozed", until: state.until };
    if (state.kind === "waiting") return { kind: "waiting" };
  }
  const firing = states.filter((state) => state.kind === "firing");
  if (firing.length > 0) {
    const severity = firing.some((state) => state.severity === "critical") ? "critical" : "warning";
    return { kind: "firing", groupCount: firing.length, severity };
  }
  if (states.some((state) => state.kind === "pending")) return { kind: "pending" };
  if (activity?.recent_runs[0]?.outcome.kind === "failed") return { kind: "failed" };
  return { kind: "ok" };
}

/**
 * A line saying what `monitor` reads: its description's first sentence where it has one, else a
 * SQL monitor's "A SQL query" or a metric monitor's value, metric, groups and range ("p95 of
 * latency.tool_ms per tool over 1 h").
 */
export function querySummary(monitor: MonitorOutput): string {
  const sentence = monitor.description.split(/(?<=\.)\s/u)[0] ?? "";
  if (sentence !== "") return sentence;
  const { query } = monitor;
  switch (query.source) {
    case "sql":
      return "A SQL query";
    case "metric": {
      const value = query.value_name === null ? "" : `${query.value_name} of `;
      const groups = monitor.group_by.length === 0 ? "" : ` per ${monitor.group_by.join(", ")}`;
      return `${value}${query.metric_id}${groups} over ${formatSentenceDuration(monitor.range_seconds * 1000)}`;
    }
    default: {
      const unknown: never = query;
      throw new Error(`unhandled monitor query ${JSON.stringify(unknown)}`);
    }
  }
}

/** The context line's counts: monitors firing, whose last run failed, waiting for their metrics, and on out of all. */
export function monitorCounts(rows: readonly MonitorRow[]): {
  firing: number;
  failed: number;
  waiting: number;
  on: number;
  all: number;
} {
  return {
    firing: rows.filter((row) => row.state.kind === "firing").length,
    failed: rows.filter((row) => row.state.kind === "failed").length,
    waiting: rows.filter((row) => row.state.kind === "waiting").length,
    on: rows.filter((row) => row.monitor.is_enabled).length,
    all: rows.length,
  };
}
