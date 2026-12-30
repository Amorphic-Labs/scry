import { getInboxQueryOptions } from "@scry/api/endpoints/attention/attention";
import type { InboxQueryResult } from "@scry/api/endpoints/attention/attention";
import { DEFAULT_WINDOW, windowQueryOptions } from "./time-range";
import type { TimeWindow } from "./time-range";

type InboxOptions = ReturnType<typeof getInboxQueryOptions<InboxQueryResult>>;

/**
 * How often a view of the open alerts re-reads the inbox: monitors run every minute by default, so a
 * 30 s poll shows a change within about one run.
 */
export const INBOX_POLL_MS = 30_000;

/** The inbox: the waits open now, and the alerts open or resolved in the window. */
export function inboxOptions(timeWindow: TimeWindow, nowMs: number): InboxOptions {
  return windowQueryOptions(timeWindow, nowMs, (span) => getInboxQueryOptions(span));
}

/**
 * The inbox over the default window, whose firing alerts the bell and Monitors' Firing
 * list and the Monitors nav item counts.
 */
export function defaultWindowInboxOptions(): InboxOptions {
  // A range only bounds resolved alerts, and its callers read only open ones, so any range finds the
  // same alerts. The window is relative: its span resolves when each fetch runs, and its length alone
  // picks the chart bucket that `nowMs` would, so no clock is read here.
  return inboxOptions(DEFAULT_WINDOW, 0);
}
