import type {
  AlertOutput,
  MonitorActivityOutput,
  MonitorCategoryOutput,
  MonitorOutput,
  RecentRunOutput,
} from "@scry/api/model";

/** How a fixture monitor differs from the default: a behaviour monitor, on, built in. */
interface MonitorFixtureOptions {
  readonly category?: MonitorCategoryOutput;
  readonly isEnabled?: boolean;
  readonly isCustom?: boolean;
}

/** A built-in threshold monitor of `category`, on, over a registry metric, with `id` and `name`. */
export function monitorFixture(
  id: string,
  name: string,
  { category = "behaviour", isEnabled = true, isCustom = false }: MonitorFixtureOptions = {},
): MonitorOutput {
  return {
    id,
    name,
    category,
    condition: {
      kind: "threshold",
      comparison: "at_least",
      min_count: 0,
      thresholds: { critical: { value: 5, resolve_at: null }, warning: null },
    },
    query: { source: "metric", metric_id: "tools.calls", value_name: "failure_rate", filters: [] },
    group_by: ["tool"],
    range_seconds: 3600,
    every_seconds: 60,
    delay_seconds: 60,
    trigger_after_runs: 1,
    trigger_from_runs: 1,
    on_no_data: "resolve",
    is_per_group: true,
    disabled_until: null,
    setting_key: null,
    description: "",
    is_enabled: isEnabled,
    origin: isCustom ? { kind: "custom" } : { kind: "builtin", is_edited: false, scope: "tenant" },
  };
}

/** `monitor`'s state in the alerts list, as its kind alone says it: ok, off, waiting. */
export function stateFixture(
  monitor: MonitorOutput,
  kind: "ok" | "disabled" | "waiting",
): AlertOutput {
  return {
    monitor_id: monitor.id,
    name: monitor.name,
    category: monitor.category,
    subject: `monitor:${monitor.id}`,
    fingerprint: null,
    state: { kind, since: "2026-01-01T00:00:00Z" },
  };
}

/** `monitor`'s state in the alerts list while a person's snooze holds it, to `until`. */
export function snoozedFixture(monitor: MonitorOutput, until: string): AlertOutput {
  return {
    ...stateFixture(monitor, "ok"),
    state: { kind: "snoozed", since: "2026-01-01T00:00:00Z", until },
  };
}

/** `monitor`'s alert firing at `severity` in its group numbered `groupNumber`. */
export function firingFixture(
  monitor: MonitorOutput,
  severity: "warning" | "critical",
  groupNumber: number,
): AlertOutput {
  return {
    monitor_id: monitor.id,
    name: monitor.name,
    category: monitor.category,
    subject: `monitor:${monitor.id}`,
    fingerprint: `monitors:${monitor.id}:${groupNumber}`,
    state: {
      kind: "firing",
      alert_id: `00000000-0000-4000-8000-0000000000${String(groupNumber).padStart(2, "0")}`,
      target: { kind: "group", group: [{ dimension: "tool", value: `tool${groupNumber}` }] },
      severity,
      unit: "ratio",
      fired_at: "2026-01-01T00:00:00Z",
      value: 0.9,
    },
  };
}

/** `monitor`'s history: `outcomes` newest first, and its firings per day, oldest first. */
export function activityFixture(
  monitor: MonitorOutput,
  outcomes: ReadonlyArray<RecentRunOutput["outcome"]>,
  dailyFiringCounts: readonly number[] = [0, 0, 0, 0, 0, 0, 0],
): MonitorActivityOutput {
  return {
    monitor_id: monitor.id,
    recent_runs: outcomes.map((outcome, index) => ({
      scheduled_at: new Date(Date.UTC(2026, 0, 1, 0, 59 - index)).toISOString(),
      outcome,
    })),
    daily_firing_counts: [...dailyFiringCounts],
  };
}
