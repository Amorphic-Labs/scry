import type { ReplayRunOutput } from "@scry/api/model";
import type { UseQueryResult } from "@tanstack/react-query";
import {
  NO_VALUE,
  formatCount,
  formatDuration,
  formatSentenceDuration,
} from "#/components/charts/format";
import type { TabSummary } from "./pipeline-tab-bar";

/**
 * Where a replay run stands: failed, with the failure, once a step or its listing failed, even
 * after a later run replaced it; else done once it ended; else paused, with the disk ClickHouse
 * lacks, while the runner waits for disk; else waiting while a step waits; else running.
 */
export type RunState =
  | { readonly status: "failed"; readonly reason: string }
  | { readonly status: "done" }
  | { readonly status: "paused"; readonly reason: string }
  | { readonly status: "waiting" }
  | { readonly status: "running" };

/** A run's state from its end and its stall. */
export function runState({ ended_at: endedAt, stall }: ReplayRunOutput): RunState {
  // A superseded run ends with its failing stall kept, so the failure outranks the end.
  if (stall?.kind === "failing") return { status: "failed", reason: stall.reason };
  if (endedAt !== null) return { status: "done" };
  if (stall === null) return { status: "running" };
  switch (stall.kind) {
    case "low_disk":
      return { status: "paused", reason: stall.reason };
    case "waiting":
      return { status: "waiting" };
    default: {
      const unknown: never = stall.kind;
      throw new Error(`cannot read replay stall ${JSON.stringify(unknown)}`);
    }
  }
}

/** Each state's name, as its row and the tab bar show it. */
export const RUN_STATE_NAMES = {
  failed: "Failed",
  done: "Done",
  paused: "Paused",
  waiting: "Waiting",
  running: "Running",
} as const satisfies Record<RunState["status"], string>;

/**
 * How much each state asks for attention, which tints its row and colors its state: a failed run
 * critical, a run paused for disk a warning, the others none.
 */
export const RUN_STATE_ATTENTION = {
  failed: "critical",
  done: null,
  paused: "warning",
  waiting: null,
  running: null,
} as const satisfies Record<RunState["status"], "critical" | "warning" | null>;

/** What started a run, in words: a version bump, a person on demand, or a purge. */
export const TRIGGER_NAMES = {
  version_bump: "Version bump",
  session: "On demand",
  owner: "On demand",
  all: "On demand",
  purge_session: "Purge",
  purge_secret: "Purge",
} as const satisfies Record<ReplayRunOutput["trigger"], string>;

/** A run's steps done of its total, such as "812 of 1,904"; the total is a dash until listed. */
export function stepsText({ steps_done: done, steps_total: total }: ReplayRunOutput): string {
  return `${formatCount(done)} of ${total === null ? NO_VALUE : formatCount(total)}`;
}

/**
 * How long a run took, measured at `nowMs`: an ended run its end less its start; a stalled one
 * "stopped after" its time to the stall; a running one "about N left" at its rate so far, once it
 * has done a step of a listed total; else a dash.
 */
export function tookText(run: ReplayRunOutput, nowMs: number): string {
  const startMs = Date.parse(run.started_at);
  if (run.stall !== null) {
    return `stopped after ${formatSentenceDuration(Date.parse(run.stall.since) - startMs)}`;
  }
  if (run.ended_at !== null) return formatDuration(Date.parse(run.ended_at) - startMs);
  if (run.steps_total === null || run.steps_done === 0) return NO_VALUE;
  const msPerStep = (nowMs - startMs) / run.steps_done;
  return `about ${formatSentenceDuration((run.steps_total - run.steps_done) * msPerStep)} left`;
}

/** The share of a run's steps done, 0 to 1: 0 until its steps are listed, 1 when it listed none. */
export function doneShare({ steps_done: done, steps_total: total }: ReplayRunOutput): number {
  if (total === null) return 0;
  return total === 0 ? 1 : done / total;
}

/**
 * The runs the Replays tab lists: the `newest` page of runs and `unfinished`, the lag's runs that
 * haven't ended, each once, newest started first, a page run first among runs started at once.
 * A run in both shows as the page has it.
 */
export function listedRuns(
  newest: readonly ReplayRunOutput[],
  unfinished: readonly ReplayRunOutput[],
): ReplayRunOutput[] {
  const pageIds = new Set(newest.map((run) => run.id));
  const runs = [...newest, ...unfinished.filter((run) => !pageIds.has(run.id))];
  // The sort is stable, so runs that started at once keep the page's order, then the lag's.
  runs.sort((a, b) => Date.parse(b.started_at) - Date.parse(a.started_at));
  return runs;
}

/**
 * The Replays tab's state in the bar, from the listed `runs`: the newest unended run's steps, else
 * the newest run's state, or "none" with no run; a warning when that run failed or is paused for
 * disk. Pending, or unknown once a read failed, until the `replays` page loads, and until the `lag`
 * answers unless a listed run is unended.
 */
export function replaysSummary(
  runs: readonly ReplayRunOutput[] | null,
  { replays, lag }: { replays: UseQueryResult["status"]; lag: UseQueryResult["status"] },
): TabSummary {
  if (runs === null) return replays === "error" ? { status: "unknown" } : { status: "pending" };
  const running = runs.find((run) => run.ended_at === null);
  // Without the lag, a run older than the page may still be running, so only a listed run that is
  // running settles the state.
  if (running === undefined && lag !== "success") {
    return lag === "error" ? { status: "unknown" } : { status: "pending" };
  }
  const shown = running ?? runs[0];
  if (shown === undefined) return { status: "known", level: "healthy", figure: "none" };
  const { status } = runState(shown);
  return {
    status: "known",
    level: RUN_STATE_ATTENTION[status] === null ? "healthy" : "warning",
    figure: shown.ended_at === null ? stepsText(shown) : RUN_STATE_NAMES[status],
  };
}
