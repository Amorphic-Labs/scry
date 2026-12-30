import { getErrorGroupsQueryOptions } from "@scry/api/endpoints/tools/tools";
import type { ErrorGroupsQueryResult } from "@scry/api/endpoints/tools/tools";
import { windowQueryOptions } from "./time-range";
import type { TimeWindow } from "./time-range";

type ErrorGroupsOptions = ReturnType<typeof getErrorGroupsQueryOptions<ErrorGroupsQueryResult>>;

/**
 * The error groups over the window's range: only those worth acting on when `isActionable` (a
 * request's or hook's, or a tool call's that failed 3 times in one session or in 5 sessions), else
 * every group.
 */
export function errorGroupsOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  { isActionable }: { isActionable: boolean },
): ErrorGroupsOptions {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    getErrorGroupsQueryOptions<ErrorGroupsQueryResult>({
      ...span,
      ...(isActionable ? { actionable: true } : {}),
    }),
  );
}
