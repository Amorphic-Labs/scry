// @vitest-environment node
import {
  ActivityBuckets,
  ActivityRepositories,
  ActivitySessions,
  AlertList,
  CallRequestPage,
  ChangeMarkerList,
  CostliestSessions,
  ErrorGroupList,
  ExtraUsage,
  HarnessList,
  HistoryImport,
  Health,
  Inbox,
  InboxMuteList,
  LinkHealth,
  MessagePage,
  MetricList,
  MetricResponse,
  ModelAliasPage,
  MonitorActivityList,
  MonitorBacktest,
  MonitorChangeList,
  MonitorList,
  MonitorMatchHistory,
  MonitorRunList,
  Notifications,
  PeopleList,
  Person,
  PipelineLag,
  PricePage,
  Problem,
  Purge,
  PurgePage,
  QueryResult,
  ReplayPage,
  RouteHint,
  SearchPage,
  SessionDetail,
  SessionPage,
  SessionStateTable,
  SessionTurnCosts,
  SharedAccounts,
  SqlSchema,
  StatusLine,
  TimelinePage,
  ToolContent,
  UncountedList,
  UsageFigures,
  UsageTotal,
  WorkCosts,
} from "@scry/api/model";
import type { CostByBillingKindOutput } from "@scry/api/model";
import { describe, expect, it } from "vite-plus/test";
import type { ZodType } from "zod";
import { timeSplit, stepsSpan } from "#/routes/sessions/$sessionId/-components/session-steps";
import { answer, initialEdits } from "./api.ts";
import { DATASETS } from "./datasets.ts";
import type { MockDataset } from "./datasets.ts";
import { METRIC_LIST } from "./metrics.ts";
import { timelineSteps, turnCosts } from "./session-content.ts";
import { buildWorld, sumCosts, sumOf } from "./world.ts";
import type { World } from "./world.ts";

const NOW_MS = Date.parse("2026-11-12T09:30:00Z");
const DAY_MS = 86_400_000;

const MOCK_DATASETS = DATASETS.flatMap(({ name }) => (name === "live" ? [] : [name]));

const worlds = new Map<MockDataset, World>(
  MOCK_DATASETS.map((dataset) => [dataset, buildWorld(dataset, NOW_MS)]),
);

function worldOf(dataset: MockDataset): World {
  const world = worlds.get(dataset);
  if (world === undefined) throw new Error(`no world for ${dataset}`);
  return world;
}

function read(world: World, path: string, init: { method?: string; body?: unknown } = {}) {
  const url = new URL(path, "http://dev.invalid");
  return answer(world, initialEdits(world), init.method ?? "GET", url, init.body ?? null);
}

/** Every read the app makes, with the schema its generated client parses the answer with. */
function reads(world: World): Array<readonly [path: string, schema: ZodType]> {
  const week = `from=${new Date(NOW_MS - 7 * DAY_MS).toISOString()}&to=${new Date(NOW_MS).toISOString()}`;
  const roots = [...world.sessions.values()].filter(
    (record) => record.summary.parent_session_id === null,
  );
  const root = roots.find((record) => record.childIds.length > 0) ?? roots.at(-1);
  if (root === undefined) throw new Error(`${world.dataset} has no sessions`);
  const sessionPath = `/api/v0/sessions/${root.summary.id}`;
  const timeline = read(world, `${sessionPath}/timeline?limit=1000`);
  const toolCallId = TimelinePage.parse(timeline.body).items.find(
    (step) => step.detail.kind === "tool_call",
  )?.id;
  const llmCallId = TimelinePage.parse(timeline.body).items.find(
    (step) => step.detail.kind === "llm_call",
  )?.id;
  const monitor = world.monitors[0];
  const builtinMatch = world.monitors.find(
    (candidate) => candidate.origin.kind === "builtin" && candidate.condition.kind === "match",
  );
  const person = world.people[0];
  const purges = PurgePage.parse(read(world, "/api/v0/purges").body).items;
  const metricReads = METRIC_LIST.metrics.flatMap((metric) => {
    const grouped = metric.dimensions
      .slice(0, 2)
      .map((dimension) => `group_by=${dimension.name}`)
      .join("&");
    return [
      [`/api/v0/metrics/${metric.id}?${week}`, MetricResponse] as const,
      [
        `/api/v0/metrics/${metric.id}?${week}&bucket=4h&time_zone=America/Los_Angeles&${grouped}`,
        MetricResponse,
      ] as const,
    ];
  });
  return [
    ["/api/v0/health", Health],
    ["/api/v0/sessions/states", SessionStateTable],
    [`/api/v0/status-line?from=${new Date(NOW_MS - DAY_MS).toISOString()}`, StatusLine],
    ["/api/v0/metrics", MetricList],
    ...metricReads,
    ["/api/v0/schema", SqlSchema],
    [`/api/v0/activity/buckets?${week}&bucket_seconds=3600`, ActivityBuckets],
    [`/api/v0/activity/repositories?${week}`, ActivityRepositories],
    [`/api/v0/activity/sessions?${week}&pixels=80`, ActivitySessions],
    [`/api/v0/activity/sessions?session_id=${root.summary.id}&pixels=3`, ActivitySessions],
    [
      `/api/v0/sessions?${week}&sort=started&direction=desc&running_first=true&origin=all`,
      SessionPage,
    ],
    [`/api/v0/sessions?${week}&sort=cost&direction=desc&origin=person&limit=10`, SessionPage],
    [sessionPath, SessionDetail],
    [`${sessionPath}/timeline?limit=1000`, TimelinePage],
    [`${sessionPath}/messages?limit=1000`, MessagePage],
    [`${sessionPath}/turn-costs`, SessionTurnCosts],
    ...(toolCallId === undefined
      ? []
      : [[`${sessionPath}/tools/${toolCallId}/content`, ToolContent] as const]),
    ...(llmCallId === undefined
      ? []
      : [
          [`${sessionPath}/llm-calls/${llmCallId}/request?limit=1`, CallRequestPage] as const,
          [
            `${sessionPath}/llm-calls/${llmCallId}/request?start=1&limit=1`,
            CallRequestPage,
          ] as const,
        ]),
    [`/api/v0/search?q=fix&${week}`, SearchPage],
    [`/api/v0/usage/total?${week}&time_zone=UTC&filter=harness:codex`, UsageTotal],
    [
      `/api/v0/usage/figures?${week}&bucket=4h&time_zone=UTC&compared_from=2026-10-29T09:30:00Z&compared_to=2026-11-05T09:30:00Z`,
      UsageFigures,
    ],
    [`/api/v0/usage/sessions?${week}&limit=5&rank_by=spent&tree=true`, CostliestSessions],
    [`/api/v0/tools/error-groups?${week}&actionable=true`, ErrorGroupList],
    [`/api/v0/changes?${week}`, ChangeMarkerList],
    [`/api/v0/uncounted?${week}`, UncountedList],
    ["/api/v0/alerts", AlertList],
    [`/api/v0/attention/inbox?${week}`, Inbox],
    ["/api/v0/attention/mutes", InboxMuteList],
    ["/api/v0/notifications", Notifications],
    ["/api/v0/monitors", MonitorList],
    ["/api/v0/monitors/activity", MonitorActivityList],
    ...(monitor === undefined
      ? []
      : [
          [`/api/v0/monitors/${monitor.id}/runs?limit=1000`, MonitorRunList] as const,
          [`/api/v0/monitors/${monitor.id}/changes`, MonitorChangeList] as const,
          [`/api/v0/monitors/${monitor.id}/matches?limit=20`, MonitorMatchHistory] as const,
        ]),
    ...(builtinMatch === undefined
      ? []
      : [[`/api/v0/monitors/${builtinMatch.id}/matches?limit=20`, MonitorMatchHistory] as const]),
    ["/api/v0/people", PeopleList],
    ...(person === undefined ? [] : [[`/api/v0/people/${person.id}`, Person] as const]),
    ["/api/v0/harnesses", HarnessList],
    ["/api/v0/pipeline/lag", PipelineLag],
    ["/api/v0/pipeline/links", LinkHealth],
    ["/api/v0/pipeline/history-import", HistoryImport],
    ["/api/v0/pipeline/replays?limit=20", ReplayPage],
    ["/api/v0/purges", PurgePage],
    ...purges.map((purge) => [`/api/v0/purges/${purge.id}`, Purge] as const),
    ["/api/v0/prices", PricePage],
    ["/api/v0/model-aliases", ModelAliasPage],
    ["/api/v0/shared-accounts", SharedAccounts],
    ["/api/v0/quota/extra-usage", ExtraUsage],
    ["/api/v0/quota/route-hint", RouteHint],
    ...(["repository", "branch", "pull_request"] as const).map(
      (grouping) =>
        [`/api/v0/usage/work?${week}&group_by=${grouping}&limit=100`, WorkCosts] as const,
    ),
  ];
}

it("a week with slow reads doesn't hold back an open page's heartbeat", () => {
  const rough = worldOf("rough");
  const delays = ["people", "prices", "monitors", "model-aliases", "shared-accounts"].map(
    (path) => read(rough, `/api/v0/${path}`).delayMs,
  );
  expect(Math.max(...delays)).toBeGreaterThan(0);
  expect(read(rough, "/api/v0/notifications/page", { method: "PUT" })).toEqual({
    status: 204,
    body: null,
    delayMs: 0,
  });
});

it("the inbox and alerts share four live waits until the reader opens one", () => {
  const world = worldOf("typical");
  const edits = initialEdits(world);
  const request = (path: string, method = "GET") =>
    answer(world, edits, method, new URL(path, "http://dev.invalid"), null);
  const waits = () => AlertList.parse(request("/api/v0/alerts").body).waits ?? [];
  const items = () =>
    Inbox.parse(request("/api/v0/attention/inbox").body).items.filter(
      (item) => item.detail.kind === "wait",
    );
  expect(waits().map((wait) => wait.wait_kind)).toEqual([
    "permission",
    "user_input",
    "hit_limit",
    "went_on",
  ]);
  expect(items().map((item) => item.session?.id)).toEqual(waits().map((wait) => wait.session_id));
  const first = waits()[0];
  if (!first) throw new Error("missing approval");
  expect(request(`/api/v0/sessions/${first.session_id}/looked`, "POST").status).toBe(204);
  expect(waits()).toHaveLength(3);
  expect(items()).toHaveLength(3);
  const wentOn = waits().find((wait) => wait.wait_kind === "went_on");
  if (!wentOn) throw new Error("missing closed question");
  const states = () => SessionStateTable.parse(request("/api/v0/sessions/states").body).sessions;
  expect(states()[wentOn.session_id]?.state.kind).toBe("went_on");
  expect(request(`/api/v0/sessions/${wentOn.session_id}/looked`, "POST").status).toBe(204);
  expect(states()[wentOn.session_id]?.state.kind).not.toBe("went_on");
  expect(items()).toHaveLength(2);
});

describe.each(MOCK_DATASETS)("the %s data set", (dataset) => {
  const world = worldOf(dataset);

  // Each path scans a synthetic week. Give each read its own result and deadline.
  for (const [path, schema] of reads(world)) {
    it(`answers every read with a body its generated schema parses, or with a problem where it fails on purpose: ${path}`, () => {
      const { status, body } = read(world, path);
      const isFailing = world.profile.failingReads.includes(
        new URL(path, "http://dev.invalid").pathname,
      );
      if (isFailing) {
        expect(status, path).toBe(503);
        expect(Problem.safeParse(body).success, path).toBe(true);
        return;
      }
      expect(status, path).toBe(200);
      const parsed = schema.safeParse(body);
      expect(parsed.error, path).toBeUndefined();
    }, 20_000);
  }

  it("refuses invalid activity selections", () => {
    for (const query of [
      "session_id=bad&pixels=1",
      "pixels=1&pixels=2",
      "pixels=1e2",
      "pixels=1&harness=unknown",
    ]) {
      const range = "from=2026-11-01T00:00:00Z&to=2026-11-12T00:00:00Z";
      expect(read(world, `/api/v0/activity/sessions?${range}&${query}`).status).toBe(400);
    }
  });

  it("uses the timeline's model and permission intervals for activity", () => {
    for (const record of [...world.sessions.values()].slice(0, 10)) {
      const steps = timelineSteps(world, record);
      const path = `/api/v0/activity/sessions?session_id=${record.summary.id}&pixels=10`;
      const { items } = ActivitySessions.parse(read(world, path).body);
      const modelMs = sumOf(steps, (step) =>
        step.detail.kind === "llm_call" && step.end !== null && step.status !== "error"
          ? Date.parse(step.end) - Date.parse(step.start)
          : 0,
      );
      const span = stepsSpan(steps, record.summary.is_running ? world.nowMs : null);
      if (span === null) throw new Error("no steps");
      const stats = timeSplit(steps, span, record.summary.is_running ? world.nowMs : null);
      expect(items[0]?.seconds.waiting).toBeCloseTo(stats.waiting / 1000);
      expect(items[0]?.seconds.model).toBeCloseTo(modelMs / 1000);
    }
  });

  it("keeps the full session time when the activity strip is one pixel wide", () => {
    for (const record of [...world.sessions.values()].slice(0, 10)) {
      const path = `/api/v0/activity/sessions?session_id=${record.summary.id}&pixels=1`;
      const { items } = ActivitySessions.parse(read(world, path).body);
      const row = items[0];
      if (row === undefined) throw new Error("missing session");
      expect(row.segments).toHaveLength(1);
      expect(row.segments[0]?.start_ms).toBe(Math.floor(record.startMs));
      expect(row.segments[0]?.end_ms).toBe(Math.floor(record.endMs));
      expect(sumOf(Object.values(row.seconds), (seconds) => seconds)).toBeCloseTo(
        (Math.floor(record.endMs) - Math.floor(record.startMs)) / 1000,
      );
    }
  });

  it("answers a query with a grid the client parses, or a rough week's SQL error", () => {
    const statements = [
      "SELECT 1",
      "SELECT session_id FROM sessions",
      "SELECT count() FROM tool_calls",
    ];
    const outcomes = statements.map((sql) =>
      read(world, "/api/v0/query", {
        method: "POST",
        body: {
          query: { source: "sql", sql, parameters: [] },
          range_start: "2026-11-11T00:00:00Z",
          range_end: "2026-11-12T00:00:00Z",
        },
      }),
    );
    for (const outcome of outcomes) {
      const schema = outcome.status === 200 ? QueryResult : Problem;
      expect(schema.safeParse(outcome.body).success).toBe(true);
    }
    expect(outcomes.some((outcome) => outcome.status === 200)).toBe(true);
  });

  it("ranks the costliest sessions by every billing kind added, unless a basis is named", () => {
    const allTime = `from=${new Date(NOW_MS - 40 * DAY_MS).toISOString()}&to=${new Date(NOW_MS + DAY_MS).toISOString()}`;
    for (const rankBy of ["", "&rank_by=total"]) {
      const ranking = CostliestSessions.parse(
        read(world, `/api/v0/usage/sessions?${allTime}&limit=100${rankBy}`).body,
      );
      const totals = ranking.items.map(
        ({ cost_estimated_nano_usd: cost }) =>
          cost.included + cost.overflow + cost.metered + cost.unknown,
      );
      expect(totals.length).toBeGreaterThan(1);
      expect(totals).toEqual(totals.toSorted((a, b) => b - a));
    }
  });

  it("sorts the session list's Cost by the named basis's billing kinds, the total when absent", () => {
    const allTime = `from=${new Date(NOW_MS - 40 * DAY_MS).toISOString()}&to=${new Date(NOW_MS + DAY_MS).toISOString()}`;
    const bases = {
      "": (cost: CostByBillingKindOutput) =>
        cost.included + cost.overflow + cost.metered + cost.unknown,
      "&basis=spent": (cost: CostByBillingKindOutput) => cost.overflow + cost.metered,
      "&basis=plan_value": (cost: CostByBillingKindOutput) => cost.included,
    };
    const orders = Object.entries(bases).map(([basis, amount]) => {
      const page = SessionPage.parse(
        read(world, `/api/v0/sessions?${allTime}&sort=cost&direction=desc&limit=100${basis}`).body,
      );
      const amounts = page.items.map((item) => amount(item.tree.cost_estimated_nano_usd));
      expect(amounts.length).toBeGreaterThan(1);
      expect(amounts).toEqual(amounts.toSorted((a, b) => b - a));
      return page.items.map((item) => item.session.id).join();
    });
    // Money spent orders the sessions apart from the total in every data set, so the sort reads
    // the basis rather than the total; each basis's own order is checked above.
    expect(orders[1]).not.toBe(orders[0]);
  });

  it("costs a session the same in the costliest ranking as on its own page", () => {
    const allTime = `from=${new Date(NOW_MS - 40 * DAY_MS).toISOString()}&to=${new Date(NOW_MS + DAY_MS).toISOString()}`;
    const ranking = CostliestSessions.parse(
      read(world, `/api/v0/usage/sessions?${allTime}&limit=100&rank_by=spent&tree=true`).body,
    );
    expect(ranking.items.length).toBeGreaterThan(0);
    for (const item of ranking.items) {
      const detail = SessionDetail.parse(read(world, `/api/v0/sessions/${item.session_id}`).body);
      expect(item.cost_estimated_nano_usd).toEqual(detail.tree.cost_estimated_nano_usd);
      expect(item.tree?.own_cost_estimated_nano_usd).toEqual(
        detail.session.cost_estimated_nano_usd,
      );
    }
  });

  it("includes unlisted costs once in the same total as the turns", () => {
    const compacted = [...world.sessions.values()].filter(
      ({ summary }) => summary.harness === "claude-code" && summary.compaction_count > 0,
    );
    let hasUnlisted = false;
    for (const record of compacted.slice(-50)) {
      const { items } = turnCosts(world, record);
      hasUnlisted ||= items.some(
        ({ allocation }) => allocation.kind === "unattributed" && allocation.reason === "unlisted",
      );
      expect(sumCosts(items.map((item) => item.cost_estimated_nano_usd))).toEqual(
        record.tree.cost_estimated_nano_usd,
      );
    }
    if (dataset === "typical") expect(hasUnlisted).toBe(true);
  });

  it("adds a session's model calls up to its own page's figures", () => {
    for (const record of [...world.sessions.values()].slice(0, 20)) {
      const { summary } = record;
      const calls = timelineSteps(world, record).flatMap(({ status, detail }) =>
        detail.kind === "llm_call" ? [{ status, detail }] : [],
      );
      expect({
        calls: calls.length,
        errors: calls.filter((call) => call.status === "error").length,
        output: sumOf(calls, (call) => call.detail.tokens.output),
        cost: sumCosts(calls.map((call) => call.detail.cost_estimated_nano_usd)),
      }).toEqual({
        calls: summary.llm_call_count,
        errors: summary.error_count,
        output: summary.tokens.output,
        cost: summary.cost_estimated_nano_usd,
      });
    }
  });
});

describe.each(MOCK_DATASETS)("the %s data set's work costs", (dataset) => {
  const world = worldOf(dataset);
  const allTime = `from=${new Date(NOW_MS - 40 * DAY_MS).toISOString()}&to=${new Date(NOW_MS + DAY_MS).toISOString()}`;
  const work = (query: string) =>
    WorkCosts.parse(read(world, `/api/v0/usage/work?${allTime}&limit=100&${query}`).body).items;

  it("lists each pull request once per repository, as the server keys it by its URL", () => {
    const repositories = work("group_by=repository").flatMap((item) =>
      item.kind === "repository" && item.repository !== null ? [item.repository] : [],
    );
    expect(repositories.length).toBeGreaterThan(0);
    for (const repository of repositories) {
      const urls = work(
        `group_by=pull_request&repository=${encodeURIComponent(repository)}`,
      ).flatMap((item) => (item.kind === "pull_request" ? [item.pull_request.url] : []));
      expect(new Set(urls).size, repository).toBe(urls.length);
    }
  });
});

describe("a backtest", () => {
  const world = worldOf("typical");
  /** The dev server's answer to a backtest of a draft run every `everySeconds` over `spanSeconds`. */
  const backtest = (everySeconds: number, spanSeconds: number, triggerAfterRuns = 1) =>
    read(world, `/api/v0/monitors/backtest?span_seconds=${String(spanSeconds)}`, {
      method: "POST",
      body: {
        name: "Tool failing",
        every_seconds: everySeconds,
        range_seconds: 3600,
        trigger_after_runs: triggerAfterRuns,
        group_by: ["tool"],
        condition: { kind: "threshold" },
      },
    });

  // Each case's runs, and how many episodes fire: a group crosses on the runs from a third of the
  // span to seven twelfths of it, and an episode fires once the trigger counts enough of them.
  it.each([
    { case: "every minute over 2 h", everySeconds: 60, spanSeconds: 7200, runs: 120, fired: 1 },
    {
      case: "a daily draft's one run",
      everySeconds: 86_400,
      spanSeconds: 86_400,
      runs: 1,
      fired: 0,
    },
    {
      case: "a trigger past the crossing runs",
      everySeconds: 3600,
      spanSeconds: 86_400,
      triggerAfterRuns: 10,
      runs: 24,
      fired: 0,
    },
  ])(
    "answers $case with an episode only where a run fires it",
    ({ everySeconds, spanSeconds, triggerAfterRuns, runs, fired }) => {
      const answered = backtest(everySeconds, spanSeconds, triggerAfterRuns);
      expect(answered.status).toBe(200);
      const parsed = MonitorBacktest.parse(answered.body);
      expect(parsed.runs).toHaveLength(runs);
      expect(parsed.alerts).toHaveLength(fired);
      for (const { state } of parsed.alerts) {
        if (state.kind !== "resolved") throw new Error(`a ${state.kind} episode`);
        expect(Date.parse(state.fired_at)).toBeLessThan(Date.parse(state.resolved_at));
        expect(parsed.runs.some((run) => run.alert_ids.includes(state.alert_id))).toBe(true);
      }
    },
  );

  // The server's own words for each refused span (crates/server/src/monitors/backtest.rs and
  // runner/backtest.rs).
  it.each([
    {
      everySeconds: 3600,
      spanSeconds: 1800,
      message: "must be at least the monitor's period of 3,600 seconds",
    },
    { everySeconds: 60, spanSeconds: 604_801, message: "must be at most 7 days" },
    {
      everySeconds: 60,
      spanSeconds: 604_800,
      message:
        "needs 10,080 runs, about 192 s at this monitor's measured rate, past the 60 s budget",
    },
  ])(
    "refuses $spanSeconds s at a period of $everySeconds s as the server does",
    ({ everySeconds, spanSeconds, message }) => {
      const refused = backtest(everySeconds, spanSeconds);
      expect(refused.status).toBe(422);
      expect(Problem.parse(refused.body).errors).toEqual([{ field: "/span_seconds", message }]);
    },
  );
});

describe("a world", () => {
  it("has the same ids and figures from the same seed, with times shifted to now", () => {
    const shiftMs = 5 * 3_600_000 + 123;
    const earlier = buildWorld("typical", NOW_MS);
    const later = buildWorld("typical", NOW_MS + shiftMs);
    const earlierSessions = [...earlier.sessions.values()];
    const laterSessions = [...later.sessions.values()];
    expect(laterSessions.map((record) => record.summary.id)).toEqual(
      earlierSessions.map((record) => record.summary.id),
    );
    expect(laterSessions.map((record) => record.summary.cost_estimated_nano_usd)).toEqual(
      earlierSessions.map((record) => record.summary.cost_estimated_nano_usd),
    );
    expect(laterSessions.map((record) => record.startMs - shiftMs)).toEqual(
      earlierSessions.map((record) => record.startMs),
    );
  });

  it("shows every billing kind in a typical week and none known in a new install", () => {
    const kinds = (dataset: MockDataset) =>
      new Set(
        worldOf(dataset)
          .callFacts.filter((fact) => (fact.values["cost_estimated"] ?? 0) > 0)
          .map((fact) => fact.dims["billing_kind"]),
      );
    expect(kinds("typical")).toEqual(new Set(["included", "overflow", "metered", "unknown"]));
    expect(kinds("new-install")).toEqual(new Set(["unknown"]));
  });
});

it("uses the same table limits for metrics and figures", () => {
  const world = worldOf("typical");
  for (const path of ["usage/figures", "metrics/scry.tokens"]) {
    const uri = `/api/v0/${path}?bucket=1d`;
    for (const table of ["-1", "%2B1", "18446744073709551616", "1&table=1"]) {
      expect(read(world, `${uri}&table=${table}`).status).toBe(400);
    }
    const gone = read(world, `${uri}&table=0`);
    expect(gone.status).toBe(410);
    expect(Problem.parse(gone.body).detail).toContain("without `table`");
  }
});

it("pins matching usage and keeps local days on the same table", () => {
  const world = worldOf("typical");
  const path =
    "/api/v0/usage/total?filter=harness:codex&filter=harness:other&time_zone=America%2FLos_Angeles";
  const { total, days, table } = UsageTotal.parse(read(world, path).body);
  expect(total.calls).toBeGreaterThan(0);
  expect(total.cost_usd).toMatch(/^\d+\.\d{15}$/);
  expect(sumOf(days, (day) => day.total.calls)).toBe(total.calls);
  expect(UsageTotal.parse(read(world, `${path}&table=${table}`).body).total).toEqual(total);
  const gone = read(world, `${path}&table=0`);
  expect(gone.status).toBe(410);
  expect(Problem.parse(gone.body).detail).toContain("without `table`");
  expect(read(world, `${path}&table=-1`).status).toBe(400);
  expect(read(world, `${path}&table=18446744073709551616`).status).toBe(400);
  expect(read(world, `${path}&table=1&table=1`).status).toBe(400);
  const logins = UsageTotal.parse(read(world, `${path}&filter=account_kind:login`).body);
  expect(logins.total).toEqual(total);
});

describe("the exports", () => {
  const world = worldOf("typical");
  const week = `from=${new Date(NOW_MS - 7 * DAY_MS).toISOString()}&to=${new Date(NOW_MS).toISOString()}`;
  const root = [...world.sessions.values()].find(
    (record) => record.summary.parent_session_id === null,
  );
  it.each([
    [`/api/v0/sessions.csv?${week}`, "text/csv", '"id","title",'],
    [`/api/v0/usage.csv?${week}`, "text/csv", '"day","harness","model",'],
    [`/api/v0/sessions/${root?.summary.id}/markdown`, "text/markdown", "# "],
  ])("%s answers a file's text", (path, contentType, start) => {
    const { status, file } = read(world, path);
    expect(status).toBe(200);
    expect(file?.contentType).toBe(`${contentType}; charset=utf-8`);
    expect(file?.text.startsWith(start)).toBe(true);
    expect(file?.text.split("\n").length).toBeGreaterThan(5);
  });
});
