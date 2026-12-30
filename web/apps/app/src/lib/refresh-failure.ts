import type { UseQueryResult } from "@tanstack/react-query";
import type { MetricQueryError } from "@scry/api/endpoints/metrics/metrics";
import { formatClockTime } from "#/components/charts/format";
import type { PanelState } from "#/components/ui/panel";
import { describeError } from "#/lib/problem";

/** What a failure reads of a query, whatever its data. */
export type QueryRead = Pick<
  UseQueryResult<unknown, MetricQueryError>,
  "status" | "data" | "error" | "failureReason" | "dataUpdatedAt" | "refetch"
>;

/** The failed fetches among some queries: what went wrong, the data still shown, and a retry. */
export interface Failure {
  /** A short plain message, such as "scry is busy. Try again in a moment." */
  readonly message: string;
  /** The raw problem or client error, for the error row's tooltip. */
  readonly detail: string | null;
  /** When the oldest data still shown was fetched, or null when a query never loaded. */
  readonly lastGoodTime: string | null;
  readonly onRetry: () => void;
}

/**
 * The failure among `queries`, or null when none failed. A query still retrying after a failure
 * counts as failed: a busy server's retries can wait minutes, and its panel says why at once rather
 * than holding its skeleton (web/DESIGN.md "States").
 */
export function failureOf(queries: readonly QueryRead[]): Failure | null {
  const failed = queries.filter(
    (query) =>
      query.status === "error" || (query.status === "pending" && query.failureReason !== null),
  );
  const [first] = failed;
  if (first === undefined) return null;
  const { message, detail } = describeError(first.error ?? first.failureReason);
  return {
    message,
    detail,
    lastGoodTime: failed.some((query) => query.data === undefined)
      ? null
      : formatClockTime(Math.min(...failed.map((query) => query.dataUpdatedAt))),
    onRetry: () => {
      // A failed retry shows in each query's own state.
      for (const query of failed) void query.refetch();
    },
  };
}

/**
 * A panel's state: its data, or under a failure its error with a retry. When the figures already
 * name a failed refresh for the page, a panel with its last good data only says when it's from.
 */
export function panelState(
  failure: Failure | null,
  { isPageStale }: { isPageStale: boolean },
): PanelState {
  if (failure === null) return { status: "success" };
  if (failure.lastGoodTime !== null && isPageStale) {
    return { status: "stale", lastGoodTime: failure.lastGoodTime };
  }
  return {
    status: "error",
    message: failure.message,
    detail: failure.detail,
    lastGoodTime: failure.lastGoodTime,
    onRetry: failure.onRetry,
  };
}

/**
 * When the data a failed query still holds was fetched, as its panel's error names it, so a failed
 * refresh keeps that data on screen; null when no fetch has succeeded.
 */
export function lastGoodTime(
  query: Pick<UseQueryResult<unknown, unknown>, "data" | "dataUpdatedAt">,
): string | null {
  return query.data === undefined ? null : formatClockTime(query.dataUpdatedAt);
}

/** A failed query's parts its panel shows: the problem, the data it still holds, a retry. */
interface FailedQuery extends Pick<
  UseQueryResult<unknown, unknown>,
  "data" | "dataUpdatedAt" | "refetch"
> {
  readonly error: unknown;
}

/** A failed query's panel state, whose retry fetches the query again. */
interface FailedPanelState extends Extract<PanelState, { status: "error" }> {
  readonly onRetry: () => void;
}

/** The state of a panel whose `query` failed, in plain words, its raw detail in the tooltip. */
export function failedPanel(query: FailedQuery): FailedPanelState {
  const { message, detail } = describeError(query.error);
  return {
    status: "error",
    message,
    detail,
    lastGoodTime: lastGoodTime(query),
    onRetry: () => {
      // A failed retry shows in this same panel.
      void query.refetch();
    },
  };
}
