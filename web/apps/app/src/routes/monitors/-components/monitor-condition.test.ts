// @vitest-environment node
import { expect, test } from "vite-plus/test";
import {
  conditionClauses,
  crossingOf,
  groupRows,
  matchAlertCount,
  matchSentence,
  missingColumn,
} from "./monitor-condition";
import type { GroupRow } from "./monitor-condition";
import type { ParsedCondition } from "./monitor-draft";

const AT_LEAST: ParsedCondition = {
  comparison: "at_least",
  critical: { value: 0.5, resolveAt: 0.4 },
  warning: { value: 0.25, resolveAt: null },
  minCount: 20,
};

const row = (value: number | null, samples = 30): GroupRow => ({
  labels: ["tool"],
  value,
  samples,
});

test("a group crosses the highest level its value reaches, and a value on the line crosses it", () => {
  expect(crossingOf(row(0.5), AT_LEAST)).toBe("critical");
  expect(crossingOf(row(0.564), AT_LEAST)).toBe("critical");
  expect(crossingOf(row(0.25), AT_LEAST)).toBe("warning");
  expect(crossingOf(row(0.24), AT_LEAST)).toBeNull();
});

test("an at-most condition crosses on the low side, critical first", () => {
  const atMost: ParsedCondition = {
    comparison: "at_most",
    critical: { value: 1, resolveAt: null },
    warning: { value: 5, resolveAt: null },
    minCount: 0,
  };
  expect(crossingOf(row(1), atMost)).toBe("critical");
  expect(crossingOf(row(3), atMost)).toBe("warning");
  expect(crossingOf(row(6), atMost)).toBeNull();
});

test("a group short of the minimum samples, or with no value, crosses nothing", () => {
  expect(crossingOf(row(0.9, 19), AT_LEAST)).toBeNull();
  expect(crossingOf(row(0.9, 20), AT_LEAST)).toBe("critical");
  expect(crossingOf(row(null), AT_LEAST)).toBeNull();
  expect(crossingOf(row(Number.POSITIVE_INFINITY), AT_LEAST)).toBeNull();
});

test("a condition with one level judges by that level alone", () => {
  const warningOnly: ParsedCondition = { ...AT_LEAST, critical: null, minCount: 0 };
  expect(crossingOf(row(0.9), warningOnly)).toBe("warning");
});

test("the condition says each level's crossing and its resolving in the metric's unit", () => {
  expect(conditionClauses(AT_LEAST, "ratio")).toEqual([
    {
      severity: "critical",
      text: "when a group's value is at least 50.0%, resolving once it is back below 40.0%",
    },
    {
      severity: "warning",
      text: "when a group's value is at least 25.0%, resolving once it is back below 25.0%",
    },
  ]);
  const atMost: ParsedCondition = {
    comparison: "at_most",
    critical: { value: 3, resolveAt: 4 },
    warning: null,
    minCount: 0,
  };
  expect(conditionClauses(atMost, null)).toEqual([
    {
      severity: "critical",
      text: "when a group's value is at most 3, resolving once it is back above 4",
    },
  ]);
});

test("an answer's rows become groups by their dimension columns, samples and value", () => {
  const rows = groupRows(
    {
      column_types: ["String", "UInt64", "Nullable(Float64)"],
      columns: ["tool", "samples", "value"],
      rows: [
        ["playwright", 30, 0.564],
        [null, 5, null],
      ],
      is_truncated: false,
      read: null,
    },
    ["tool"],
  );
  expect(rows).toEqual([
    { labels: ["playwright"], samples: 30, value: 0.564 },
    { labels: ["–"], samples: 5, value: null },
  ]);
  expect(
    groupRows(
      {
        column_types: ["String", "UInt64", "Float64"],
        columns: ["tool", "samples", "value"],
        rows: [["x", "30", 1]],
        is_truncated: false,
        read: null,
      },
      ["tool"],
    ),
  ).toBeNull();
});

test("a SQL answer's groups are its named columns, whatever order or type, and need no samples", () => {
  const answer = {
    column_types: ["Nullable(Float64)", "UInt8", "String"],
    columns: ["value", "hour", "tool"],
    rows: [
      [3, 14, "playwright"],
      [null, 15, "github"],
    ],
    is_truncated: false,
    read: null,
  };
  expect(groupRows(answer, ["tool", "hour"])).toEqual([
    { labels: ["playwright", "14"], samples: 0, value: 3 },
    { labels: ["github", "15"], samples: 0, value: null },
  ]);
  expect(missingColumn(answer, ["tool", "hour"], { minCount: 0 })).toBeUndefined();
  expect(missingColumn(answer, ["tool", "model"], { minCount: 0 })).toBe("model");
  expect(missingColumn(answer, ["tool"], { minCount: 5 })).toBe("samples");
});

test("a match monitor opens one alert per distinct key, or one for all rows when it isn't per group", () => {
  const result = {
    columns: ["session_id", "call_id", "tool"],
    column_types: ["String", "String", "String"],
    rows: [
      ["s1", "c1", "Bash"],
      ["s1", "c1", "Edit"],
      ["s1", "c2", "Bash"],
      ["s2", "c1", "Bash"],
    ],
    is_truncated: false,
    read: null,
  };
  const perKey = (keyColumns: string[]) => ({ keyColumns, isPerGroup: true });
  const inAll = (keyColumns: string[]) => ({ keyColumns, isPerGroup: false });
  expect(matchAlertCount(result, perKey(["session_id", "call_id"]))).toBe(3);
  expect(matchAlertCount(result, perKey(["session_id"]))).toBe(2);
  // No key is one key, and a monitor that isn't per group has one alert whatever its key.
  expect(matchAlertCount(result, perKey([]))).toBe(1);
  expect(matchAlertCount(result, inAll(["call_id"]))).toBe(1);
  expect(matchAlertCount({ ...result, rows: [] }, inAll(["call_id"]))).toBe(0);
  expect(matchAlertCount({ ...result, rows: [] }, perKey([]))).toBe(0);
});

test("a match condition says its severity and its key in words, or one alert for all rows", () => {
  const perKey = (keyColumns: string[]) => ({ keyColumns, isPerGroup: true });
  expect(matchSentence("critical", perKey(["session_id", "call_id"]))).toBe(
    "Every row opens a Critical alert, one per session_id and call_id.",
  );
  expect(matchSentence("warning", perKey(["session_id", "turn_id", "call_id"]))).toBe(
    "Every row opens a Warning alert, one per session_id, turn_id, and call_id.",
  );
  expect(matchSentence("critical", perKey([]))).toBe(
    "Every row opens a Critical alert, one for all rows.",
  );
  // A monitor that isn't per group opens one alert whatever its key.
  expect(
    matchSentence("critical", { keyColumns: ["session_id", "call_id"], isPerGroup: false }),
  ).toBe("Any row opens one Critical alert for all of them.");
  expect(matchSentence("warning", { keyColumns: [], isPerGroup: false })).toBe(
    "Any row opens one Warning alert for all of them.",
  );
});
