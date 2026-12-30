import { NO_VALUE, formatDuration, formatValue } from "#/components/charts/format";
import type { ToolRow } from "./tool-rows";

/** A count, or the no-value dash when the row has none. */
export function countOrDash(value: number | null): string {
  return value === null ? NO_VALUE : formatValue(value, "count");
}

/** A duration in milliseconds, or the no-value dash when the row has none. */
export function durationOrDash(ms: number | null): string {
  return ms === null ? NO_VALUE : formatDuration(ms);
}

/** Recorded permission waits and their total time; zero for none, a dash before the read loads. */
export function waitOrDash(wait: ToolRow["wait"]): string {
  if (wait === null) return NO_VALUE;
  return wait.count === 0 ? "0" : `${countOrDash(wait.count)} · ${formatDuration(wait.ms)}`;
}
