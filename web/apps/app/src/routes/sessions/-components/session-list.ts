import type {
  SessionListItemOutput,
  SessionSummaryOutput,
  StepStatusOutput,
  TokenCountsOutput,
  TreeRollupOutput,
} from "@scry/api/model";
import type { StatusLevel } from "#/components/ui/status";
import { MINUTE_MS } from "#/lib/time-range";
import type { TimeSpan } from "#/lib/time-range";

/**
 * How long with no activity before a session with no end stops reading as running. It must exceed
 * the server's cap on settling the stored session facts that `last_activity_at` comes from
 * (`session_facts_wait_max_seconds` plus `session_poll_ms`, 5 minutes by default), or a busy
 * session reads as not running before each capped settle.
 */
export const RUNNING_IDLE_MS = 6 * MINUTE_MS;

/** How a recorded step reads in the timeline and turn table. */
export const STATUS_LABELS = {
  ok: "Done",
  error: "Failed",
  cancelled: "Cancelled",
  denied: "Denied",
  superseded: "Superseded",
  unknown: "No end recorded",
} as const satisfies Record<StepStatusOutput, string>;

/** A session can lack an outcome even when its last activity is known. */
export const SESSION_STATUS_LABELS = { ...STATUS_LABELS, unknown: "Unknown" } as const;

/** A session's state as the list shows it, with the status level its icon takes. */
export interface SessionState {
  readonly level: StatusLevel | "running";
  readonly label: string;
}

/**
 * The session's state at `nowMs`, counting activity in the last six minutes as running while
 * the outcome is unknown. Throws for the turn-only status `superseded`.
 */
export function sessionState(session: SessionSummaryOutput, nowMs: number): SessionState {
  const isRunning =
    session.status === "unknown" &&
    session.last_activity_at !== null &&
    nowMs - Date.parse(session.last_activity_at) < RUNNING_IDLE_MS;
  return sessionStateWithRunningFlag(session.status, { isRunning });
}

/**
 * The session's state when the caller already knows whether it is running. Only a recorded
 * success reads Done. Throws for the turn-only status `superseded`.
 */
export function sessionStateWithRunningFlag(
  status: StepStatusOutput,
  { isRunning }: { isRunning: boolean },
): SessionState {
  const label = SESSION_STATUS_LABELS[status];
  switch (status) {
    case "ok":
      return { level: "healthy", label };
    case "error":
      return { level: "critical", label };
    case "cancelled":
    case "denied":
      return { level: "warning", label };
    case "unknown":
      return isRunning ? { level: "running", label: "Running" } : { level: "unknown", label };
    case "superseded":
      throw new Error(`cannot show session status ${status}`);
    default: {
      const unknown: never = status;
      throw new Error(`cannot show session status ${String(unknown)}`);
    }
  }
}

/** The sessions that started in one bucket of the start strip. */
export interface StartBucket {
  readonly startMs: number;
  /** Every session, failed or not, by the harness id the API sends. */
  readonly harnessCounts: ReadonlyMap<string, number>;
  /** How many of them failed. */
  readonly failedCount: number;
}

/**
 * `sessions` by when each started, in buckets `bucketMs` wide from `span`'s start, the last one cut
 * at its end; a failed session counts under its harness and among the failed. A start past the span's end, which the list's read stamped by its own clock, counts
 * in the last bucket; one before its start counts nowhere.
 */
export function startBuckets(
  sessions: readonly SessionListItemOutput[],
  span: TimeSpan,
  bucketMs: number,
): StartBucket[] {
  const bucketCount = Math.max(1, Math.ceil(span.durationMs / bucketMs));
  const buckets = Array.from({ length: bucketCount }, (_, index) => ({
    startMs: span.startMs + index * bucketMs,
    harnessCounts: new Map<string, number>(),
    failedCount: 0,
  }));
  for (const { session } of sessions) {
    const index = Math.floor((Date.parse(session.start) - span.startMs) / bucketMs);
    const bucket = buckets[Math.min(index, bucketCount - 1)];
    if (index < 0 || bucket === undefined) continue;
    if (session.status === "error") bucket.failedCount += 1;
    bucket.harnessCounts.set(session.harness, (bucket.harnessCounts.get(session.harness) ?? 0) + 1);
  }
  return buckets;
}

/** A Grok Build SDK ledger records whole runs, without the calls needed to count or price usage. */
export function hasOnlyRunData(session: SessionSummaryOutput): boolean {
  return (
    session.harness === "grok-build" &&
    session.entrypoint === "cursor-sdk" &&
    session.llm_call_count === 0
  );
}

/** A child may contribute call data even when the parent records runs alone. */
export function hasOnlyRunTree(session: SessionSummaryOutput, tree: TreeRollupOutput): boolean {
  return hasOnlyRunData(session) && tree.child_session_count === 0;
}

/** Whether the summary establishes call coverage even for a turn with no recorded calls. */
export function hasCallSummary(session: SessionSummaryOutput | undefined): boolean {
  return session !== undefined && !hasOnlyRunData(session);
}

/** Every token of every bucket. */
export function tokenTotal(tokens: TokenCountsOutput): number {
  return (
    tokens.input_uncached +
    tokens.cache_read +
    tokens.cache_write_5m +
    tokens.cache_write_1h +
    tokens.cache_write_unspecified +
    tokens.output
  );
}
