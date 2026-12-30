// @vitest-environment node
import type { MonitorOutput } from "@scry/api/model";
import type { MonitorState } from "./monitor-rows";
import { expect, test } from "vite-plus/test";
import { activityFixture, firingFixture, monitorFixture, stateFixture } from "./monitor-fixtures";
import {
  MONITOR_GROUPS,
  monitorCounts,
  monitorState,
  monitorStatus,
  querySummary,
} from "./monitor-rows";

const tools = monitorFixture("00000000-0000-4000-8000-000000000001", "Tool failing");

test("one firing group has the plain status, while several name their count", () => {
  expect(monitorStatus({ kind: "firing", groupCount: 1, severity: "critical" }).label).toBe(
    "Firing",
  );
  expect(monitorStatus({ kind: "firing", groupCount: 2, severity: "warning" }).label).toBe(
    "Firing, 2 groups",
  );
});

test("a monitor stands where its alerts and its latest run put it, the monitor's own state first", () => {
  const failedLast = activityFixture(tools, [{ kind: "failed" }, { kind: "ok" }]);
  const cases = [
    [[stateFixture(tools, "disabled")], failedLast, { kind: "off" }],
    [[stateFixture(tools, "waiting")], null, { kind: "waiting" }],
    [
      [firingFixture(tools, "warning", 1), firingFixture(tools, "critical", 2)],
      failedLast,
      { kind: "firing", groupCount: 2, severity: "critical" },
    ],
    [
      [firingFixture(tools, "warning", 1)],
      null,
      { kind: "firing", groupCount: 1, severity: "warning" },
    ],
    [[stateFixture(tools, "ok")], failedLast, { kind: "failed" }],
    [
      [stateFixture(tools, "ok")],
      activityFixture(tools, [{ kind: "ok" }, { kind: "failed" }]),
      { kind: "ok" },
    ],
    // Another monitor's firing is not this one's.
    [
      [
        firingFixture(
          monitorFixture("00000000-0000-4000-8000-000000000002", "Other"),
          "critical",
          3,
        ),
      ],
      null,
      { kind: "ok" },
    ],
  ] as const;
  for (const [alerts, activity, expected] of cases) {
    expect(monitorState(tools, alerts, activity)).toEqual(expected);
  }
  const snoozedUntil = "2026-01-02T00:00:00Z";
  expect(
    monitorState(
      tools,
      [
        {
          ...stateFixture(tools, "ok"),
          state: { kind: "snoozed", since: "2026-01-01T00:00:00Z", until: snoozedUntil },
        },
      ],
      null,
    ),
  ).toEqual({ kind: "snoozed", until: snoozedUntil });
});

test("the context line counts the monitors firing, failing, waiting for their metrics and on", () => {
  const off = monitorFixture("00000000-0000-4000-8000-000000000004", "Off", { isEnabled: false });
  const rows = [
    { monitor: tools, state: { kind: "firing", groupCount: 2, severity: "critical" } },
    { monitor: tools, state: { kind: "failed" } },
    { monitor: tools, state: { kind: "waiting" } },
    { monitor: tools, state: { kind: "waiting" } },
    { monitor: tools, state: { kind: "ok" } },
    { monitor: off, state: { kind: "off" } },
  ] as const;
  expect(monitorCounts(rows.map((row) => ({ ...row, activity: null })))).toEqual({
    firing: 1,
    failed: 1,
    waiting: 2,
    on: 5,
    all: 6,
  });
});

test("a monitor's query reads as its description's first sentence, else its value, metric, groups and range", () => {
  expect(querySummary(tools)).toBe("failure_rate of tools.calls per tool over 1 h");
  expect(querySummary({ ...tools, description: "Tool calls fail. Check the server." })).toBe(
    "Tool calls fail.",
  );
  const sql: MonitorOutput = {
    ...tools,
    query: { source: "sql", sql: "SELECT 1", parameters: [] },
    description: "A tool call ran past its limit. Check the command.",
  };
  expect(querySummary(sql)).toBe("A tool call ran past its limit.");
  expect(querySummary({ ...sql, description: "" })).toBe("A SQL query");
});

test("each monitor state sits in exactly one of the page's groups", () => {
  const kinds = [
    "firing",
    "pending",
    "failed",
    "snoozed",
    "waiting",
    "off",
    "ok",
  ] as const satisfies ReadonlyArray<MonitorState["kind"]>;
  const grouped: string[] = MONITOR_GROUPS.flatMap((group) => [...group.states]);
  grouped.sort();
  const expected: string[] = [...kinds];
  expected.sort();
  expect(grouped).toEqual(expected);
});
