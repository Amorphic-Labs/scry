// @vitest-environment node
import type { MonitorRunOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { accountDisplayNames } from "#/lib/group-label";
import { monitorFixture } from "#/lib/monitor-fixtures";
import {
  boundedChart,
  groupKey,
  groupLabel,
  matchBars,
  observedKeys,
  rawGroupLabel,
  runChart,
  runValue,
} from "./overview-data";

function run(
  at: string,
  keys: readonly string[],
  status: MonitorRunOutput["status"] = { kind: "ok" },
): MonitorRunOutput {
  return {
    ran_at: at,
    scheduled_at: at,
    range_start: at,
    range_end: at,
    status,
    crossing: keys.map((key) => ({
      group: [{ dimension: "tool", value: key }],
      severity: "critical",
      value: 5,
    })),
    groups_returned: keys.length,
    alert_ids: [],
    read: { elapsed_ms: 40, rows_read: 100, bytes_read: 500 },
  };
}

test("observed key bounds use returned successful runs, not failed reads or array order", () => {
  const keys = observedKeys([
    run("2026-01-02T02:00:00Z", ["shell"]),
    run("2026-01-02T01:00:00Z", ["shell", "read"]),
    run("2026-01-01T00:00:00Z", ["shell"], { kind: "write_failed" }),
  ]);
  expect(keys).toEqual([
    {
      key: groupKey([{ dimension: "tool", value: "shell" }]),
      group: [{ dimension: "tool", value: "shell" }],
      first: "2026-01-02T01:00:00Z",
      last: "2026-01-02T02:00:00Z",
      observations: 2,
    },
    {
      key: groupKey([{ dimension: "tool", value: "read" }]),
      group: [{ dimension: "tool", value: "read" }],
      first: "2026-01-02T01:00:00Z",
      last: "2026-01-02T01:00:00Z",
      observations: 1,
    },
  ]);
});

test("run history keeps separate legend entries when two tool names display alike", () => {
  const monitor = monitorFixture("00000000-0000-4000-8000-000000000001", "Failing tools");
  const tools = ["mcp__github__list-issues", "mcp__github__list__issues"];
  const chart = runChart([run("2026-01-02T02:00:00Z", tools)], monitor, "value");
  const labels = new Map(chart.series.map((line) => [line.id, line.name]));
  for (const [index, value] of tools.entries()) {
    expect(labels.get(groupKey([{ dimension: "tool", value }]))).toBe(
      `#${index + 1} · tool: List issues · github`,
    );
  }
});

test("a group not recorded as crossing stays unknown rather than becoming zero", () => {
  const monitor = monitorFixture("00000000-0000-4000-8000-000000000001", "Failing tools");
  const chart = runChart(
    [run("2026-01-02T02:00:00Z", ["shell"]), run("2026-01-02T01:00:00Z", [])],
    monitor,
    "value",
  );
  expect(chart.series[0]?.values).toEqual([null, 5]);
  expect(chart.times).toEqual([
    Date.parse("2026-01-02T01:00:00Z"),
    Date.parse("2026-01-02T02:00:00Z"),
  ]);
});

test("six-hour bars sum observations on a uniform grid and leave unreported bins unknown", () => {
  const startMs = Date.parse("2026-01-02T00:00:00Z");
  const bars = matchBars(
    [
      run("2026-01-02T07:00:00Z", ["shell"]),
      run("2026-01-02T06:00:00Z", ["shell", "read"]),
      run("2026-01-02T01:00:00Z", [], { kind: "query_failed", error: "timeout" }),
      run("2026-01-02T12:00:00Z", ["outside"]),
    ],
    { startMs, endMs: Date.parse("2026-01-02T12:00:00Z") },
  );
  expect(bars.times).toEqual([startMs, Date.parse("2026-01-02T06:00:00Z")]);
  expect(bars.series[0]?.values).toEqual([null, 3]);
  expect(bars.bucket).toEqual({ count: 6, unit: "hour", time_zone: "UTC" });
});

test("a partial history keeps all requested bins without inventing zero observations", () => {
  const startMs = Date.parse("2026-01-01T00:00:00Z");
  const endMs = Date.parse("2026-01-03T00:00:00Z");
  const data = matchBars([run("2026-01-02T07:00:00Z", ["shell"])], { startMs, endMs });
  expect(data.series[0]?.values).toEqual([null, null, null, null, null, 1, null, null]);
  expect(data.times).toEqual(Array.from({ length: 8 }, (_, at) => startMs + at * 6 * 3_600_000));
  expect(matchBars([], { startMs, endMs }).series[0]?.values).toEqual(
    Array.from({ length: 8 }, () => null),
  );
  expect(boundedChart(data, startMs, endMs).series[0]?.values.filter((v) => v === 0)).toEqual([]);
});

test("firing-group counts follow alert IDs rather than pending crossings", () => {
  const pending = run("2026-01-02T07:00:00Z", ["shell"]);
  const monitor = monitorFixture("00000000-0000-4000-8000-000000000001", "Tools");
  expect(runValue(pending, "groups", monitor)).toBe(0);
  expect(
    runValue(
      { ...pending, alert_ids: ["00000000-0000-4000-8000-000000000055"] },
      "groups",
      monitor,
    ),
  ).toBe(1);
});

test("groupLabel and runChart format harness and account labels while keeping raw groupKey as series id", () => {
  const uuid = "d882a1b2-3c4d-5e6f-7a8b-9c0d1e2f3a4b";
  const group = [
    { dimension: "harness", value: "claude-code" },
    { dimension: "account", value: uuid },
    { dimension: "window", value: "five_hour" },
  ];
  const names = accountDisplayNames({
    readings_days: 7,
    options: [
      {
        harness: "claude-code",
        account: uuid,
        email: "odile@larkspur.example",
        reason: "test",
        tightest: {
          window: "five_hour",
          used_percent: 91,
          tightness: { kind: "lasts", resets_at: null, runway_hours: null },
        },
        windows: [],
      },
    ],
  });
  const monitor = monitorFixture(
    "00000000-0000-4000-8000-000000000002",
    "Quota window nearly used",
  );
  const quotaRun: MonitorRunOutput = {
    ran_at: "2026-01-02T02:00:00Z",
    scheduled_at: "2026-01-02T02:00:00Z",
    range_start: "2026-01-02T01:45:00Z",
    range_end: "2026-01-02T02:00:00Z",
    status: { kind: "ok" },
    crossing: [{ group, severity: "critical", value: 94 }],
    groups_returned: 1,
    alert_ids: [],
    read: { elapsed_ms: 20, rows_read: 10, bytes_read: 200 },
  };

  expect(groupLabel(group, { accountNames: names })).toBe(
    "Claude Code, odile@larkspur.example, 5-hour window",
  );
  expect(groupLabel(group)).toBe("Claude Code, account: d882a1b2, 5-hour window");
  expect(rawGroupLabel(group)).toBe(`harness: claude-code, account: ${uuid}, window: five_hour`);

  const chart = runChart([quotaRun], monitor, "value", { accountNames: names });
  expect(chart.series).toEqual([
    {
      id: groupKey(group),
      name: "Claude Code, odile@larkspur.example, 5-hour window",
      values: [94],
    },
  ]);
});
