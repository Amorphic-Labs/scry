import { NetworkError } from "@scry/api/fetch";
import { Problem } from "@scry/api/model";

const RETRY_MAX = 3;

/** The statuses a retry can change: a gateway's failure, or the server busy (`/problems/busy`). */
const RETRIED_STATUSES = new Set([502, 503, 504]);

/**
 * The wait a busy answer names (its problem's `retry_after` seconds), in milliseconds; undefined
 * for any other error.
 */
function retryAfterMs(error: Error): number | undefined {
  // The client doesn't validate error bodies, so the problem is read only once it parses.
  const problem = Problem.safeParse("info" in error ? error.info : undefined);
  const retryAfter = problem.success ? problem.data.retry_after : undefined;
  return retryAfter === undefined ? undefined : retryAfter * 1000;
}

/**
 * TanStack Query's `retry`: true for no response, or a 502, 503 or 504 with a JSON body, at most
 * three times. A 500 is the server failing the request itself, which a retry repeats while adding
 * load; a busy server answers 503 instead. A busy answer that names its wait isn't retried while
 * the read is pending: it fails at once, so its panel says why rather than holding a skeleton for
 * minutes (web/DESIGN.md "States"), and `refetchAfterBusy` reads it again once the wait is over.
 */
export function canRetry(failureCount: number, error: Error): boolean {
  if (failureCount >= RETRY_MAX) return false;
  if (error instanceof NetworkError) return true;
  if (retryAfterMs(error) !== undefined) return false;
  // The generated client sets `status` only on a non-2xx response whose body is JSON. A non-JSON
  // error body (a proxy's HTML page) arrives as a `SyntaxError` without one, and a 4xx, a body that
  // fails its schema or an aborted request won't change on a retry.
  return (
    "status" in error && typeof error.status === "number" && RETRIED_STATUSES.has(error.status)
  );
}

/** TanStack Query's `retryDelay`, in milliseconds: doubling from 1 s up to 30 s. */
export function retryDelay(failureCount: number): number {
  return Math.min(1000 * 2 ** failureCount, 30_000);
}

// A read that stays busy waits at most 2^4 times the answer's wait between reads.
const BUSY_BACKOFF_STEP_MAX = 4;

/**
 * TanStack Query's `refetchInterval`: a read that failed on a busy answer reads again after the
 * wait the answer names, doubled for each earlier failed fetch of the read up to 16 times, while
 * its panel shows the failure; otherwise no interval of its own.
 */
export function refetchAfterBusy(query: {
  readonly state: {
    readonly status: string;
    readonly error: unknown;
    readonly errorUpdateCount: number;
  };
}): number | false {
  const { status, error, errorUpdateCount } = query.state;
  if (status !== "error" || !(error instanceof Error)) return false;
  const waitMs = retryAfterMs(error);
  if (waitMs === undefined || waitMs === 0) return false;
  // Query counts a read's failed fetches over its life, never in a row, so the first busy failure
  // after a recovery can wait longer than the answer asks.
  return waitMs * 2 ** Math.min(errorUpdateCount - 1, BUSY_BACKOFF_STEP_MAX);
}
