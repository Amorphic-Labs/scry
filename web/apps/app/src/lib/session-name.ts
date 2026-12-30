import type { SessionSummaryOutput } from "@scry/api/model";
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

/** Identify an untitled session by its project and start time wherever it appears. */
export function sessionName(
  session: Pick<SessionSummaryOutput, "title" | "project" | "cwd" | "start">,
): string {
  if (session.title !== null && session.title.trim() !== "") return session.title;
  let place = "Untitled session";
  if (session.project !== null) place = projectName(session.project);
  else if (session.cwd !== null) place = folderName(session.cwd);
  return `${place} · ${startTime.format(Date.parse(session.start))}`;
}

/** Number matching untitled sessions before filtering, with the number visible even in a narrow row. */
export function parallelSessionNames(
  rows: ReadonlyArray<{
    session: Pick<SessionSummaryOutput, "id" | "title" | "project" | "cwd" | "start">;
  }>,
): Map<string, string> {
  const untitled = rows.filter(
    ({ session }) => session.title === null || session.title.trim() === "",
  );
  return numberedNames(
    untitled.map(({ session }) => ({ id: session.id, name: sessionName(session) })),
  );
}
