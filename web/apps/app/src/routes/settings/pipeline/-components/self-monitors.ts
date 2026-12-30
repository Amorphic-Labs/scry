import type { MonitorListOutput, SeverityOutput } from "@scry/api/model";
import { SELF_METRICS } from "./self-queries";
import type { SelfRead } from "./self-queries";

type Condition = MonitorListOutput["monitors"][number]["condition"];

/** A threshold monitor's condition: the side of its levels that crosses, and the levels. */
type ThresholdCondition = Extract<Condition, { kind: "threshold" }>;

/**
 * The condition of the built-in threshold monitor that scry seeds over `read`'s metric, while it
 * runs; null when none does, so no reading of the metric alerts.
 */
function builtinCondition(monitors: MonitorListOutput, read: SelfRead): ThresholdCondition | null {
  const { metricId } = SELF_METRICS[read];
  const monitor = monitors.monitors.find(
    ({ is_enabled, origin, query }) =>
      is_enabled &&
      origin.kind === "builtin" &&
      query.source === "metric" &&
      query.metric_id === metricId,
  );
  return monitor?.condition.kind === "threshold" ? monitor.condition : null;
}

/**
 * The severity the built-in monitor over `read`'s metric fires at for a reading of `value`: the
 * highest of its levels the reading reaches, as the monitor judges a group; null when it reaches
 * none or no monitor runs.
 */
export function firingSeverity(
  monitors: MonitorListOutput,
  read: SelfRead,
  value: number,
): SeverityOutput | null {
  const condition = builtinCondition(monitors, read);
  if (condition === null) return null;
  const isReached = (level: { value: number } | null) =>
    level !== null &&
    (condition.comparison === "at_least" ? value >= level.value : value <= level.value);
  const { critical, warning } = condition.thresholds;
  if (isReached(critical)) return "critical";
  return isReached(warning) ? "warning" : null;
}

/**
 * The value at which the built-in monitor over `read`'s metric first fires: its warning level,
 * else its critical one; null when no monitor runs.
 */
export function firstAlertValue(monitors: MonitorListOutput, read: SelfRead): number | null {
  const thresholds = builtinCondition(monitors, read)?.thresholds;
  return thresholds?.warning?.value ?? thresholds?.critical?.value ?? null;
}
