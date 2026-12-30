import { Problem } from "@scry/api/model";
import { BAD_SQL_DETAIL } from "../dev-data/api.ts";
import type { MockDataset } from "../dev-data/datasets.ts";
import { failingReadsOf } from "../dev-data/world.ts";

// What the browser checks count as a fault, apart from Playwright, so unit tests hold the rules.

/** What went wrong while a page loaded and settled. */
export interface Faults {
  readonly consoleErrors: string[];
  readonly failedReads: string[];
}

/** An API read's error answer, as the page received it. */
export interface ErrorAnswer {
  readonly method: string;
  readonly pathname: string;
  readonly status: number;
  /** Its body, unknown until parsed; null when it isn't JSON. */
  readonly body: unknown;
}

// The parts of the API's problem body that say which error the mock sent.
const ProblemKind = Problem.pick({ type: true, detail: true });

/**
 * Whether `dataset` sends `answer` on purpose: only a rough week does, a busy 503 on each read its
 * profile fails and its ClickHouse error on a SQL statement.
 */
export function isOnPurpose(dataset: MockDataset, answer: ErrorAnswer): boolean {
  const problem = ProblemKind.safeParse(answer.body);
  if (dataset !== "rough" || !problem.success) return false;
  const isBusy =
    answer.status === 503 &&
    answer.method === "GET" &&
    problem.data.type === "/problems/busy" &&
    failingReadsOf(dataset).includes(answer.pathname);
  const isBadSql =
    answer.status === 400 &&
    answer.method === "POST" &&
    answer.pathname === "/api/v0/query" &&
    problem.data.type === "/problems/invalid-request" &&
    problem.data.detail === BAD_SQL_DETAIL;
  return isBusy || isBadSql;
}

/**
 * Whether `message`, a console error or an uncaught one, reports a hydration mismatch, which only
 * the dev server's route rendering can cause: the shipped build serves a static shell and renders
 * every route in the browser. React reports a mismatch that throws as an uncaught error and one in
 * attributes alone as a console error.
 */
export function isDevHydration(message: string): boolean {
  return (
    message.startsWith("Hydration failed") ||
    message.startsWith("A tree hydrated but some attributes")
  );
}
