// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { listItem, sessionSummary } from "./session-fixtures";
import { RUNNING_IDLE_MS, sessionState, startBuckets } from "./session-list";

test("recent activity expires after six minutes without implying a successful outcome", () => {
  const atMs = Date.parse("2026-11-01T01:00:00Z");
  const open = sessionSummary({
    status: "unknown",
    end: null,
    last_activity_at: "2026-11-01T01:00:00Z",
  });
  // A busy session's stored activity reaches 302 s old just before its capped settle lands.
  expect(sessionState(open, atMs + 302_000).label).toBe("Running");
  expect(sessionState(open, atMs + RUNNING_IDLE_MS - 1).label).toBe("Running");
  expect(sessionState(open, atMs + RUNNING_IDLE_MS)).toEqual({
    level: "unknown",
    label: "Unknown",
  });
  expect(sessionState({ ...open, last_activity_at: null }, atMs).label).toBe("Unknown");
  expect(sessionState(sessionSummary({ status: "error" }), atMs)).toEqual({
    level: "critical",
    label: "Failed",
  });
});

test("a session read as superseded is a bug, since only a turn ends that way", () => {
  const atMs = Date.parse("2026-11-01T01:00:00Z");
  expect(() => sessionState(sessionSummary({ status: "superseded" }), atMs)).toThrow(
    "cannot show session status superseded",
  );
});

test("the start strip counts each session in its start's bucket, a failed one under its harness and among the failed", () => {
  const span = { startMs: Date.parse("2026-11-01T00:00:00Z"), durationMs: 10 * 3_600_000 };
  const started = (id: string, start: string, overrides: Parameters<typeof listItem>[0] = {}) =>
    listItem({ id: id.repeat(32), start, ...overrides });
  const buckets = startBuckets(
    [
      started("a", "2026-10-31T23:59:59Z"),
      started("b", "2026-11-01T00:00:00Z"),
      started("c", "2026-11-01T03:59:59.999999999Z", { harness: "codex" }),
      started("d", "2026-11-01T04:00:00Z", { status: "error" }),
      started("e", "2026-11-01T10:00:05Z"),
    ],
    span,
    4 * 3_600_000,
  );
  expect(
    buckets.map((bucket) => [
      new Date(bucket.startMs).toISOString(),
      Object.fromEntries(bucket.harnessCounts),
      bucket.failedCount,
    ]),
  ).toEqual([
    ["2026-11-01T00:00:00.000Z", { "claude-code": 1, codex: 1 }, 0],
    ["2026-11-01T04:00:00.000Z", { "claude-code": 1 }, 1],
    ["2026-11-01T08:00:00.000Z", { "claude-code": 1 }, 0],
  ]);
});
