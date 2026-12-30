// @vitest-environment node
import type { MetricInfoOutput, MonitorOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { monitorFixture } from "#/lib/monitor-fixtures";
import {
  checkDraft,
  compileRequestOf,
  copyRequest,
  draftOf,
  draftUnit,
  EMPTY_SQL_QUERY,
  isSqlWritten,
  NEW_DRAFT,
  NEW_MATCH_DRAFT,
  parametersOf,
  parsedCondition,
  withCompiledSql,
  withDefaultKey,
  withMetric,
  withMetricRestored,
  withSql,
} from "./monitor-draft";
import type { MonitorDraft, SqlQueryDraft } from "./monitor-draft";

const FAILURE_RATE: MetricInfoOutput = {
  id: "tools.calls",
  description: "Tool calls",
  dimensions: [
    { name: "tool", description: "The tool", class: "meta", is_required: false },
    { name: "billing_kind", description: "How it bills", class: "meta", is_required: true },
  ],
  values: [
    { name: "calls", description: "Calls", unit: "count", is_additive: true, empty_bucket: "zero" },
    {
      name: "failure_rate",
      description: "Share that failed",
      unit: "ratio",
      is_additive: false,
      empty_bucket: "gap",
    },
  ],
};
const ONE_VALUE: MetricInfoOutput = {
  ...FAILURE_RATE,
  id: "tools.latency",
  values: [FAILURE_RATE.values[0] ?? never()],
};

function never(): never {
  throw new Error("a fixture is missing");
}

/** A threshold monitor over `tools.calls`' failure rate, critical at 5. */
const monitor: MonitorOutput = monitorFixture(
  "00000000-0000-4000-8000-000000000001",
  "Tool failing",
);

const filled: MonitorDraft = withMetric(
  { ...NEW_DRAFT, name: " Failing tools ", critical: { value: "50", resolveAt: "40" } },
  FAILURE_RATE,
);

/** `draft`'s query, which is SQL. */
function sqlOf(draft: MonitorDraft): SqlQueryDraft {
  if (draft.query.source !== "sql") throw new Error("the draft reads a metric");
  return draft.query;
}

/** `draft` with the metric value `valueName`. */
function readingValue(draft: MonitorDraft, valueName: string): MonitorDraft {
  if (draft.query.source !== "metric") throw new Error("the draft reads SQL");
  return { ...draft, query: { ...draft.query, valueName } };
}

/** `draft` with every parameter of its SQL given `value` and `default`. */
function withValues(draft: MonitorDraft, value: string, defaultValue: string): MonitorDraft {
  const query = sqlOf(draft);
  return {
    ...draft,
    query: {
      ...query,
      parameters: query.parameters.map((parameter) => ({
        ...parameter,
        value,
        default: defaultValue,
      })),
    },
  };
}

test("a monitor's levels read in the chart kit's unit, so a ratio of 0.45 is 45", () => {
  const draft = draftOf(
    {
      ...monitor,
      condition: {
        kind: "threshold",
        comparison: "at_least",
        min_count: 20,
        thresholds: {
          critical: { value: 0.5, resolve_at: 0.4 },
          warning: { value: 0.25, resolve_at: null },
        },
      },
    },
    [FAILURE_RATE],
  );
  expect(draft).toMatchObject({
    critical: { value: "50", resolveAt: "40" },
    warning: { value: "25", resolveAt: "" },
    minCount: "20",
    groupBy: ["tool"],
  });
});

test("a SQL threshold monitor has a form in its raw numbers", () => {
  const parameters = [{ name: "repeats", type: "UInt32", value: "5", default: "3" }];
  const sqlMonitor: MonitorOutput = {
    ...monitor,
    query: { source: "sql", sql: "SELECT {repeats:UInt32}", parameters },
  };
  const draft = draftOf(sqlMonitor, [FAILURE_RATE]);
  expect(draft).toMatchObject({
    query: { source: "sql", sql: "SELECT {repeats:UInt32}", parameters, compiled: null },
    critical: { value: "5", resolveAt: "" },
  });
  expect(draftUnit(draft, [FAILURE_RATE])).toBeNull();
  const { id: _id, origin: _origin, ...saved } = sqlMonitor;
  expect(checkDraft(draft, [FAILURE_RATE])).toEqual({ outcome: "valid", request: saved });
});

/** A built-in match monitor, as scry seeds "Agent looping": SQL with a parameter, keyed by four columns. */
const looping: MonitorOutput = {
  ...monitor,
  name: "Agent looping",
  condition: { kind: "match", severity: "warning" },
  query: {
    source: "sql",
    sql: "SELECT session_id, turn_id, tool, arguments_digest FROM tool_calls HAVING failed_calls >= {failed_calls_min:UInt32}",
    parameters: [{ name: "failed_calls_min", type: "UInt32", value: "3", default: "3" }],
  },
  group_by: ["session_id", "turn_id", "tool", "arguments_digest"],
};

test("a match monitor is a draft with its severity and key, and saves as it was", () => {
  const draft = draftOf(looping, []);
  expect(draft).toMatchObject({
    kind: "match",
    matchSeverity: "warning",
    groupBy: ["session_id", "turn_id", "tool", "arguments_digest"],
    query: { source: "sql", parameters: [{ name: "failed_calls_min", value: "3" }] },
  });
  const { id: _id, origin: _origin, ...saved } = looping;
  expect(checkDraft(draft, [])).toEqual({ outcome: "valid", request: saved });
});

test("a match monitor that isn't per group saves as it was, whatever its key", () => {
  const inAll: MonitorOutput = { ...looping, is_per_group: false };
  const { id: _id, origin: _origin, ...saved } = inAll;
  expect(draftOf(inAll, [])).toMatchObject({ kind: "match", isPerGroup: false });
  expect(checkDraft(draftOf(inAll, []), [])).toEqual({ outcome: "valid", request: saved });
});

test("a save carries only the current kind's condition, whichever kind the draft has switched from", () => {
  const threshold = withSql(filled, "SELECT 1 AS value");
  const matching: MonitorDraft = { ...threshold, kind: "match", matchSeverity: "warning" };
  const request = (draft: MonitorDraft) => {
    const checked = checkDraft(draft, []);
    if (checked.outcome !== "valid") throw new Error("the draft is valid");
    return checked.request;
  };
  expect(request(matching).condition).toEqual({ kind: "match", severity: "warning" });

  // Back to threshold, the levels the person typed are the ones saved.
  expect(request({ ...matching, kind: "threshold" }).condition).toEqual({
    kind: "threshold",
    comparison: "at_least",
    min_count: 0,
    thresholds: { critical: { value: 50, resolve_at: 40 }, warning: null },
  });
});

test("a new match monitor needs no threshold, saves critical alerts per key, and starts with no SQL", () => {
  expect(NEW_MATCH_DRAFT).toMatchObject({
    kind: "match",
    matchSeverity: "critical",
    isPerGroup: true,
    query: EMPTY_SQL_QUERY,
  });
  // The level it never fills in isn't checked.
  expect(checkDraft(withSql({ ...NEW_MATCH_DRAFT, name: "Slow calls" }, ""), [])).toMatchObject({
    outcome: "invalid",
    errors: new Map([["query/sql", "Enter the SQL"]]),
  });
  expect(
    checkDraft(
      withSql({ ...NEW_MATCH_DRAFT, name: "Slow calls" }, "SELECT call_id FROM tool_calls"),
      [],
    ),
  ).toMatchObject({
    outcome: "valid",
    request: {
      condition: { kind: "match", severity: "critical" },
      group_by: [],
      is_per_group: true,
    },
  });
});

test("the default key is the session, turn and call ids the columns have, and never replaces a key", () => {
  expect(withDefaultKey(NEW_MATCH_DRAFT, ["tool", "call_id", "session_id"]).groupBy).toEqual([
    "session_id",
    "call_id",
  ]);
  expect(withDefaultKey(NEW_MATCH_DRAFT, ["tool"]).groupBy).toEqual([]);
  const chosen = { ...NEW_MATCH_DRAFT, groupBy: ["tool"] };
  expect(withDefaultKey(chosen, ["session_id"])).toBe(chosen);
});

test("a SQL monitor's SQL is required, and a parameter with no default takes its value as one", () => {
  const draft = withSql(filled, "SELECT {n:UInt8} AS value");
  const typed = withValues(draft, "7", "");
  expect(checkDraft(typed, [])).toMatchObject({
    outcome: "valid",
    request: {
      query: {
        source: "sql",
        sql: "SELECT {n:UInt8} AS value",
        parameters: [{ name: "n", type: "UInt8", value: "7", default: "7" }],
      },
    },
  });
  const empty = checkDraft(withSql(typed, " "), []);
  expect(empty).toEqual({
    outcome: "invalid",
    errors: new Map([["query/sql", "Enter the SQL"]]),
  });
});

test("the SQL's placeholders are its parameters, each kept with its value while it stays", () => {
  const first = withSql(NEW_DRAFT, "SELECT {repeats:UInt32}, {tool: String } FROM t");
  expect(sqlOf(first).parameters).toEqual([
    { name: "repeats", type: "UInt32", value: "", default: "" },
    { name: "tool", type: "String", value: "", default: "" },
  ]);
  const typed = withValues(first, "5", "3");
  // One reads a placeholder once, in the order it first appears; another drops one; a new one is
  // blank; a placeholder in a string or a comment is none, as ClickHouse substitutes none there.
  const sql = [
    "SELECT {tool:String}, {tool:String}, '{in_string:UInt8}', \"{in_name:UInt8}\",",
    "{extra:Array(String)}, {repeats:UInt64}",
    "-- {in_comment:UInt8}",
    "/* {in_block:UInt8} */",
  ].join("\n");
  expect(sqlOf(withSql(typed, sql)).parameters).toEqual([
    { name: "tool", type: "String", value: "5", default: "3" },
    { name: "extra", type: "Array(String)", value: "", default: "" },
    { name: "repeats", type: "UInt64", value: "5", default: "3" },
  ]);
});

test("a placeholder broken for a keystroke gets its value and default back when it is whole", () => {
  const typed = withValues(withSql(NEW_DRAFT, "SELECT {a:String}, {b:UInt8}"), "x", "y");
  // Without its `}` the first placeholder swallows the second's brace, so the second is gone.
  const broken = withSql(typed, "SELECT {a:String, {b:UInt8}");
  expect(sqlOf(broken).parameters.map(({ name }) => name)).toEqual(["a"]);
  const whole = withSql(broken, "SELECT {a:String}, {b:UInt8}");
  expect(sqlOf(whole).parameters).toEqual([
    { name: "a", type: "String", value: "x", default: "y" },
    { name: "b", type: "UInt8", value: "x", default: "y" },
  ]);
  // A parameter nobody gave a value is nothing to remember.
  const blank = withSql(withSql(NEW_DRAFT, "SELECT {a:String}"), "SELECT 1");
  expect(sqlOf(blank).spare).toEqual([]);
});

test("the SQL as last run reads the draft's parameters by the names it has, or waits", () => {
  const typed = withValues(withSql(NEW_DRAFT, "SELECT {a:String}, {b:UInt8}"), "7", "7");
  const { parameters } = sqlOf(typed);
  // The draft's types follow its typed SQL; the run's SQL says its own.
  expect(parametersOf("SELECT {b:UInt64}", parameters)).toEqual([
    { name: "b", type: "UInt64", value: "7", default: "7" },
  ]);
  expect(parametersOf("SELECT 1", parameters)).toEqual([]);
  expect(parametersOf("SELECT {a:String}, {gone:UInt8}", parameters)).toBeNull();
});

test("switching to SQL keeps the metric's numbers raw, and back reads them in its unit again", () => {
  const metricDraft = readingValue(filled, "failure_rate");
  const compiled = {
    sql: "SELECT 1 AS value",
    parameters: [{ name: "filter_0", type: "String", value: "Bash", default: "Bash" }],
  };
  const sqlDraft = withCompiledSql(metricDraft, compiled, [FAILURE_RATE]);
  expect(sqlDraft).toMatchObject({
    // The metric query stays, for the way back, with the SQL it compiled to.
    query: {
      source: "sql",
      sql: "SELECT 1 AS value",
      parameters: compiled.parameters,
      compiled: {
        metric: { metricId: "tools.calls", valueName: "failure_rate", filters: [] },
        sql: "SELECT 1 AS value",
        parameters: compiled.parameters,
      },
    },
    critical: { value: "0.5", resolveAt: "0.4" },
  });
  expect(draftUnit(sqlDraft, [FAILURE_RATE])).toBeNull();
  const back = withMetricRestored({ ...sqlDraft, groupBy: ["billing_kind", "gone"] }, [
    FAILURE_RATE,
  ]);
  expect(back).toMatchObject({
    query: { source: "metric", metricId: "tools.calls", valueName: "failure_rate" },
    groupBy: ["billing_kind"],
    critical: { value: "50", resolveAt: "40" },
  });
  // A monitor that began as SQL has no metric to go back to, and so no groups of one.
  const written = withSql(NEW_DRAFT, "SELECT 1 AS value");
  expect(withMetricRestored({ ...written, groupBy: ["tool"] }, [FAILURE_RATE]).groupBy).toEqual([]);
});

test("back to the metric groups by the dimensions it requires, whatever the SQL's groups were", () => {
  const sqlDraft = withCompiledSql(
    readingValue(filled, "failure_rate"),
    { sql: "SELECT 1 AS value", parameters: [] },
    [FAILURE_RATE],
  );
  // A person cleared the SQL's Group by, which the metric can't be grouped without.
  const back = withMetricRestored({ ...sqlDraft, groupBy: [] }, [FAILURE_RATE]);
  expect(back.groupBy).toEqual(["billing_kind"]);
  expect(withMetricRestored({ ...sqlDraft, groupBy: ["tool"] }, [FAILURE_RATE]).groupBy).toEqual([
    "tool",
    "billing_kind",
  ]);
});

test("going back to the metric drops SQL only when a person wrote it", () => {
  const sqlDraft = withCompiledSql(filled, { sql: "SELECT 1 AS value", parameters: [] }, [
    FAILURE_RATE,
  ]);
  expect(isSqlWritten(sqlOf(sqlDraft))).toBe(false);
  expect(isSqlWritten(sqlOf(withSql(sqlDraft, "SELECT 2 AS value")))).toBe(true);
  // Compiled SQL a person emptied has nothing to lose; SQL with no metric behind it is written.
  expect(isSqlWritten(sqlOf(withSql(sqlDraft, "  ")))).toBe(false);
  expect(isSqlWritten(sqlOf(withSql(NEW_DRAFT, "SELECT 1")))).toBe(true);
});

test("going back to the metric also drops a parameter value a person changed", () => {
  const parameter = { name: "filter_0", type: "String", value: "crash", default: "crash" };
  const sqlDraft = withCompiledSql(
    filled,
    { sql: "SELECT 1 AS value WHERE x IN ({filter_0:String})", parameters: [parameter] },
    [FAILURE_RATE],
  );
  const query = sqlOf(sqlDraft);
  expect(isSqlWritten(query)).toBe(false);
  expect(isSqlWritten({ ...query, parameters: [{ ...parameter, value: "oom" }] })).toBe(true);
  expect(isSqlWritten({ ...query, parameters: [{ ...parameter, default: "oom" }] })).toBe(true);
  expect(isSqlWritten({ ...query, parameters: [] })).toBe(true);
});

test("the compile request is the metric query the draft reads or came from, and the groups", () => {
  const request = {
    query: { source: "metric", metric_id: "tools.calls", value_name: "calls", filters: [] },
    group_by: ["billing_kind"],
  };
  expect(compileRequestOf(filled)).toEqual(request);
  const sqlDraft = withCompiledSql(filled, { sql: "SELECT 1 AS value", parameters: [] }, [
    FAILURE_RATE,
  ]);
  expect(compileRequestOf(sqlDraft)).toEqual(request);
  // Nothing is picked, or the SQL was written: there is no metric to compile.
  expect(compileRequestOf(NEW_DRAFT)).toBeNull();
  expect(compileRequestOf(withSql(NEW_DRAFT, "SELECT 1"))).toBeNull();
});

test("picking a metric takes its first value when it has several, and groups by what it requires", () => {
  expect(withMetric(NEW_DRAFT, FAILURE_RATE)).toMatchObject({
    query: { source: "metric", metricId: "tools.calls", valueName: "calls" },
    groupBy: ["billing_kind"],
  });
  expect(withMetric(NEW_DRAFT, ONE_VALUE).query).toMatchObject({ valueName: null });
});

test("the request holds the form's numbers in the metric's own unit", () => {
  const draft = {
    ...readingValue(filled, "failure_rate"),
    warning: { value: "25", resolveAt: "" },
  };
  expect(draftUnit(draft, [FAILURE_RATE])).toBe("ratio");
  const result = checkDraft(draft, [FAILURE_RATE]);
  expect(result).toMatchObject({
    outcome: "valid",
    request: {
      name: "Failing tools",
      condition: {
        kind: "threshold",
        comparison: "at_least",
        min_count: 0,
        thresholds: {
          critical: { value: 0.5, resolve_at: 0.4 },
          warning: { value: 0.25, resolve_at: null },
        },
      },
      query: {
        source: "metric",
        metric_id: "tools.calls",
        value_name: "failure_rate",
        filters: [],
      },
      group_by: ["billing_kind"],
      range_seconds: 3600,
      every_seconds: 60,
      delay_seconds: 60,
      trigger_after_runs: 1,
      trigger_from_runs: 1,
      on_no_data: "resolve",
      is_per_group: true,
      description: "",
      setting_key: null,
      disabled_until: null,
      is_enabled: true,
    },
  });
});

test("a monitor read as a draft and saved again is the monitor it was", () => {
  const draft = draftOf(monitor, [FAILURE_RATE]);
  const result = checkDraft(draft, [FAILURE_RATE]);
  const { id: _id, origin: _origin, ...saved } = monitor;
  expect(result).toEqual({ outcome: "valid", request: saved });
});

test("a setup monitor keeps its setting only while it is in the Setup category", () => {
  const draft = draftOf({ ...monitor, category: "setup", setting_key: "OTEL_LOG_TOOL_DETAILS" }, [
    FAILURE_RATE,
  ]);
  expect(checkDraft(draft, [FAILURE_RATE])).toMatchObject({
    request: { category: "setup", setting_key: "OTEL_LOG_TOOL_DETAILS" },
  });
  expect(checkDraft({ ...draft, category: "behaviour" }, [FAILURE_RATE])).toMatchObject({
    request: { category: "behaviour", setting_key: null },
  });
});

test("a draft's request leaves the switch and the snooze to the monitor, which a save reads fresh", () => {
  const draft = draftOf({ ...monitor, is_enabled: false, disabled_until: "2999-01-01T00:00:00Z" }, [
    FAILURE_RATE,
  ]);
  expect(checkDraft(draft, [FAILURE_RATE])).toMatchObject({
    request: { is_enabled: true, disabled_until: null },
  });
});

// A level's text is the number the input shows, which saving must read back as the same threshold.
test.each<[number, MetricInfoOutput["values"][number]["unit"], string]>([
  [1_099_511_627_776, "bytes", "1024"],
  [5_000_000_000_001, "count", "5000000000001"],
  [1_099_511_627_781, "bytes", "1024.0000000046566"],
  [1000, "bytes", "0.0000009313225746154785"],
  [5000, "bytes", "0.000004656612873077393"],
  [100, "nano_usd", "0.0000001"],
  [1234.5678, "nano_usd", "0.0000012345678"],
  [0.45, "ratio", "45"],
])(
  "a level of %s as %s reads %s in its input and saves as the same number",
  (level, unit, text) => {
    const metric: MetricInfoOutput = {
      ...ONE_VALUE,
      values: [{ ...(FAILURE_RATE.values[0] ?? never()), unit }],
    };
    const draft = draftOf(
      {
        ...monitor,
        query: { source: "metric", metric_id: metric.id, value_name: null, filters: [] },
        condition: {
          kind: "threshold",
          comparison: "at_least",
          min_count: 0,
          thresholds: { critical: { value: level, resolve_at: null }, warning: null },
        },
      },
      [metric],
    );
    expect(draft.critical).toEqual({ value: text, resolveAt: "" });
    expect(checkDraft(draft, [metric])).toMatchObject({
      outcome: "valid",
      request: { condition: { thresholds: { critical: { value: level } } } },
    });
  },
);

test("picking another metric keeps the filters on dimensions it has and drops the rest", () => {
  const draft: MonitorDraft = {
    ...filled,
    query: {
      source: "metric",
      metricId: "tools.calls",
      valueName: null,
      filters: [
        { dimension: "tool", value: "Bash" },
        { dimension: "model", value: "opus" },
      ],
    },
  };
  expect(withMetric(draft, FAILURE_RATE).query).toMatchObject({
    filters: [{ dimension: "tool", value: "Bash" }],
  });
});

test("text that isn't a number, or no name, metric or level, is refused at its field", () => {
  const result = checkDraft(
    {
      ...NEW_DRAFT,
      critical: { value: "5o", resolveAt: "x" },
      warning: { value: "", resolveAt: "" },
      minCount: "1.5",
      delaySeconds: "-1",
    },
    [],
  );
  expect(result.outcome).toBe("invalid");
  if (result.outcome !== "invalid") return;
  expect(new Set(result.errors.keys())).toEqual(
    new Set([
      "condition/min_count",
      "condition/thresholds/critical/resolve_at",
      "condition/thresholds/critical/value",
      "condition/thresholds/warning/value",
      "delay_seconds",
      "name",
      "query/metric_id",
    ]),
  );
  const noLevel = checkDraft({ ...filled, critical: null }, [FAILURE_RATE]);
  expect(noLevel).toEqual({
    outcome: "invalid",
    errors: new Map([["form", "Set a critical or a warning level"]]),
  });
});

test("the preview leaves out a level whose text isn't a number yet", () => {
  const draft = {
    ...filled,
    critical: { value: "5.", resolveAt: "" },
    warning: { value: "25", resolveAt: "" },
  };
  expect(parsedCondition(draft, "ratio")).toEqual({
    comparison: "at_least",
    critical: null,
    warning: { value: 0.25, resolveAt: null },
    minCount: 0,
  });
});

test("a copy takes the request's fields, off and unsnoozed, under a name no monitor has", () => {
  const checked = checkDraft({ ...filled, name: "Tool failing" }, [FAILURE_RATE]);
  if (checked.outcome !== "valid") throw new Error("the fixture's draft is valid");
  const request = { ...checked.request, disabled_until: "2999-01-01T00:00:00Z" };
  const taken = new Set(["Tool failing", "Tool failing copy"]);
  expect(copyRequest(request, taken)).toEqual({
    ...checked.request,
    name: "Tool failing copy 2",
    is_enabled: false,
  });
  expect(request.disabled_until).toBe("2999-01-01T00:00:00Z");
  expect(copyRequest(checked.request, new Set(["Tool failing"])).name).toBe("Tool failing copy");
});
