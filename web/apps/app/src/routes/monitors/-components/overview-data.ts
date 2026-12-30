import type {
  AlertOutput,
  MonitorChangeOutput,
  MonitorOutput,
  MonitorRunOutput,
} from "@scry/api/model";
import type { TimeSeriesData } from "#/components/charts/options";
import {
  distinctGroupSeries,
  formatGroupLabel,
  formatRawGroupLabel,
  NO_ACCOUNT_NAMES,
} from "#/lib/group-label";
import type { AccountDisplayNames } from "#/lib/group-label";
import { HOUR_MS } from "#/lib/time-range";

/** One chart selected by the overview's figure tabs. */
export const OVERVIEW_FIGURES = ["value", "groups", "duration", "rows"] as const;
/** The overview's selected measurement. */
export type OverviewFigure = (typeof OVERVIEW_FIGURES)[number];

/** A key's appearances in the returned run history, never its first or last appearance ever. */
export interface ObservedKey {
  readonly key: string;
  readonly group: MonitorRunOutput["crossing"][number]["group"];
  readonly first: string;
  readonly last: string;
  readonly observations: number;
}

/** Distinct keys in the returned runs, newest observation first. Failed runs prove no match. */
export function observedKeys(runs: readonly MonitorRunOutput[]): ObservedKey[] {
  const keys = new Map<string, ObservedKey>();
  for (const run of runs) {
    if (run.status.kind !== "ok") continue;
    for (const crossing of run.crossing) {
      const key = groupKey(crossing.group);
      const previous = keys.get(key);
      keys.set(key, {
        key,
        group: crossing.group,
        first:
          previous === undefined || Date.parse(run.ran_at) < Date.parse(previous.first)
            ? run.ran_at
            : previous.first,
        last:
          previous === undefined || Date.parse(run.ran_at) > Date.parse(previous.last)
            ? run.ran_at
            : previous.last,
        observations: (previous?.observations ?? 0) + 1,
      });
    }
  }
  const observed = [...keys.values()];
  observed.sort((a, b) => Date.parse(b.last) - Date.parse(a.last) || a.key.localeCompare(b.key));
  return observed;
}

/** A group keeps the order the monitor's key columns define. */
export function groupKey(group: Readonly<MonitorRunOutput["crossing"][number]["group"]>): string {
  return JSON.stringify(group);
}

/** The latest alert returned for an observed key, or undefined when no current state proves it. */
export function alertForKey(key: string, alerts: readonly AlertOutput[]): AlertOutput | undefined {
  return alerts.find(
    (alert) =>
      "target" in alert.state &&
      alert.state.target.kind === "group" &&
      groupKey(alert.state.target.group) === key,
  );
}

/** The label a key's dimensions form, or the monitor-wide group when it has none. */
export function groupLabel(
  group: Readonly<MonitorRunOutput["crossing"][number]["group"]>,
  { accountNames = NO_ACCOUNT_NAMES }: { readonly accountNames?: AccountDisplayNames } = {},
): string {
  return formatGroupLabel(group, {
    accountNames,
    emptyLabel: "All rows",
    separator: ": ",
  });
}

/** The raw `dimension: value` label for exact diagnostics, or "All rows" when empty. */
export function rawGroupLabel(
  group: Readonly<MonitorRunOutput["crossing"][number]["group"]>,
): string {
  return formatRawGroupLabel(group, { emptyLabel: "All rows", separator: ": " });
}

/** Whether a lower value is the worse one: an at-most threshold fires once the value falls to it. */
export function isLowerWorse(condition: MonitorOutput["condition"]): boolean {
  return condition.kind === "threshold" && condition.comparison === "at_most";
}

/** A run's selected readout, absent when the run did not report it. */
export function runValue(
  run: MonitorRunOutput,
  figure: OverviewFigure,
  monitor: MonitorOutput,
): number | null {
  switch (figure) {
    case "value": {
      const values = run.crossing.flatMap(({ value }) => (value === null ? [] : [value]));
      if (values.length === 0) return null;
      return isLowerWorse(monitor.condition) ? Math.min(...values) : Math.max(...values);
    }
    case "groups":
      return run.status.kind === "ok" ? run.alert_ids.length : null;
    case "duration":
      return run.read?.elapsed_ms ?? null;
    case "rows":
      return run.read?.rows_read ?? null;
    default: {
      const unknown: never = figure;
      throw new Error(`cannot read monitor figure ${String(unknown)}`);
    }
  }
}

/** Returned runs as chart points. Threshold values exist only for groups that crossed. */
export function runChart(
  runs: readonly MonitorRunOutput[],
  monitor: MonitorOutput,
  figure: OverviewFigure,
  { accountNames = NO_ACCOUNT_NAMES }: { readonly accountNames?: AccountDisplayNames } = {},
): TimeSeriesData {
  const chronological = [...runs];
  chronological.sort(
    (a, b) =>
      Date.parse(a.ran_at) - Date.parse(b.ran_at) ||
      Date.parse(a.scheduled_at) - Date.parse(b.scheduled_at),
  );
  const times = chronological.map((run) => Date.parse(run.ran_at));
  const bucket = {
    unit: "minute",
    count: Math.max(1, Math.ceil(monitor.every_seconds / 60)),
    time_zone: "UTC",
  } as const;
  if (figure !== "value") {
    return {
      times,
      bucket,
      series: [
        {
          id: figure,
          name: figureLabel(figure, monitor.condition.kind),
          values: chronological.map((run) => runValue(run, figure, monitor)),
        },
      ],
    };
  }
  const keys = observedKeys(runs);
  const series = keys.map(({ key, group }) => ({
    id: key,
    name: groupLabel(group, { accountNames }),
    values: chronological.map((run) =>
      run.status.kind === "ok"
        ? (run.crossing.find((crossing) => groupKey(crossing.group) === key)?.value ?? null)
        : null,
    ),
  }));
  return { times, bucket, series: distinctGroupSeries(series) };
}

const MATCH_BUCKET_HOURS = 6;
const MATCH_BUCKET_MS = MATCH_BUCKET_HOURS * HOUR_MS;

interface ChartRange {
  readonly startMs: number;
  readonly endMs: number;
}

/** Matching observations in start..end on a six-hour UTC grid; unreported bins stay null. */
export function matchBars(
  runs: readonly MonitorRunOutput[],
  { startMs, endMs }: ChartRange,
): TimeSeriesData {
  const bins = new Map<number, number>();
  for (const run of runs) {
    if (run.status.kind !== "ok") continue;
    const atMs = Date.parse(run.ran_at);
    if (atMs < startMs || atMs >= endMs) continue;
    const bin = Math.floor(atMs / MATCH_BUCKET_MS) * MATCH_BUCKET_MS;
    bins.set(bin, (bins.get(bin) ?? 0) + run.groups_returned);
  }
  const firstMs = Math.floor(startMs / MATCH_BUCKET_MS) * MATCH_BUCKET_MS;
  const times = Array.from(
    { length: Math.ceil((endMs - firstMs) / MATCH_BUCKET_MS) },
    (_, at) => firstMs + at * MATCH_BUCKET_MS,
  );
  return {
    times,
    bucket: { unit: "hour", count: MATCH_BUCKET_HOURS, time_zone: "UTC" },
    series: [
      {
        id: "matches",
        name: "Matching key observations",
        values: times.map((time) => bins.get(time) ?? null),
      },
    ],
  };
}

/** Keeps the requested time span visible; null bounds add no measurement or observation. */
export function boundedChart(data: TimeSeriesData, startMs: number, endMs: number): TimeSeriesData {
  const first = data.times[0];
  const last = data.times[data.times.length - 1];
  const before = first === undefined || first > startMs;
  const after = last === undefined || last < endMs;
  return {
    ...data,
    times: [...(before ? [startMs] : []), ...data.times, ...(after ? [endMs] : [])],
    series: data.series.map((series) => ({
      ...series,
      values: [...(before ? [null] : []), ...series.values, ...(after ? [null] : [])],
    })),
  };
}

/** The figure's label, with matches named as distinct keys rather than raw SQL rows. */
export function figureLabel(
  figure: OverviewFigure,
  kind: MonitorOutput["condition"]["kind"],
): string {
  switch (figure) {
    case "value":
      return kind === "match" ? "Matching keys" : "Value per group";
    case "groups":
      return kind === "match" ? "Open alerts" : "Firing groups";
    case "duration":
      return "Run duration";
    case "rows":
      return "Rows read";
    default: {
      const unknown: never = figure;
      throw new Error(`cannot name monitor figure ${String(unknown)}`);
    }
  }
}

/** A monitor change in words, retaining its actor and the changed values in the history table. */
export function changeLabel(change: MonitorChangeOutput): string {
  const { action } = change;
  switch (action.kind) {
    case "created":
      return "Created";
    case "edited":
      return `Changed ${action.field}: ${JSON.stringify(action.before)} → ${JSON.stringify(action.after)}`;
    case "turned_on":
      return "Turned on";
    case "turned_off":
      return "Turned off";
    case "snoozed":
      return `Snoozed until ${action.until}`;
    case "woken":
      return "Woke";
    case "reset":
      return "Reset to default";
    default: {
      const unknown: never = action;
      throw new Error(`cannot name monitor change ${JSON.stringify(unknown)}`);
    }
  }
}
