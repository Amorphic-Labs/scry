// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { parallelSessionNames, sessionName } from "./session-name";

const session = {
  title: null,
  first_prompt: null,
  project: "example.org/harbor/ledger",
  cwd: "/work/checkout",
  start: "2026-01-01T12:00:00Z",
};

test("session labels preserve a title and fall back to project, folder or an untitled session with a time", () => {
  expect(sessionName({ ...session, title: "Review totals" })).toBe("Review totals");
  const project = sessionName({ ...session, title: "  " });
  expect(project).toMatch(/^ledger · .+\d:\d\d/u);
  const folder = sessionName({ ...session, project: null });
  expect(folder).toBe(project.replace("ledger", "checkout"));
  expect(sessionName({ ...session, project: null, cwd: null })).toBe(
    project.replace("ledger", "Untitled session"),
  );
});

test("an untitled session's start reads on a 24-hour clock", () => {
  // Built in the runner's zone, which the name is read in.
  const at = (hour: number) => new Date(2026, 0, 2, hour, 5).toISOString();
  expect(sessionName({ ...session, start: at(0) })).toBe("ledger · Jan 2, 00:05");
  expect(sessionName({ ...session, start: at(17) })).toBe("ledger · Jan 2, 17:05");
});

test("only matching untitled sessions get numbers, independent of list order", () => {
  const rows = [
    { session: { ...session, id: "b", title: " ", start: "2026-01-01T12:00:42Z" } },
    { session: { ...session, id: "a" } },
    { session: { ...session, id: "c", title: "Fix tests" } },
    { session: { ...session, id: "d", start: "2026-01-01T12:01:00Z" } },
  ];
  const labels = parallelSessionNames(rows);
  expect([...labels]).toEqual([
    ["a", `#1 · ${sessionName(session)}`],
    ["b", `#2 · ${sessionName(session)}`],
  ]);
  expect(parallelSessionNames(rows.toReversed())).toEqual(labels);
});

test("a first prompt names a session with no title, before its project, and takes no number", () => {
  const prompted = { ...session, first_prompt: "Why does the import stall?" };
  expect(sessionName(prompted)).toBe("Why does the import stall?");
  expect(sessionName({ ...prompted, title: "Review totals" })).toBe("Review totals");
  const rows = ["a", "b"].map((id) => ({ session: { ...prompted, id } }));
  expect(parallelSessionNames(rows)).toEqual(new Map());
});
