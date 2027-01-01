import {
  getUncountedQueryKey,
  uncounted,
} from "@scry/api/endpoints/pipeline-health/pipeline-health";
import type { UncountedReason, UnreadPathReason, UncountedParams } from "@scry/api/model";
import { windowQueryOptions } from "./time-range";
import type { TimeWindow } from "./time-range";

/** Keep the exact range the first request read so it doesn't slide as the reader pages back. */
export function uncountedOptions(timeWindow: TimeWindow, nowMs: number) {
  return windowQueryOptions(timeWindow, nowMs, (params) => ({
    queryKey: getUncountedQueryKey(params),
    queryFn: async ({ signal }) => ({ data: (await uncounted(params, { signal })).data, params }),
  }));
}

/**
 * What the totals of session `sessionId` and those below it leave out, over all time: a record that
 * states no time is placed when the agent read it, which can be long after the session.
 */
export function sessionUncountedParams(sessionId: string): UncountedParams {
  return {
    from: "1970-01-01T00:00:00Z",
    to: "2262-01-01T00:00:00Z",
    session_id: sessionId,
  };
}

/** Why a record isn't counted, as its row names it. */
export const UNCOUNTED_REASON_NAMES = {
  damaged: "Damaged line",
  implausible_tokens: "Impossible token count",
  unknown_kind: "Unknown kind of line",
  too_large: "Too large to read",
} as const satisfies Record<UncountedReason, string>;

/** Why a file or folder isn't read, as its row names it. */
export const UNREAD_PATH_REASON_NAMES = {
  unreadable: "Can't be opened",
  link_outside: "Links out of the agent's folder",
  name_not_utf8: "Its name isn't UTF-8",
} as const satisfies Record<UnreadPathReason, string>;

/**
 * What a total leaves out, in plain words for its warning, such as "3 replies not counted, because
 * scry can't read them."; null when every reply and file could be read.
 */
export function uncountedLine(
  replyCount: number,
  pathCount: number,
  recordCount = 0,
): string | null {
  const parts = [
    ...(replyCount === 0 && recordCount > 0
      ? [
          recordCount === 1
            ? "1 line not counted."
            : `${recordCount.toLocaleString("en-US")} lines not counted.`,
        ]
      : []),
    ...(replyCount === 0
      ? []
      : [
          replyCount === 1
            ? "1 reply not counted, because scry can't read it."
            : `${replyCount.toLocaleString("en-US")} replies not counted, because scry can't read them.`,
        ]),
    ...(pathCount === 0
      ? []
      : [
          pathCount === 1
            ? "1 file or folder can't be read, so its sessions may be missing."
            : `${pathCount.toLocaleString("en-US")} files and folders can't be read, so their sessions may be missing.`,
        ]),
  ];
  return parts.length === 0 ? null : parts.join(" ");
}
