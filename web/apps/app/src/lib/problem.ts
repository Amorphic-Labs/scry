import { NetworkError } from "@scry/api/fetch";
import { Problem } from "@scry/api/model";
import type { ProblemOutput } from "@scry/api/model";

/** A problem as one line: its title, then its detail when it has one ("Bad request: too long"). */
function problemSummary(problem: ProblemOutput): string {
  return [problem.title, problem.detail].filter((part) => part != null).join(": ");
}

/**
 * A failed request's problem as one line, as `problemSummary` writes it; null when `info`, the
 * error body the client doesn't validate, isn't a problem.
 */
export function problemText(info: unknown): string | null {
  const problem = Problem.safeParse(info);
  return problem.success ? problemSummary(problem.data) : null;
}

/**
 * A failed request's errors by the form field each names (a 422's `errors`, whose JSON pointers,
 * such as `/person`, name fields), with every other error and a problem without field errors under
 * `form`. `fields` maps a pointer's name to its field.
 */
export function problemFieldErrors<TField extends string>(
  info: unknown,
  { fields, form }: { fields: ReadonlyMap<string, TField>; form: TField },
): Map<TField, string> {
  const errors = new Map<TField, string>();
  // The client doesn't validate error bodies, so a problem's errors are read only once it parses.
  const problem = Problem.safeParse(info);
  if (!problem.success) {
    errors.set(form, "The scry API didn't answer; try again");
    return errors;
  }
  for (const fieldError of problem.data.errors ?? []) {
    const field = fields.get(fieldError.field.replace(/^\//u, "")) ?? form;
    errors.set(
      field,
      [errors.get(field), fieldError.message].filter((m) => m !== undefined).join("; "),
    );
  }
  if (errors.size === 0) errors.set(form, problemSummary(problem.data));
  return errors;
}

/** The body a failed request's error carries; undefined for a failure with none, such as a timeout. */
export function errorInfo(error: unknown): unknown {
  return typeof error === "object" && error !== null && "info" in error ? error.info : undefined;
}

/** Whether `error` is the server no longer holding the count a read named. */
export function isTableGone(error: unknown): boolean {
  const problem = Problem.safeParse(errorInfo(error));
  return problem.success && problem.data.type === "/problems/table-gone";
}

/** The plain message for each problem the server names (`type`), as a failed panel shows it. */
const PROBLEM_MESSAGES: Readonly<Record<string, string>> = {
  "/problems/busy": "scry is busy. Try again in a moment.",
  "/problems/internal": "scry couldn't answer this.",
  "/problems/not-found": "Not found.",
  "/problems/table-gone": "These figures are out of date. Refresh to update them.",
  "/problems/invalid-request": "scry couldn't read this request.",
  "/problems/validation": "scry couldn't read this request.",
};

/**
 * A failed request as a reader sees it: a short plain message, and the raw detail (the problem's
 * title and detail, or the client's error) for a tooltip. No response at all reads "Can't reach
 * scry", a request that ran out of time "This took too long to load", a status without a problem
 * by its class, and anything else, such as a page that failed to render, "Something went wrong".
 */
export function describeError(error: unknown): { message: string; detail: string | null } {
  const problem = Problem.safeParse(errorInfo(error));
  if (problem.success) {
    return {
      message: PROBLEM_MESSAGES[problem.data.type] ?? `${problem.data.title}.`,
      detail: problemSummary(problem.data),
    };
  }
  const detail = error instanceof Error ? error.message : null;
  if (error instanceof DOMException && error.name === "TimeoutError") {
    return { message: "This took too long to load.", detail };
  }
  if (error instanceof NetworkError) {
    return { message: "Can't reach scry.", detail };
  }
  const status =
    typeof error === "object" &&
    error !== null &&
    "status" in error &&
    typeof error.status === "number"
      ? error.status
      : null;
  if (status === 404) return { message: "Not found.", detail };
  if (status !== null && status >= 500) return { message: "scry couldn't answer this.", detail };
  return { message: "Something went wrong.", detail };
}
