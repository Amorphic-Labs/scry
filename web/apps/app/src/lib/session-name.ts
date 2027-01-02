import type { CostliestSessionsOutput, SessionSummaryOutput } from "@scry/api/model";
import { folderName } from "./folder-name";
import { numberedNames } from "./numbered-names";
import { projectName } from "./project-name";

const startTime = new Intl.DateTimeFormat("en-US", {
  month: "short",
  day: "numeric",
  hour: "numeric",
  minute: "2-digit",
  hourCycle: "h23",
});

/**
 * What a session is called: its title, else the first line a person typed into it, which reads
 * muted (`SessionName`); null without either.
 */
export function givenName(
  session: Pick<SessionSummaryOutput, "title" | "first_prompt">,
): string | null {
  return session.title !== null && session.title.trim() !== ""
    ? session.title
    : session.first_prompt;
}

/** A cost ranking's session by {@link givenName}; a deleted one, whose usage alone was kept, by that. */
export function rankedName(
  session: Pick<CostliestSessionsOutput["items"][number], "title" | "first_prompt" | "is_deleted">,
): string | null {
  return session.is_deleted ? "Deleted session" : givenName(session);
}

/** Identify a session no one named or prompted by its project and start time wherever it appears. */
export function sessionName(
  session: Pick<SessionSummaryOutput, "title" | "first_prompt" | "project" | "cwd" | "start">,
): string {
  const given = givenName(session);
  if (given !== null) return given;
  let place = "Untitled session";
  if (session.project !== null) place = projectName(session.project);
  else if (session.cwd !== null) place = folderName(session.cwd);
  return `${place} · ${startTime.format(Date.parse(session.start))}`;
}

/** Number matching unnamed sessions before filtering, with the number visible even in a narrow row. */
export function parallelSessionNames(
  rows: ReadonlyArray<{
    session: Pick<
      SessionSummaryOutput,
      "id" | "title" | "first_prompt" | "project" | "cwd" | "start"
    >;
  }>,
): Map<string, string> {
  const unnamed = rows.filter(({ session }) => givenName(session) === null);
  return numberedNames(
    unnamed.map(({ session }) => ({ id: session.id, name: sessionName(session) })),
  );
}
