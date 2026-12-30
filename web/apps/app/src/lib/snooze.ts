import { DAY_MS, HOUR_MS } from "./time-range";

/** How long a monitor's snooze or an inbox subject's mute lasts: an hour, a day or a week. */
export const SNOOZE_DURATIONS = [
  { label: "1 hour", durationMs: HOUR_MS },
  { label: "24 hours", durationMs: DAY_MS },
  { label: "7 days", durationMs: 7 * DAY_MS },
] as const;

/** When a snooze or a mute of `durationMs` from now ends, as the API takes it. */
export function snoozeEnd(durationMs: number): string {
  return new Date(Date.now() + durationMs).toISOString();
}
