import { exactDollars, ranked } from "../../../../dev-data/rankings.ts";
import { getUncountedMockHandler } from "@scry/api/endpoints/pipeline-health/pipeline-health.msw";
import { getChangeMarkersMockHandler } from "@scry/api/endpoints/changes/changes.msw";
import { getListMetricsUrl, getMetricUrl } from "@scry/api/endpoints/metrics/metrics";
import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { getListSessionsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import {
  getCostliestSessionsUrl,
  getUsageFiguresQueryKey,
  getUsageFiguresUrl,
} from "@scry/api/endpoints/usage-cost/usage-cost";
import {
  getCostliestSessionsMockHandler,
  getWorkCostsMockHandler,
  getUsageFiguresMockHandler,
} from "@scry/api/endpoints/usage-cost/usage-cost.msw";
import type {
  CalendarBucket,
  MetricResponse,
  MetricValue,
  SessionCost,
  UsageFigureGroupings,
  UsageFigures,
} from "@scry/api/model";
import type { QueryClient } from "@tanstack/react-query";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import {
  act,
  cleanup,
  configure,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import {
  getExtraUsageMockHandler,
  getRouteHintMockHandler,
} from "@scry/api/endpoints/quota/quota.msw";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import type { ChartOption } from "#/components/charts/options";
import { BILLING_UNKNOWN_REASON } from "#/lib/billing";
import { stubHasShown } from "#/lib/has-shown-stub";
import { HARNESSES, harnessName } from "#/lib/harness";
import { getRouter } from "#/router";
import { listItem } from "#/routes/sessions/-components/session-fixtures";
import { shellHandlers } from "#/test-shell";
import { FIGURE_METRIC_IDS } from "./usage-queries";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing. An automock, not a
// factory: Vitest hands the real module to an import of a factory mock made while another import of
// it from the same module resolves, and every chart on the page imports the engine at once.
vi.mock(import("#/components/charts/echarts-engine"));
// Every option the page's charts were drawn with, in order.
const drawnOptions: ChartOption[] = [];
vi.mocked(mountChart).mockReturnValue({
  setOption: (option) => {
    drawnOptions.push(option);
  },
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

const server = setupServer(...shellHandlers);

// The generated URLs end in an example query, which MSW's path match leaves out.
const handlerPath = (url: string) => `*${url.split("?")[0]}`;
const metricPath = (metricId: string) => handlerPath(getMetricUrl(metricId, { from: "", to: "" }));
const FIGURES_PATH = handlerPath(getUsageFiguresUrl({ from: "", to: "", bucket: "1d" }));
const SESSIONS_PATH = handlerPath(getCostliestSessionsUrl({ from: "", to: "" }));

// Each test renders the whole app and loads the page's chunk, which takes seconds on a busy machine,
// so both the test and each query that waits for the page get longer than their defaults; a query
// gives up first, so a missing text fails with the query's message.
const RENDER_TIMEOUT = { timeout: 20_000 };

test(
  "a line of an unknown kind can be inspected even when no replies are missing",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE);
    server.use(
      getCostliestSessionsMockHandler(ranked([])),
      getUncountedMockHandler({
        reply_count: 0,
        own_reply_count: 0,
        record_count: 1,
        next_page_token: null,
        records: [
          {
            id: "1",
            at: "2026-01-01T00:00:00Z",
            harness: "codex",
            session_id: null,
            file: "/work/new.jsonl",
            line: 1,
            offset: 0,
            reason: "unknown_kind",
            record_kind: "new",
            may_be_reply: false,
          },
        ],
        paths: [],
      }),
    );
    renderUsagePage("/usage");
    const notes = await screen.findAllByRole("button", { name: "1 line not counted." });
    expect(notes).toHaveLength(3);
  },
);

configure({ asyncUtilTimeout: 15_000 });

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
beforeEach(() => {
  // Every panel reads as it would once scrolled to.
  stubHasShown({ hasShown: true });
});
afterEach(() => {
  cleanup();
  drawnOptions.length = 0;
  server.resetHandlers();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllEnvs();
  vi.unstubAllGlobals();
});
afterAll(() => {
  server.close();
});

/**
 * One series of a metric's answer: its dimension values by name, and its one value, null for a
 * rate with nothing to divide.
 */
interface SyntheticSeries {
  readonly dimensions: Readonly<Record<string, string>>;
  readonly value: number | null;
  /** Its value in each bucket of a bucketed answer, from the first; `value` in one when absent. */
  readonly buckets?: readonly number[];
}

/** A range's usage: each metric's series. */
type SyntheticUsage = Readonly<Record<string, readonly SyntheticSeries[]>>;

/**
 * Each metric's headline value, for a count or rate whose series don't add up to it; null for a
 * rate with nothing to divide.
 */
type SyntheticHeadlines = Readonly<Record<string, number | null>>;

const DIMENSIONS: Readonly<Record<string, readonly string[]>> = {
  "usage.cost_estimated": ["model", "harness", "billing_kind"],
  "scry.tokens": ["model", "kind", "harness", "billing_kind"],
  "usage.calls": ["model", "harness", "billing_kind"],
  "usage.sessions": ["model", "harness", "billing_kind"],
  "usage.cache_read_share": ["model", "harness"],
  "usage.coverage": ["status", "model", "harness"],
  "usage.unpriced_tokens": ["model", "harness"],
  "usage.cache_misses_after_idle": ["model", "harness"],
  "usage.cache_rebuild_cost": ["model", "harness", "billing_kind"],
  "usage.context_window_share": ["session_id"],
  "quota.used_percent": ["harness", "account", "email", "window"],
  "quota.resets_at": ["harness", "account", "email", "window"],
  "quota.extra_usage_spent": ["harness", "account", "email", "billing_kind"],
};

/** The dimensions a headline keeps: the ones its metric requires. */
const HEADLINE_DIMENSIONS: Readonly<Record<string, readonly string[]>> = {
  "usage.cost_estimated": ["billing_kind"],
};

/** Each metric's one value; the page reads its unit and what it is in an empty bucket. */
const VALUES: Readonly<Record<string, Omit<MetricValue, "description">>> = {
  "usage.cost_estimated": {
    name: "cost_estimated",
    unit: "nano_usd",
    is_additive: true,
    empty_bucket: "zero",
  },
  "scry.tokens": { name: "tokens", unit: "tokens", is_additive: true, empty_bucket: "zero" },
  "usage.calls": { name: "calls", unit: "count", is_additive: false, empty_bucket: "zero" },
  "usage.sessions": { name: "sessions", unit: "count", is_additive: false, empty_bucket: "zero" },
  "usage.cache_read_share": {
    name: "cache_read_share",
    unit: "ratio",
    is_additive: false,
    empty_bucket: "gap",
  },
  "usage.coverage": { name: "calls", unit: "count", is_additive: true, empty_bucket: "zero" },
  "usage.unpriced_tokens": {
    name: "tokens",
    unit: "tokens",
    is_additive: true,
    empty_bucket: "zero",
  },
  "usage.cache_misses_after_idle": {
    name: "misses",
    unit: "count",
    is_additive: true,
    empty_bucket: "zero",
  },
  "usage.cache_rebuild_cost": {
    name: "cache_rebuild_cost",
    unit: "nano_usd",
    is_additive: true,
    empty_bucket: "zero",
  },
  "usage.context_window_share": {
    name: "window_share",
    unit: "ratio",
    is_additive: false,
    empty_bucket: "gap",
  },
  "quota.used_percent": {
    name: "used_percent",
    unit: "percent",
    is_additive: false,
    empty_bucket: "gap",
  },
  "quota.resets_at": {
    name: "resets_at",
    unit: "unix_seconds",
    is_additive: false,
    empty_bucket: "gap",
  },
  "quota.extra_usage_spent": {
    name: "spent",
    unit: "nano_usd",
    is_additive: false,
    empty_bucket: "gap",
  },
};

const BUCKET_UNITS: ReadonlyMap<string, CalendarBucket["unit"]> = new Map([
  ["m", "minute"],
  ["h", "hour"],
  ["d", "day"],
  ["w", "week"],
]);

/** Each bucket unit's length in milliseconds, its days and weeks in UTC. */
const UNIT_MS = {
  minute: 60_000,
  hour: 3_600_000,
  day: 86_400_000,
  week: 604_800_000,
} as const satisfies Record<CalendarBucket["unit"], number>;

/** The bucket a request's `bucket` parameter names, such as `4h`, cut in UTC; null for none. */
function calendarBucket(param: string | null): CalendarBucket | null {
  if (param === null) return null;
  const [, count = "", letter = ""] = /^(\d+)([mhdw])$/u.exec(param) ?? [];
  const unit = BUCKET_UNITS.get(letter);
  if (unit === undefined) throw new Error(`cannot read bucket ${param}`);
  return { count: Number(count), unit, time_zone: "UTC" };
}

const OPUS = { model: "claude-opus-4-1", harness: "claude-code" };
const SONNET = { model: "claude-sonnet-4-5", harness: "claude-code" };

/** A range's usage: one Claude Code model, billed partly to an API key and partly under a plan. */
const USAGE: SyntheticUsage = {
  "usage.cost_estimated": [
    { dimensions: { ...OPUS, billing_kind: "metered" }, value: 12.4e9 },
    { dimensions: { ...OPUS, billing_kind: "included" }, value: 210e9 },
  ],
  "scry.tokens": [{ dimensions: { ...OPUS, kind: "output" }, value: 9000 }],
  "usage.calls": [{ dimensions: { ...OPUS, billing_kind: "included" }, value: 42 }],
  "usage.sessions": [{ dimensions: { ...OPUS, billing_kind: "included" }, value: 3 }],
  "usage.cache_read_share": [{ dimensions: OPUS, value: 0.8 }],
  "usage.coverage": [{ dimensions: { status: "priced", ...OPUS }, value: 42 }],
};

/** A metric's span as a request names it: its RFC 3339 ends, and its bucket if any. */
interface SyntheticSpan {
  readonly from: string;
  readonly to: string;
  readonly bucket: string | null;
}

/**
 * `metricId`'s answer from `usage`'s series over `span`, each value in one point and a dimension a
 * series doesn't name unknown.
 */
function metricAnswer(
  metricId: string,
  span: SyntheticSpan,
  usage: SyntheticUsage,
  dimensions: readonly string[] = DIMENSIONS[metricId] ?? [],
): MetricResponse {
  const value = VALUES[metricId];
  if (value === undefined) throw new Error(`cannot answer metric ${metricId}`);
  const bucket = calendarBucket(span.bucket);
  // A bucketed answer's points start on its buckets, as the API cuts them, so two reads fetched
  // apart line up.
  const fromMs = Date.parse(span.from);
  const bucketMs = bucket === null ? 0 : bucket.count * UNIT_MS[bucket.unit];
  const startOf = (index: number) =>
    bucket === null
      ? span.from
      : new Date(fromMs - (fromMs % bucketMs) + index * bucketMs).toISOString();
  return {
    metric: metricId,
    from: span.from,
    to: span.to,
    bucket,
    dimensions: [...dimensions],
    values: [{ ...value, description: "" }],
    series: (usage[metricId] ?? []).map((series) => ({
      dimensions: dimensions.map((name) => series.dimensions[name] ?? null),
      points: (bucket === null ? [series.value] : (series.buckets ?? [series.value])).map(
        (pointValue, index) => ({ start: startOf(index), samples: 1, values: [pointValue] }),
      ),
    })),
    next_page_token: null,
  };
}

/**
 * `metricId`'s answer from `usage`'s series over `span` keeping the dimensions its headline keeps
 * and `also`: one series per value of those, their values summed, or `headline` where given.
 */
function headlineAnswer(
  metricId: string,
  span: SyntheticSpan,
  usage: SyntheticUsage,
  headline: number | null | undefined,
  also: readonly string[] = [],
): MetricResponse {
  const kept = [...(HEADLINE_DIMENSIONS[metricId] ?? []), ...also];
  const groups = new Map<string, SyntheticSeries>();
  for (const series of usage[metricId] ?? []) {
    const dimensions = Object.fromEntries(
      kept.flatMap((name) => {
        const dimension = series.dimensions[name];
        return dimension === undefined ? [] : [[name, dimension]];
      }),
    );
    const key = JSON.stringify(dimensions);
    const seen = groups.get(key);
    const value = headline === undefined ? (seen?.value ?? 0) + (series.value ?? 0) : headline;
    const buckets = series.buckets?.map((bucket, index) => (seen?.buckets?.[index] ?? 0) + bucket);
    groups.set(key, { dimensions, value, ...(buckets === undefined ? {} : { buckets }) });
  }
  return metricAnswer(metricId, span, { [metricId]: [...groups.values()] }, kept);
}

/** What the compared period answers, and the headlines that don't sum their series. */
interface ServeMetricsOptions {
  /** The compared period's usage; the range's when absent. */
  readonly previousUsage?: SyntheticUsage;
  /** The range's headlines, where given. */
  readonly headlines?: SyntheticHeadlines;
  /** The compared period's headlines, where given; the range's when absent. */
  readonly previousHeadlines?: SyntheticHeadlines;
  /**
   * The range's usage as the figures' groupings count it, a call or session once however many of
   * its series hold it; `usage` when absent.
   */
  readonly groupingUsage?: SyntheticUsage;
  /** When the tenant's first call line happened, from the compared period's end; null when absent. */
  readonly firstLineAt?: (comparedTo: string | null) => string | null;
  /** The count the figures name. */
  readonly table?: () => string;
}

/**
 * A figure's groupings over `range`, cut by `bucket`, from `usage`'s series grouped as its headline
 * is, each group's value `headline` where given; null for a figure whose value adds.
 */
function groupingsAnswer(
  metricId: string,
  { range, bucket }: { range: { from: string; to: string }; bucket: string | null },
  usage: SyntheticUsage,
  headline: number | null | undefined,
): UsageFigureGroupings | null {
  if (VALUES[metricId]?.is_additive !== false) return null;
  const grouped = (also: readonly string[], bucketParam: string | null) =>
    headlineAnswer(metricId, { ...range, bucket: bucketParam }, usage, headline, also);
  return {
    overall: grouped([], bucket),
    harness: { total: grouped(["harness"], null), buckets: grouped(["harness"], bucket) },
    model: { total: grouped(["model"], null), buckets: grouped(["model"], bucket) },
  };
}

/**
 * Answers each metric with `usage`'s series over the requested span, or `previousUsage`'s over the
 * compared period, and the figures, each one's range from `usage` and `headlines` and its compared
 * period from `previousUsage` and `previousHeadlines`, and the first line from `firstLineAt`.
 */
function serveMetrics(
  usage: SyntheticUsage,
  {
    previousUsage = usage,
    headlines = {},
    previousHeadlines = headlines,
    groupingUsage = usage,
    firstLineAt = () => null,
    table = () => "1",
  }: ServeMetricsOptions = {},
) {
  server.use(
    getMetricMockHandler(({ params, request }) => {
      const search = new URL(request.url).searchParams;
      const span = {
        from: search.get("from") ?? "",
        to: search.get("to") ?? "",
        bucket: search.get("bucket"),
      };
      const groups = search.getAll("group_by").filter((name) => name !== "");
      return metricAnswer(
        params.metricId,
        span,
        isPreviousPeriod(request) ? previousUsage : usage,
        search.has("group_by") ? groups : undefined,
      );
    }),
    getUsageFiguresMockHandler(({ request }): UsageFigures => {
      const search = new URL(request.url).searchParams;
      const bucket = search.get("bucket");
      const range = { from: search.get("from") ?? "", to: search.get("to") ?? "" };
      const comparedFrom = search.get("compared_from");
      const compared =
        comparedFrom === null ? null : { from: comparedFrom, to: search.get("compared_to") ?? "" };
      return {
        // Spent and Plan value read one metric, which the API answers once.
        figures: [...new Set([...Object.values(FIGURE_METRIC_IDS), "usage.unpriced_tokens"])].map(
          (metricId) => ({
            metric: metricId,
            current: {
              total: metricAnswer(metricId, { ...range, bucket: null }, usage),
              buckets: metricAnswer(metricId, { ...range, bucket }, usage),
              headline: headlineAnswer(
                metricId,
                { ...range, bucket: null },
                usage,
                headlines[metricId],
              ),
              groupings: groupingsAnswer(
                metricId,
                { range, bucket },
                groupingUsage,
                headlines[metricId],
              ),
            },
            compared:
              compared === null
                ? null
                : {
                    total: metricAnswer(metricId, { ...compared, bucket: null }, previousUsage),
                    buckets: metricAnswer(metricId, { ...compared, bucket }, previousUsage),
                    headline: headlineAnswer(
                      metricId,
                      { ...compared, bucket: null },
                      previousUsage,
                      previousHeadlines[metricId],
                    ),
                    groupings: groupingsAnswer(
                      metricId,
                      { range: compared, bucket },
                      previousUsage,
                      previousHeadlines[metricId],
                    ),
                  },
          }),
        ),
        table: table(),
        first_line_at: firstLineAt(compared?.to ?? null),
      };
    }),
  );
}

/** The values of the line named `name` in the last chart drawn with one; undefined before. */
function drawnLine(name: string): unknown[] | undefined {
  const line = drawnOptions
    .flatMap((option) => [option.series ?? []].flat())
    .findLast((series) => series.name === name);
  if (!Array.isArray(line?.data)) return undefined;
  const points: readonly unknown[] = line.data;
  // A time chart's point is its time and its value.
  return points.map((point) => {
    if (!Array.isArray(point)) return point;
    const pair: readonly unknown[] = point;
    return pair[1];
  });
}

/** A 400 problem, as the API answers a query it refuses. */
function problem() {
  return HttpResponse.json(
    { type: "/problems/bad-request", title: "Bad request", status: 400, detail: "range too long" },
    { status: 400, headers: { "content-type": "application/problem+json" } },
  );
}

/** The one zone the install lists by default, so every bucketed read is cut in it. */
const INSTALL_ZONE = "America/Los_Angeles";

/** Where the app opens, and the zones the install lists. */
interface UsageRouterOptions {
  readonly path?: string;
  readonly timeZones?: readonly string[];
}

/** The app's router on the Usage page, or on `path`, with the install listing `timeZones`. */
function usageRouter({
  path = "/usage",
  timeZones = [INSTALL_ZONE],
}: UsageRouterOptions = {}): ReturnType<typeof getRouter> {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: [...timeZones] }),
    getRouteHintMockHandler({ options: [], readings_days: 8 }),
    getExtraUsageMockHandler({ accounts: [], readings_days: 30 }),
    getWorkCostsMockHandler({ ...ranked([]), is_truncated: false }),
  );
  const router = getRouter();
  router.update({ ...router.options, history: createMemoryHistory({ initialEntries: [path] }) });
  return router;
}

/** Renders the app with `router`, returning the query client its queries run in. */
function renderRouter(router: ReturnType<typeof getRouter>): QueryClient {
  // The root route renders the whole document, so it mounts on `document` as in the browser: under
  // a `div` its `body` holds that `div`, and React loops forever dispatching any click.
  render(<RouterProvider router={router} />, { container: document });
  return router.options.context.queryClient;
}

/** Renders the app on the Usage page, with the query client its queries run in. */
function renderUsagePage(path: string): QueryClient {
  return renderRouter(usageRouter({ path }));
}

// The Usage page at money spent, whose figure reads bare dollars: the tests of what spend leaves out.
const SPENT_PATH = "/usage?basis=spent";

test(
  "token flows keep every known harness separate from unknown usage",
  RENDER_TIMEOUT,
  async () => {
    // The flow lays out its links only after its container has a width.
    vi.spyOn(HTMLDivElement.prototype, "getBoundingClientRect").mockReturnValue(
      new DOMRect(0, 0, 800, 300),
    );
    const outputs = HARNESSES.map((harness, index) => ({
      dimensions: { harness, kind: "output" },
      value: 10 + index,
    }));
    serveMetrics({
      ...USAGE,
      "scry.tokens": [
        ...outputs,
        { dimensions: { harness: "antigravity", kind: "cache_read" }, value: 5 },
        { dimensions: { harness: "other|client", kind: "output" }, value: 15 },
        { dimensions: { kind: "output" }, value: 40 },
      ],
    });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage("/usage");
    const flows = within(await screen.findByRole("group", { name: "Flows of tokens" }));
    for (const {
      dimensions: { harness },
      value,
    } of outputs) {
      const total = harness === "antigravity" ? value + 5 : value;
      expect(
        flows.getByRole("button", { name: `${harnessName(harness)}, ${total} tokens` }),
      ).toBeDefined();
    }
    expect(flows.getByRole("button", { name: "Unknown harness, 55 tokens" })).toBeDefined();
    const scope = within(screen.getByLabelText("Tokens shown"));
    fireEvent.click(scope.getByRole("button", { name: "New tokens" }));
    await waitFor(() => expect(flows.queryByRole("button", { name: /Cache read/u })).toBeNull());
    for (const {
      dimensions: { harness },
      value,
    } of outputs) {
      expect(
        flows.getByRole("button", { name: `${harnessName(harness)}, ${value} tokens` }),
      ).toBeDefined();
    }
  },
);

/** The zones the bucketed reads in `queryClient`'s cache are keyed on. */
function bucketedKeyZones(queryClient: QueryClient): unknown[] {
  return queryClient
    .getQueryCache()
    .getAll()
    .flatMap((query) =>
      query.queryKey.flatMap((part) =>
        typeof part === "object" && part !== null && "time_zone" in part ? [part.time_zone] : [],
      ),
    );
}

/** Whether `queryClient`'s cache holds a metric read keyed on no zone, such as a total. */
function hasZoneFreeMetricRead(queryClient: QueryClient): boolean {
  return queryClient
    .getQueryCache()
    .getAll()
    .some(
      ({ queryKey }) =>
        typeof queryKey[0] === "string" &&
        queryKey[0].startsWith(`${getListMetricsUrl()}/`) &&
        !queryKey.some((part) => typeof part === "object" && part !== null && "time_zone" in part),
    );
}

/** Whether a metric request reads the compared period, which ends a week before the range does. */
function isPreviousPeriod(request: Request): boolean {
  const to = new URL(request.url).searchParams.get("to") ?? "";
  return Date.parse(to) < Date.now() - 86_400_000;
}

/** The range's one session, billed partly to an API key and partly under a plan. */
const SESSION = {
  session_id: "ses-1",
  is_deleted: false,
  harness: "claude-code",
  title: "Fix the flaky retry test",
  first_prompt: null,
  cwd: "scry",
  model: "claude-opus-4-1",
  turn_count: 96,
  llm_call_count: 42,
  token_count: 9000,
  new_token_count: 3000,
  cost_estimated_nano_usd: { metered: 12.4e9, overflow: 0, included: 210e9, unknown: 0 },
  cost_usd: exactDollars({ metered: 12.4e9, overflow: 0, included: 210e9, unknown: 0 }),
  unpriced_line_count: 0,
  tree: null,
} satisfies SessionCost;

test("a deleted session's kept usage opens no page", RENDER_TIMEOUT, async () => {
  serveMetrics(USAGE);
  const deleted = { ...SESSION, is_deleted: true, title: null, cwd: null, turn_count: 0 };
  server.use(getCostliestSessionsMockHandler(ranked([deleted])));
  renderUsagePage("/usage");

  const row = (await screen.findByText("Deleted session")).closest("tr");
  if (row === null) throw new Error("the session has no row");
  expect(within(row).queryByRole("link")).toBeNull();
  expect(row.textContent).toContain("3,000");
});

test.each([
  ["Fix the flaky retry test", 1],
  ["Deleted session", 0],
] as const)(
  "the spend map links a session to its page unless it was deleted: %s",
  RENDER_TIMEOUT,
  async (name, linkCount) => {
    serveMetrics(USAGE);
    const deleted = { ...SESSION, session_id: "ses-2", is_deleted: true, title: null };
    server.use(getCostliestSessionsMockHandler(ranked([SESSION, deleted])));
    // The map needs a measured panel to lay out its tiles; happy-dom reports zero width.
    const bounds = vi
      .spyOn(HTMLElement.prototype, "getBoundingClientRect")
      .mockReturnValue(new DOMRect(0, 0, 800, 300));
    try {
      renderUsagePage("/usage");
      const tile = { name: new RegExp(`^${name}, `, "u") };
      fireEvent.click(await screen.findByRole("button", tile));
      const zoom = within(await screen.findByRole("navigation", { name: "Spend map zoom" }));
      await zoom.findByText(name);
      expect(zoom.queryAllByRole("link")).toHaveLength(linkCount);
    } finally {
      bounds.mockRestore();
    }
  },
);

test("token flow keeps the same model's tokens separate by harness", RENDER_TIMEOUT, async () => {
  serveMetrics({
    ...USAGE,
    "scry.tokens": [
      { dimensions: { ...OPUS, kind: "output" }, value: 57 },
      { dimensions: { ...OPUS, harness: "grok-build", kind: "output" }, value: 34 },
      { dimensions: { model: OPUS.model, kind: "output" }, value: 9 },
    ],
  });
  server.use(getCostliestSessionsMockHandler(ranked([])));
  // The diagram needs a measured panel to lay out its nodes; happy-dom reports zero width.
  const bounds = vi
    .spyOn(HTMLElement.prototype, "getBoundingClientRect")
    .mockReturnValue(new DOMRect(0, 0, 800, 300));
  try {
    renderUsagePage("/usage");
    const flow = within(await screen.findByRole("group", { name: "Flows of tokens" }));
    for (const name of [
      "Claude Code, 57 tokens",
      "Grok Build, 34 tokens",
      "Unknown harness, 9 tokens",
    ]) {
      expect(flow.getByRole("button", { name })).toBeDefined();
    }
  } finally {
    bounds.mockRestore();
  }
});

test(
  "names a coverage or last-hour query that failed instead of reading spend as fully covered, and retries each",
  RENDER_TIMEOUT,
  async () => {
    let isLastHourDown = true;
    let isCoverageDown = true;
    serveMetrics(USAGE);
    server.use(
      getCostliestSessionsMockHandler(ranked([])),
      http.get(metricPath("usage.coverage"), () => (isCoverageDown ? problem() : undefined)),
      // The last hour's spend fails; the range's spend answers through `serveMetrics`.
      http.get(metricPath("usage.cost_estimated"), ({ request }) => {
        const search = new URL(request.url).searchParams;
        const spanMs = Date.parse(search.get("to") ?? "") - Date.parse(search.get("from") ?? "");
        return isLastHourDown && spanMs === 3_600_000 ? problem() : undefined;
      }),
    );
    renderUsagePage("/usage");

    // Spent's coverage gap is a warning icon on its tab, with its retry in the card.
    const coverageGap = await screen.findAllByRole("button", {
      name: "Coverage couldn't load: Bad request.",
    });
    // The last hour's spend shows twice, in the header bar and, on a phone, in the chart's title row.
    const lastHour = await screen.findAllByText("Last hour's spend couldn't load: Bad request.");
    isLastHourDown = false;
    const [firstLastHour] = lastHour;
    if (firstLastHour === undefined) throw new Error("no last-hour error");
    fireEvent.click(within(firstLastHour).getByRole("button", { name: "Retry" }));
    await screen.findAllByText(/in the last hour/u);

    isCoverageDown = false;
    const [firstGap] = coverageGap;
    if (firstGap === undefined) throw new Error("no coverage gap");
    fireEvent.click(firstGap);
    fireEvent.click(await screen.findByRole("button", { name: "Retry" }));
    await waitFor(() =>
      expect(screen.queryAllByRole("button", { name: /^Coverage couldn't load/u })).toEqual([]),
    );
  },
);

test(
  "a failed refresh keeps the figures and the sessions, and the page's retry fetches both again, the figures once",
  RENDER_TIMEOUT,
  async () => {
    let isDown = false;
    let figuresFetchCount = 0;
    serveMetrics(USAGE);
    server.use(
      http.get(FIGURES_PATH, () => {
        figuresFetchCount += 1;
        return isDown ? problem() : undefined;
      }),
      http.get(SESSIONS_PATH, () => (isDown ? problem() : undefined)),
      getCostliestSessionsMockHandler(ranked([SESSION])),
    );
    const queryClient = renderUsagePage("/usage");
    await screen.findByRole("link", { name: `Claude Code: ${SESSION.title}` });

    isDown = true;
    await act(() => queryClient.refetchQueries());
    const refreshError = await screen.findByRole("alert");
    expect(refreshError.textContent).toMatch(/Refresh failed: Bad request\.(?!\.)/u);
    screen.getByRole("link", { name: `Claude Code: ${SESSION.title}` });

    isDown = false;
    const fetchCountBeforeRetry = figuresFetchCount;
    fireEvent.click(within(refreshError).getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.queryAllByRole("alert")).toEqual([]);
    });
    // Every figure reads the one figures query, so a retry fetches it once.
    expect(figuresFetchCount - fetchCountBeforeRetry).toBe(1);
  },
);

test(
  "names why spend's billing is unknown behind Spend's info button and the Spend columns', not under the row",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics({
      ...USAGE,
      "usage.cost_estimated": [
        { dimensions: { ...OPUS, billing_kind: "included" }, value: 210e9 },
        { dimensions: { ...OPUS, billing_kind: "unknown" }, value: 41.2e9 },
      ],
    });
    server.use(
      getCostliestSessionsMockHandler(
        ranked([
          {
            session_id: "ses-2",
            is_deleted: false,
            harness: "claude-code",
            title: "Trace the quota gap",
            first_prompt: null,
            cwd: null,
            model: "claude-opus-4-1",
            turn_count: 4,
            llm_call_count: 9,
            token_count: 1200,
            new_token_count: 400,
            cost_estimated_nano_usd: { metered: 0, overflow: 0, included: 0, unknown: 41.2e9 },
            cost_usd: exactDollars({ metered: 0, overflow: 0, included: 0, unknown: 41.2e9 }),
            unpriced_line_count: 0,
            tree: null,
          },
        ]),
      ),
    );
    renderUsagePage(SPENT_PATH);

    // The spend is all counted, so its billing's reason is a definition, not a gap under the row.
    const spend = await screen.findByRole("tab", { name: /^Spent/ });
    await waitFor(() => {
      expect(spend.textContent).toContain("$0.00");
    });
    expect(spend.textContent).not.toContain(BILLING_UNKNOWN_REASON);
    expect(spend.textContent).not.toContain("partial coverage");
    expect(screen.queryByText(`Billing unknown: ${BILLING_UNKNOWN_REASON}`)).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "About Spent" }));
    await screen.findByText(`Billing unknown: ${BILLING_UNKNOWN_REASON}`);

    // A session's spend shows its split alone; the Spend column's header holds the definitions.
    const session = await screen.findByRole("link", { name: "Claude Code: Trace the quota gap" });
    expect(session.closest("tr")?.textContent).not.toContain(BILLING_UNKNOWN_REASON);
    // One per spend column's header: the models', the sessions' and the repositories' tables.
    expect(screen.getAllByRole("button", { name: "About spend" })).toHaveLength(3);
  },
);

test(
  "reads the last hour's money toward the top bar's basis, with its split and why billing is unknown behind its info button",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics({
      ...USAGE,
      "usage.cost_estimated": [
        { dimensions: { ...OPUS, billing_kind: "included" }, value: 210e9 },
        { dimensions: { ...OPUS, billing_kind: "unknown" }, value: 41.2e9 },
      ],
    });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage("/usage");

    // The total at API prices by default, shown in the header bar and, on a phone, in the chart's
    // title row.
    const [readout] = await screen.findAllByText(/in the last hour/u);
    if (readout === undefined) throw new Error("no last hour line");
    expect(readout.textContent).toContain("≈$251.20 at API prices in the last hour");
    expect(readout.textContent).not.toContain(BILLING_UNKNOWN_REASON);

    fireEvent.click(within(readout).getByRole("button", { name: "About the last hour's spend" }));
    const info = await waitFor(() => {
      const popover = document.querySelector<HTMLElement>("[data-slot=popover-content]");
      if (popover === null) throw new Error("no info popover");
      return popover;
    });
    // The split by billing kind, as card rows under their total, then why the billing is unknown.
    expect(info.textContent).toContain(
      "Last hourPlan value≈Plan value, $210.00Billing unknown?Billing unknown, $41.20Total (API prices)≈Total at API prices, $251.20",
    );
    within(info).getByText(`Billing unknown: ${BILLING_UNKNOWN_REASON}`);
  },
);

test(
  "the live line counts the Sessions list's running sessions, not the sessions with a recent call",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics({ ...USAGE, "usage.sessions": [{ dimensions: OPUS, value: 7 }] });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    server.use(
      getListSessionsMockHandler({
        items: [
          listItem({ id: "1".repeat(32), is_running: true }),
          listItem({ id: "2".repeat(32), is_running: true }),
          listItem({ id: "3".repeat(32), is_running: false }),
        ],
        next_page_token: null,
        session_count: 3,
        facets: { harness: [], status: [], model: [], cwd: [], project: [] },
        as_of: new Date().toISOString(),
      }),
    );
    renderUsagePage("/usage");

    await waitFor(() => {
      const [liveLine] = screen.getAllByText(/in the last hour/u);
      expect(liveLine?.closest("p")?.textContent).toMatch(/, 2 sessions running$/u);
    });
  },
);

test(
  "every figure a reply or file is missing from says so, and lists them",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE);
    server.use(
      getCostliestSessionsMockHandler(ranked([])),
      getUncountedMockHandler({
        own_reply_count: 3,
        next_page_token: null,
        reply_count: 3,
        record_count: 4,
        records: [
          {
            id: "1",
            at: "2026-01-01T00:00:00Z",
            harness: "codex",
            session_id: null,
            record_kind: "event_msg/brand_new",
            reason: "unknown_kind",
            may_be_reply: false,
            file: "/work/rollout.jsonl",
            line: 12,
            offset: 80,
          },
        ],
        paths: [{ path: "/work/locked", harness: "claude-code", reason: "unreadable" }],
      }),
    );
    renderUsagePage("/usage");

    const name =
      "3 replies not counted, because scry can't read them. 1 file or folder can't be read, so its sessions may be missing.";
    // Spend, tokens and calls.
    const notes = await screen.findAllByRole("button", { name });
    expect(notes).toHaveLength(3);
    const [first] = notes;
    if (first === undefined) throw new Error("no note");
    fireEvent.click(first);
    fireEvent.click(await screen.findByRole("button", { name: "Show list" }));

    const list = await screen.findByRole("dialog", { name: "Not counted" });
    const rows = [...list.querySelectorAll("li")].map((row) => row.textContent);
    expect(rows).toEqual([
      expect.stringContaining("Line 12 · Unknown kind of line (event_msg/brand_new) · Codex"),
      expect.stringContaining("Can't be opened · Claude Code"),
    ]);
    within(list).getByText("newest 1 of 4");
  },
);

test(
  "spend names the tokens it leaves out of a model that only a running total names",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics({
      ...USAGE,
      "usage.unpriced_tokens": [{ dimensions: { model: "gpt-side" }, value: 1_200 }],
    });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage("/usage");

    await screen.findAllByRole("button", {
      name: "1,200 tokens of gpt-side have no price, so Spent leaves them out.",
    });
  },
);

test(
  "at money spent shows one money figure, its split behind the info button, each model and each session",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics({
      ...USAGE,
      "usage.coverage": [
        { dimensions: { status: "priced", ...OPUS }, value: 42 },
        { dimensions: { status: "unpriced", model: "gpt-reserve" }, value: 12 },
        { dimensions: { status: "aborted" }, value: 2 },
      ],
    });
    server.use(getCostliestSessionsMockHandler(ranked([SESSION])));
    renderUsagePage(SPENT_PATH);

    // One money figure, named for the top bar's basis, with no caveat; plan value has no tab of
    // its own.
    const spend = await screen.findByRole("tab", { name: /^Spent/ });
    await waitFor(() => {
      expect(spend.textContent).toContain("$12.40");
    });
    expect(spend.textContent).not.toMatch(/Plan value|API|Extra usage|Billing unknown|aborted/);
    expect(screen.queryByRole("tab", { name: /^Plan value/ })).toBeNull();
    expect(screen.getByRole("button", { name: "no split" })).toBeDefined();
    // A real gap is a warning icon on the tabs it leaves a figure out of.
    await screen.findAllByRole("button", {
      name: "12 gpt-reserve calls have no price, so Spent leaves them out.",
    });

    // The info button holds the split, as a table of kinds by periods, and the aborted calls.
    fireEvent.click(screen.getByRole("button", { name: "About Spent" }));
    const info = await waitFor(() => {
      const popover = document.querySelector<HTMLElement>("[data-slot=popover-content]");
      if (popover === null) throw new Error("no info popover");
      return popover;
    });
    expect(info.textContent).toContain(
      "This rangeAPI$12.40Plan value≈Plan value, $210.00Total (API prices)≈Total at API prices, $222.40Previous periodAPI$12.40Plan value≈Plan value, $210.00Total (API prices)≈Total at API prices, $222.40",
    );
    within(info).getByText("2 aborted calls of unknown cost aren't in spend.");

    const modelRow = screen
      .getAllByRole("row")
      .find((row) => row.textContent.startsWith("Claude Code: Opus 4.1"));
    expect(modelRow?.textContent).toContain("Claude Code");
    expect(modelRow?.textContent).toContain("$12.40");
    expect(modelRow?.textContent).not.toContain("$222.40");

    const session = await screen.findByRole("link", {
      name: "Claude Code: Fix the flaky retry test",
    });
    // The link carries the top bar's basis to the session, as it carries the range.
    expect(session.getAttribute("href")).toBe("/sessions/ses-1?basis=spent");
  },
);

test(
  "a count or rate whose series overlap shows its headline and the change from the compared one",
  RENDER_TIMEOUT,
  async () => {
    // A session ran on both models, so the per-model counts add up to more than there are.
    const usage = {
      ...USAGE,
      "usage.calls": [
        { dimensions: { ...OPUS, billing_kind: "included" }, value: 42 },
        { dimensions: { ...SONNET, billing_kind: "included" }, value: 7 },
      ],
      "usage.sessions": [
        { dimensions: { ...OPUS, billing_kind: "included" }, value: 3 },
        { dimensions: { ...SONNET, billing_kind: "included" }, value: 2 },
      ],
      "usage.cache_read_share": [
        { dimensions: OPUS, value: 0.8 },
        { dimensions: SONNET, value: 0.6 },
      ],
    };
    serveMetrics(usage, {
      headlines: { "usage.calls": 48, "usage.sessions": 4, "usage.cache_read_share": 0.75 },
      // Half the calls a week earlier, though the per-model counts overlap just as much.
      previousHeadlines: { "usage.calls": 24, "usage.sessions": 4, "usage.cache_read_share": 0.75 },
    });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage("/usage");

    const calls = await screen.findByRole("tab", { name: /^Calls/ });
    await within(calls).findByText("48");
    expect(calls.textContent).toContain("100.0%");
    const sessions = screen.getByRole("tab", { name: /^Sessions/ });
    within(sessions).getByText("4");
    const hit = screen.getByRole("tab", { name: /^Cache hit/ });
    expect(hit.textContent).toContain("75.0%");
  },
);

test(
  "opens with model contributions and keeps an explicit total while switching figures",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE);
    server.use(getCostliestSessionsMockHandler(ranked([])));
    const router = usageRouter();
    renderRouter(router);

    const panel = await screen.findByRole("tabpanel");
    await within(panel).findByRole("heading", { name: "Cost by model" });
    await waitFor(() => {
      expect(
        within(panel)
          .getAllByRole("listitem")
          .some((entry) => entry.textContent.startsWith("Opus 4.1")),
      ).toBe(true);
    });
    fireEvent.click(within(panel).getByRole("button", { name: "no split" }));
    await screen.findByRole("heading", { name: "Total over time" });
    fireEvent.click(screen.getByRole("tab", { name: /^Tokens/u }));
    await screen.findByRole("heading", { name: "Tokens over time" });
    expect(router.state.location.search).toMatchObject({ split: "total" });
  },
);

test(
  "first visits show additive volume by model, sessions by harness and one trend for rates and calls",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE);
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage("/usage");
    const panel = await screen.findByRole("tabpanel");
    const visit = async (tab: RegExp, title: string) => {
      fireEvent.click(screen.getByRole("tab", { name: tab }));
      await within(panel).findByRole("heading", { name: title });
    };
    await visit(/^Tokens/u, "Tokens by model");
    await visit(/^Sessions/u, "Sessions by harness");
    await visit(/^Calls/u, "Calls over time");
    await visit(/^Cache hit/u, "Cache hit over time");
  },
);

test(
  "the hero draws a sum's total over its parts, and a rate's line over every call",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE);
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage("/usage");

    // The key names the whole first and the compared period last, the parts between.
    const key = async () =>
      (await within(screen.getByRole("tabpanel")).findAllByRole("listitem")).map(
        (entry) => entry.textContent,
      );
    await waitFor(async () => {
      const entries = await key();
      // The money's whole is named for the top bar's basis, the total at API prices by default,
      // and its figure and the compared period's carry the basis's `≈`.
      expect(entries[0]).toMatch(/^Total≈\$/u);
      expect(entries.at(-1)).toMatch(/^Previous period≈\$/u);
    });

    fireEvent.click(screen.getByRole("tab", { name: /^Cache hit/u }));
    await waitFor(async () => {
      const entries = await key();
      expect(entries[0]).toMatch(/^All calls\d/u);
      expect(entries.at(-1)).toMatch(/^Previous period\d/u);
    });
  },
);

test(
  "the hero's key by billing kind marks each kind's figure with its own prefix, as a spend's hover split does",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics({
      ...USAGE,
      "usage.cost_estimated": [
        { dimensions: { ...OPUS, billing_kind: "metered" }, value: 12.4e9 },
        { dimensions: { ...OPUS, billing_kind: "included" }, value: 210e9 },
        { dimensions: { ...OPUS, billing_kind: "unknown" }, value: 41.2e9 },
      ],
    });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage("/usage?split=billing");

    await waitFor(async () => {
      const entries = (await within(screen.getByRole("tabpanel")).findAllByRole("listitem")).map(
        (entry) => entry.textContent,
      );
      // Each part's figure is followed by its hover detail.
      expect(entries).toEqual([
        "Total≈$263.60",
        expect.stringMatching(/^API\$12\.40,/u),
        expect.stringMatching(/^Plan value≈\$210\.00,/u),
        expect.stringMatching(/^Billing unknown\?\$41\.20,/u),
        "Previous period≈$263.60",
      ]);
    });
  },
);

test(
  "the model multiples and the spend map mark money with the top bar's basis",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE);
    server.use(getCostliestSessionsMockHandler(ranked([SESSION])));
    renderUsagePage("/usage");

    // The total at API prices by default, so each carries its `≈`.
    const models = (await screen.findByRole("heading", { name: "Models" })).closest("section");
    if (models === null) throw new Error("the Models heading has no panel");
    await waitFor(() => {
      const multiples = within(models).getByRole("list", { name: /^Cost by model/u });
      expect(within(multiples).getAllByRole("listitem")[0]?.textContent).toMatch(/≈\$222\.40/u);
    });
    const map = (await screen.findByRole("heading", { name: "Spend map" })).closest("section");
    if (map === null) throw new Error("the Spend map heading has no panel");
    await waitFor(() => {
      expect(map.textContent).toContain("≈$222 at API prices");
    });
  },
);

test(
  "the URL holds the picked figure, the by-model metric and the top bar's basis, and a reload restores them",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE);
    server.use(getCostliestSessionsMockHandler(ranked([])));
    const router = usageRouter();
    renderRouter(router);

    fireEvent.click(await screen.findByRole("tab", { name: /^Calls/ }));
    const metrics = await screen.findByRole("group", { name: "Chart metric" });
    fireEvent.click(within(metrics).getByText("Tokens"));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ figure: "calls", metric: "tokens" });
    });
    // Each pick replaces the entry, so Back leaves the page rather than undoing a pick.
    expect(router.history.length).toBe(1);
    cleanup();

    const reloaded = usageRouter({ path: "/usage?figure=calls&metric=tokens&basis=plan_value" });
    renderRouter(reloaded);
    expect((await screen.findByRole("tab", { name: /^Calls/ })).getAttribute("aria-selected")).toBe(
      "true",
    );
    const restored = await screen.findByRole("group", { name: "Chart metric" });
    expect(
      within(restored).getByText("Tokens").closest("[data-pressed], [aria-pressed=true]"),
    ).not.toBeNull();
    // The money figure is named for the basis the URL names.
    expect(await screen.findByRole("tab", { name: /^Plan value/ })).toBeDefined();
  },
);

// Each fixture's part answers two series whose values overlap, apart by `apart`: a call or a
// session per billing kind, or a model's cache hit rate per harness, or a harness's per model,
// which the API's grouping counts once.
const BY_BILLING = [{ billing_kind: "metered" }, { billing_kind: "included" }] as const;
const BY_HARNESS = [{ harness: "claude-code" }, { harness: "codex" }] as const;
const BY_MODEL = [{ model: "claude-opus-4-1" }, { model: "claude-sonnet-4-5" }] as const;

test.each([
  {
    figure: "calls",
    split: "harness",
    whole: "All calls",
    part: "Claude Code",
    apart: BY_BILLING,
    headline: 40,
    shown: "40",
  },
  {
    figure: "calls",
    split: "model",
    whole: "All calls",
    part: "Opus 4.1",
    apart: BY_BILLING,
    headline: 40,
    shown: "40",
  },
  {
    figure: "sessions",
    split: "harness",
    whole: "All sessions",
    part: "Claude Code",
    apart: BY_BILLING,
    headline: 4,
    shown: "4",
  },
  {
    figure: "sessions",
    split: "model",
    whole: "All sessions",
    part: "Opus 4.1",
    apart: BY_BILLING,
    headline: 4,
    shown: "4",
  },
  {
    figure: "hit",
    split: "harness",
    whole: "All calls",
    part: "Claude Code",
    apart: BY_MODEL,
    headline: 0.4,
    shown: "40.0%",
  },
  {
    figure: "hit",
    split: "model",
    whole: "All calls",
    part: "Opus 4.1",
    apart: BY_HARNESS,
    headline: 0.4,
    shown: "40.0%",
  },
] as const)(
  "the $figure chart by $split reads the API's grouping, never adding series",
  RENDER_TIMEOUT,
  async ({ figure, split, whole, part, apart, headline, shown }) => {
    const metricId = FIGURE_METRIC_IDS[figure];
    const usage: SyntheticUsage = {
      ...USAGE,
      [metricId]: [
        { dimensions: { ...OPUS, ...apart[0] }, value: headline / 2 },
        { dimensions: { ...OPUS, ...apart[1] }, value: headline },
      ],
    };
    serveMetrics(usage, { headlines: { [metricId]: headline } });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderRouter(usageRouter({ path: `/usage?figure=${figure}&split=${split}` }));

    const panel = await screen.findByRole("tabpanel");
    await waitFor(async () => {
      const key = (await within(panel).findAllByRole("listitem")).map((entry) => entry.textContent);
      expect(key).toEqual(expect.arrayContaining([`${whole}${shown}`, `${part}${shown}`]));
    });
  },
);

// Opus made 8 metered and 8 included calls in each of the first and last hours, but the API counts
// 4, 12 and 4 calls by the hour, so its line over every call peaks where the sum of its series dips.
test(
  "the Calls tile's trend and the chart's whole line follow the API's line over every call",
  RENDER_TIMEOUT,
  async () => {
    const calls = (billingKind: string, buckets: readonly number[]) => ({
      dimensions: { ...OPUS, billing_kind: billingKind },
      value: buckets.reduce((sum, value) => sum + value, 0),
      buckets,
    });
    serveMetrics(
      { ...USAGE, "usage.calls": [calls("metered", [4, 0, 4]), calls("included", [4, 0, 4])] },
      { groupingUsage: { ...USAGE, "usage.calls": [calls("included", [4, 12, 4])] } },
    );
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderRouter(usageRouter({ path: "/usage?figure=calls" }));

    // The tile's spark, whose y runs down from its top.
    const tile = await screen.findByRole("tab", { name: /^Calls/ });
    await waitFor(() => {
      const points = tile.querySelector("svg polyline")?.getAttribute("points") ?? "";
      const levels = points.split(" ").map((point) => Number(point.split(",")[1]));
      expect(levels).toHaveLength(3);
      expect(levels[1]).toBeLessThan(levels[0] ?? 0);
    });
    await waitFor(() => {
      expect(drawnLine("All calls")).toEqual([4, 12, 4]);
    });
  },
);

// Opus made 120 calls, though its metered and included series add up to 160, and 30 of them came
// after their session's cache went cold.
test(
  "Cache warmth counts cold calls against the API's count of every call",
  RENDER_TIMEOUT,
  async () => {
    const calls = (billingKind: string, value: number) => ({
      dimensions: { ...OPUS, billing_kind: billingKind },
      value,
    });
    serveMetrics(
      {
        ...USAGE,
        "usage.calls": [calls("metered", 40), calls("included", 120)],
        "usage.cache_misses_after_idle": [{ dimensions: OPUS, value: 30 }],
      },
      { groupingUsage: { ...USAGE, "usage.calls": [calls("included", 120)] } },
    );
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderRouter(usageRouter());
    await waitFor(() => {
      expect(document.body.textContent).toContain("25% cold");
    });
  },
);

// Opus made 40 calls, some metered and some included, so its series add up to 60.
// Model d's 10 calls each had metered and included lines, so its series add up to 30 and would
// outrank c's 20, though the API's grouping counts 10.
test(
  "the by-model panel's calls draw the three models the API's grouping counts most, with no Other",
  RENDER_TIMEOUT,
  async () => {
    const series = (model: string, billingKind: string, value: number) => ({
      dimensions: { model, harness: "claude-code", billing_kind: billingKind },
      value,
    });
    const grouped = [
      series("m-a", "included", 40),
      series("m-b", "included", 30),
      series("m-c", "included", 20),
    ];
    serveMetrics(
      {
        ...USAGE,
        "usage.calls": [...grouped, series("m-d", "included", 15), series("m-d", "metered", 15)],
      },
      { groupingUsage: { ...USAGE, "usage.calls": [...grouped, series("m-d", "included", 10)] } },
    );
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderRouter(usageRouter({ path: "/usage?metric=calls" }));

    const panels = await screen.findByRole("list", {
      name: "Model calls by model, per bucket over the range",
    });
    // Each panel's name, then its total, then its first and last days.
    await waitFor(() => {
      expect(
        within(panels)
          .getAllByRole("listitem")
          .flatMap((item) => /^m-[a-z]\d+/u.exec(item.textContent) ?? []),
      ).toEqual(["m-a40", "m-b30", "m-c20"]);
      // The last item is the shared scale's note, not a fourth panel.
    });
    fireEvent.click(screen.getByRole("button", { name: "About the model charts" }));
    expect(await screen.findByText(/^The top three models on one shared scale/u)).toBeDefined();
  },
);

test(
  "the by-model panel says a range had no calls rather than drawing empty panels",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics({ ...USAGE, "usage.calls": [] });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderRouter(usageRouter({ path: "/usage?metric=calls" }));

    const heading = await screen.findByRole("heading", { name: "Models" });
    const panel = heading.closest("section");
    if (panel === null) throw new Error("the Models heading has no panel");
    expect(await within(panel).findByText(/^No calls /u)).toBeDefined();
    expect(within(panel).queryByRole("list", { name: /^Model calls by model/u })).toBeNull();
  },
);

// Models a to e each hold 4 sessions; f's 3 sessions each had metered and included calls, so its
// series add up to 6, though the API's grouping counts 3.
test(
  "the sessions chart by model draws the models the API's grouping counts most",
  RENDER_TIMEOUT,
  async () => {
    const series = (model: string, billingKind: string, value: number) => ({
      dimensions: { model, harness: "claude-code", billing_kind: billingKind },
      value,
    });
    const fourEach = ["m-a", "m-b", "m-c", "m-d", "m-e"].map((model) =>
      series(model, "included", 4),
    );
    serveMetrics(
      {
        ...USAGE,
        "usage.sessions": [...fourEach, series("m-f", "metered", 3), series("m-f", "included", 3)],
      },
      {
        groupingUsage: { ...USAGE, "usage.sessions": [...fourEach, series("m-f", "included", 3)] },
      },
    );
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderRouter(usageRouter({ path: "/usage?figure=sessions&split=model" }));

    const panel = await screen.findByRole("tabpanel");
    await waitFor(async () => {
      const key = (await within(panel).findAllByRole("listitem")).map((entry) => entry.textContent);
      expect(key).toEqual(expect.arrayContaining(["m-a4", "m-e4"]));
      expect(key.filter((entry) => entry.startsWith("m-f"))).toEqual([]);
    });
  },
);

test(
  "switching the top bar's basis keeps the shown sessions until the picked basis's load",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE);
    let hasReadPlanValue = false;
    let pinned: string | null = null;
    server.use(
      http.get(SESSIONS_PATH, ({ request }) => {
        pinned = new URL(request.url).searchParams.get("table");
        if (new URL(request.url).searchParams.get("rank_by") !== "plan_value") {
          return HttpResponse.json(ranked([SESSION]));
        }
        hasReadPlanValue = true;
        return new Promise<never>(() => undefined);
      }),
    );
    const router = usageRouter({
      path: "/usage?range=2026-11-01T00:00:00Z/2026-11-05T00:00:00Z&compare=off",
    });
    renderRouter(router);
    const session = await screen.findByRole("link", { name: `Claude Code: ${SESSION.title}` });
    const panel = session.closest("section");
    if (panel === null) throw new Error("the sessions have no panel");

    expect(pinned).toBe("1");
    // The panel has no switch of its own: it follows the basis in the URL.
    expect(within(panel).queryByText("Plan value")).toBeNull();
    act(() => {
      router.history.push(
        "/usage?range=2026-11-01T00:00:00Z/2026-11-05T00:00:00Z&compare=off&basis=plan_value",
      );
    });
    await waitFor(() => {
      expect(hasReadPlanValue).toBe(true);
    });

    expect(screen.getByRole("link", { name: `Claude Code: ${SESSION.title}` })).toBeDefined();
  },
);

test(
  "new figures keep the listed costs on screen until those of the same count load",
  RENDER_TIMEOUT,
  async () => {
    let table = "1";
    serveMetrics(USAGE, { table: () => table });
    const router = usageRouter();
    const reads: string[] = [];
    let answerFigures = () => {};
    const listsShown = new Promise<void>((resolve) => {
      answerFigures = resolve;
    });
    const repository = {
      kind: "repository",
      repository: "git.larkspur.example/larkspur/tern-api",
      session_count: 1,
      cost_estimated_nano_usd: SESSION.cost_estimated_nano_usd,
      cost_usd: SESSION.cost_usd,
      unpriced_line_count: 0,
    } as const;
    server.use(
      http.get("*/api/v0/usage/:list", async ({ request, params: { list } }) => {
        if (list === "figures") await listsShown;
        if (list !== "sessions" && list !== "work") return undefined;
        const search = new URL(request.url).searchParams;
        reads.push(`${list}${search.get("tree") ?? ""} ${search.get("table") ?? "unpinned"}`);
        if (search.get("table") !== "1") return new Promise<never>(() => undefined);
        return HttpResponse.json(
          list === "work" ? { ...ranked([repository]), is_truncated: false } : ranked([SESSION]),
        );
      }),
    );
    const client = renderRouter(router);
    await screen.findByRole("heading", { name: "Spend map" });
    answerFigures();
    await screen.findByRole("link", { name: `Claude Code: ${SESSION.title}` });
    await screen.findByRole("button", { name: "larkspur/tern-api" });
    await waitFor(() => {
      expect(reads.toSorted()).toEqual(["sessions 1", "sessionstrue 1", "work 1"]);
    });
    const map = screen.getByRole("heading", { name: "Spend map" }).closest("section");
    expect(map?.querySelector("nav")).not.toBeNull();

    table = "2";
    act(() => {
      void client.invalidateQueries();
    });
    await waitFor(() => {
      // The first count's lists are not read again.
      expect(reads.slice(3).toSorted()).toEqual(["sessions 2", "sessionstrue 2", "work 2"]);
    });

    expect(screen.getByRole("link", { name: `Claude Code: ${SESSION.title}` })).toBeDefined();
    expect(screen.getByRole("button", { name: "larkspur/tern-api" })).toBeDefined();
    expect(map?.querySelector("nav")).not.toBeNull();
  },
);

test("the lists still load when the figures fail", RENDER_TIMEOUT, async () => {
  serveMetrics(USAGE);
  server.use(
    http.get("*/api/v0/usage/figures", () => HttpResponse.json(null, { status: 500 })),
    http.get(SESSIONS_PATH, () => HttpResponse.json(ranked([SESSION]))),
  );
  renderRouter(usageRouter());

  expect(
    await screen.findByRole("link", { name: `Claude Code: ${SESSION.title}` }, { timeout: 15_000 }),
  ).toBeDefined();
});

test(
  "a list whose count the server dropped loads with new figures, which are read once",
  RENDER_TIMEOUT,
  async () => {
    let figureReads = 0;
    serveMetrics(USAGE, {
      table: () => {
        figureReads += 1;
        return String(figureReads);
      },
    });
    server.use(
      http.get(SESSIONS_PATH, ({ request }) => {
        const search = new URL(request.url).searchParams;
        if (search.get("rank_by") !== "spent" || search.get("table") === "2") {
          return HttpResponse.json(ranked(search.get("rank_by") === "spent" ? [SESSION] : []));
        }
        return HttpResponse.json(
          {
            type: "/problems/table-gone",
            title: "Usage table gone",
            status: 410,
            detail: "Read the latest usage without `table`.",
          },
          { status: 410, headers: { "content-type": "application/problem+json" } },
        );
      }),
    );
    const router = usageRouter();
    const client = renderRouter(router);
    await screen.findByText(/^No sessions/u);
    // The figures have aged past the time a read counts as fresh.
    await client.invalidateQueries({
      queryKey: getUsageFiguresQueryKey(),
      refetchType: "none",
    });
    act(() => {
      router.history.push("/usage?basis=spent");
    });

    await screen.findByRole("link", { name: `Claude Code: ${SESSION.title}` });
    expect(figureReads).toBe(2);
  },
);

test(
  "another range's sessions never stand in while this range's load",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE);
    server.use(
      http.get(SESSIONS_PATH, ({ request }) =>
        (new URL(request.url).searchParams.get("from") ?? "").startsWith("2026-11-01")
          ? HttpResponse.json(ranked([SESSION]))
          : new Promise<never>(() => undefined),
      ),
    );
    const router = usageRouter({
      path: "/usage?range=2026-11-01T00:00:00Z/2026-11-05T00:00:00Z&compare=off",
    });
    renderRouter(router);
    await screen.findByRole("link", { name: `Claude Code: ${SESSION.title}` });

    act(() => {
      router.history.push("/usage?range=2026-10-01T00:00:00Z/2026-10-05T00:00:00Z&compare=off");
    });

    await waitFor(() => {
      expect(screen.queryByRole("link", { name: `Claude Code: ${SESSION.title}` })).toBeNull();
    });
  },
);

/** The Opus row of the model table, once it shows. */
async function opusRow(): Promise<HTMLElement> {
  return waitFor(() => {
    const row = screen
      .getAllByRole("row")
      .find((candidate) => candidate.textContent.startsWith("Claude Code: Opus 4.1"));
    if (row === undefined) throw new Error("no model row");
    return row;
  });
}

test(
  "names each period's billing split on a model's change, so spend that moved kinds still shows",
  RENDER_TIMEOUT,
  async () => {
    // The plan's quota ran out, so the same spend moved to an API key.
    const spendOf = (billingKind: string) => [
      { dimensions: { ...OPUS, billing_kind: billingKind }, value: 100e9 },
    ];
    serveMetrics(
      { ...USAGE, "usage.cost_estimated": spendOf("metered") },
      { previousUsage: { ...USAGE, "usage.cost_estimated": spendOf("included") } },
    );
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage("/usage");

    const modelRow = await opusRow();
    expect(modelRow.textContent).toContain("This range: API $100.00");
    expect(modelRow.textContent).toContain("Previous period: Plan value ≈$100.00");
  },
);

test(
  "a change from nothing says no data before the first line when scry held none before the compared period",
  RENDER_TIMEOUT,
  async () => {
    // The first line is a day ago, inside the range: the week-earlier compared period holds none.
    const firstLineMs = Date.now() - 86_400_000;
    serveMetrics(USAGE, {
      previousUsage: {},
      firstLineAt: () => new Date(firstLineMs).toISOString(),
    });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage(SPENT_PATH);

    const day = new Intl.DateTimeFormat("en-US", {
      month: "short",
      day: "numeric",
      timeZone: INSTALL_ZONE,
    }).format(firstLineMs);
    const label = `no data before ${day}`;
    const spend = await screen.findByRole("tab", { name: /^Spent/ });
    // The tile marks the change as new and its warning says why.
    await waitFor(() => {
      expect(spend.textContent).toContain(label);
    });
    // The row's text keeps the date's no-break space.
    expect((await opusRow()).textContent.replaceAll("\u00a0", " ")).toContain(label);
  },
);

test.each([
  { offsetMs: 0, change: "no data before" },
  { offsetMs: -1, change: "+up $12.40, worse" },
])(
  "a change from nothing whose first line is $offsetMs ms from the compared period's end reads $change",
  RENDER_TIMEOUT,
  async ({ offsetMs, change }) => {
    serveMetrics(USAGE, {
      previousUsage: {},
      firstLineAt: (comparedTo) =>
        comparedTo === null ? null : new Date(Date.parse(comparedTo) + offsetMs).toISOString(),
    });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage(SPENT_PATH);

    const spend = await screen.findByRole("tab", { name: /^Spent/ });
    await waitFor(() => {
      expect(spend.textContent).toContain(change);
    });
    expect((await opusRow()).textContent).toContain(change);
  },
);

test(
  "a change from nothing reads as its amount when scry held lines before the compared period",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE, { previousUsage: {}, firstLineAt: () => "2020-01-01T00:00:00Z" });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage(SPENT_PATH);

    const spend = await screen.findByRole("tab", { name: /^Spent/ });
    await within(spend).findByText("$12.40");
    expect(spend.textContent).toContain("+up $12.40, worse");
    const row = await opusRow();
    expect(row.textContent).toContain("+up $12.40, worse");
    for (const text of [spend.textContent, row.textContent]) {
      expect(text).not.toMatch(/no data|new/u);
    }
  },
);

test(
  "Spent shows a drop when the range holds calls but no metered spend and the compared period had some",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(
      {
        ...USAGE,
        "usage.cost_estimated": [USAGE["usage.cost_estimated"]?.[1]].filter((s) => s !== undefined),
      },
      {
        previousUsage: {
          ...USAGE,
          "usage.cost_estimated": [
            { dimensions: { ...OPUS, billing_kind: "metered" }, value: 50e9 },
          ],
        },
        firstLineAt: () => "2020-01-01T00:00:00Z",
      },
    );
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage(SPENT_PATH);

    const spend = await screen.findByRole("tab", { name: /^Spent/ });
    await waitFor(() => {
      expect(spend.textContent).toContain("down 100.0%");
    });
    expect(spend.textContent).toContain("$0.00");
  },
);

test(
  "cuts every chart's buckets in the reader's zone, from the loader's prefetch on",
  RENDER_TIMEOUT,
  async () => {
    const pickedZone = "America/Los_Angeles";
    const bucketedZones: Array<string | null> = [];
    serveMetrics(USAGE);
    server.use(
      getCostliestSessionsMockHandler(ranked([])),
      http.get(FIGURES_PATH, ({ request }) => {
        bucketedZones.push(new URL(request.url).searchParams.get("time_zone"));
        return undefined;
      }),
    );
    // The browser's zone, which the install doesn't list.
    vi.stubEnv("TZ", "Europe/Berlin");
    const router = usageRouter({
      path: `/usage?zone=${encodeURIComponent(pickedZone)}`,
      timeZones: ["UTC", pickedZone],
    });
    await router.load();
    const queryClient = router.options.context.queryClient;
    // The loader doesn't hold the page for the install's zones: their reads start once they load.
    await waitFor(() => {
      expect(new Set(bucketedKeyZones(queryClient))).toEqual(new Set([pickedZone]));
    });
    renderRouter(router);

    // The figures' buckets, over the range and the compared period, in one request.
    await waitFor(() => {
      expect(bucketedZones.length).toBeGreaterThanOrEqual(1);
    });
    // The requests, not the page: the mock answers its buckets in UTC whatever the zone, and the
    // charts draw their times on a canvas, so the zone shows nowhere a test can read.
    expect(new Set(bucketedZones)).toEqual(new Set([pickedZone]));
  },
);

test(
  "starts the reads that need no time zone before the install's zones arrive",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE);
    server.use(getCostliestSessionsMockHandler(ranked([])));
    const router = usageRouter();
    const queryClient = router.options.context.queryClient;
    // Read when the zone list is asked for: a loader that waits for the zones before starting its
    // zone-free reads has none in the cache yet.
    let isZoneFreeReadStartedFirst = false;
    let isZoneListRead = false;
    server.use(
      http.get(`*${getListMetricsUrl()}`, () => {
        isZoneListRead = true;
        isZoneFreeReadStartedFirst = hasZoneFreeMetricRead(queryClient);
        return undefined;
      }),
    );

    // The loader doesn't hold the page for the zones, so their read starts after it resolves.
    await router.load();
    await waitFor(() => {
      expect(isZoneListRead).toBe(true);
    });
    expect(isZoneFreeReadStartedFirst).toBe(true);
    expect(router.state.matches.at(-1)?.status).toBe("success");
  },
);

test(
  "words a range up to now in the reader's zone, as the top bar does",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics({});
    server.use(getCostliestSessionsMockHandler(ranked([])));
    // The browser's zone, listed but not the reader's pick.
    vi.stubEnv("TZ", "America/Los_Angeles");
    renderRouter(
      usageRouter({
        path: "/usage?zone=UTC&range=2026-11-03T09:00:00Z/now",
        timeZones: ["UTC", "America/Los_Angeles"],
      }),
    );

    expect((await screen.findAllByText("No calls since Nov 3, 09:00")).length).toBeGreaterThan(0);
  },
);

test("shows zeros and names a range with no calls", RENDER_TIMEOUT, async () => {
  serveMetrics({});
  server.use(getCostliestSessionsMockHandler(ranked([])));
  renderUsagePage(SPENT_PATH);

  const spend = await screen.findByRole("tab", { name: /^Spent/ });
  // The figure sets its "$" apart from its digits, so its text is read whole.
  await waitFor(() => {
    expect(spend.textContent).toBe("Spent$0.00");
  });
  expect(screen.getByRole("tab", { name: /^Tokens/ }).textContent).toBe("Tokens0");
  // A rate over no calls has nothing to show, not a 0% hit.
  within(screen.getByRole("tab", { name: /^Cache hit/ })).getByText("No calls in the last 7 days");
  expect((await screen.findAllByText("No calls in the last 7 days")).length).toBeGreaterThan(0);
  await screen.findByText("No sessions in the last 7 days");
});

test(
  "a Cache hit over calls that reported no input names the missing cache reads, not a 0% hit",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE, { headlines: { "usage.cache_read_share": null } });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage("/usage");

    const hit = await screen.findByRole("tab", { name: /^Cache hit/ });
    await within(hit).findByText("No cache reads reported in the last 7 days");
    expect(hit.textContent).not.toContain("%");
  },
);

test(
  "a Cache hit whose compared period reported no input shows no change",
  RENDER_TIMEOUT,
  async () => {
    serveMetrics(USAGE, { previousHeadlines: { "usage.cache_read_share": null } });
    server.use(getCostliestSessionsMockHandler(ranked([])));
    renderUsagePage("/usage");

    const hit = await screen.findByRole("tab", { name: /^Cache hit/ });
    await waitFor(() => {
      expect(hit.textContent).toContain("80.0%");
    });
    expect(hit.textContent).not.toContain("pts");
  },
);

test(
  "an API error with no earlier data shows each figure as missing and the chart's retry",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      http.get(metricPath(":metricId"), problem),
      http.get(FIGURES_PATH, problem),
      http.get(SESSIONS_PATH, problem),
    );
    renderUsagePage(SPENT_PATH);

    const spend = await screen.findByRole("tab", { name: /^Spent/ });
    await waitFor(() => {
      expect(spend.textContent).toContain("Couldn't load");
    });
    expect(spend.textContent).toContain("–");

    const chartError = (await screen.findAllByRole("alert")).find((alert) =>
      alert.textContent.startsWith("Bad request."),
    );
    if (chartError === undefined) throw new Error("no chart error");
    within(chartError).getByRole("button", { name: "Retry" });
  },
);

test(
  "a refresh keeps a range up to now in the bucket it was set with, once it has grown past that bucket's limit",
  RENDER_TIMEOUT,
  async () => {
    const hourMs = 3_600_000;
    // Only the first screen's reads, so each read here is keyed on the range's chart bucket.
    stubHasShown({ hasShown: false });
    vi.useFakeTimers({ toFake: ["Date"] });
    // 47 hours since the range's start: 1-hour buckets, which hold up to 48 hours.
    vi.setSystemTime(Date.UTC(2026, 10, 1) + 47 * hourMs);
    serveMetrics(USAGE);
    server.use(getCostliestSessionsMockHandler(ranked([])));
    const queryClient = renderRouter(
      usageRouter({ path: "/usage?range=2026-11-01T00:00:00Z/now&compare=off" }),
    );
    // Each fetched bucketed query, the reads keyed on a zone: its bucket and how many times it has
    // loaded.
    const bucketedLoads = () =>
      queryClient
        .getQueryCache()
        .findAll({ predicate: (query) => query.state.dataUpdateCount > 0 })
        .flatMap((query) => {
          const params = query.queryKey[1];
          return typeof params === "object" &&
            params !== null &&
            "bucket" in params &&
            "time_zone" in params
            ? [[params.bucket, query.state.dataUpdateCount]]
            : [];
        });
    await waitFor(() => {
      // The figures, whose one read holds every trend, and extra usage's hours.
      expect(bucketedLoads()).toEqual([
        ["1h", 1],
        ["1h", 1],
      ]);
    });

    // 49 hours in, refresh refetches every one of them with its original key.
    vi.setSystemTime(Date.UTC(2026, 10, 1) + 49 * hourMs);
    await act(() => queryClient.invalidateQueries());

    await waitFor(() => {
      expect(bucketedLoads().map(([bucket, loadCount]) => [bucket, Number(loadCount) > 1])).toEqual(
        [
          ["1h", true],
          ["1h", true],
        ],
      );
    });
  },
);

test("the hero marks the range's harness version and model changes", RENDER_TIMEOUT, async () => {
  serveMetrics(USAGE);
  server.use(
    getCostliestSessionsMockHandler(ranked([])),
    getChangeMarkersMockHandler({
      markers: [
        {
          at: new Date().toISOString(),
          harness: "codex",
          change: { kind: "harness_version", version: "0.172.0", previous: "0.171.0" },
          hosts: [],
        },
      ],
      is_truncated: false,
    }),
  );
  renderUsagePage("/usage");

  await waitFor(() => {
    expect(JSON.stringify(drawnOptions.at(-1)?.series)).toContain("Codex 0.172.0");
  });
});

test("the models' usage saves as CSV over the page's range and days", RENDER_TIMEOUT, async () => {
  const saved: URL[] = [];
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function save(
    this: HTMLAnchorElement,
  ) {
    saved.push(new URL(this.href));
  });
  renderUsagePage("/usage?range=2026-11-01T00:00:00Z/2026-11-02T00:00:00Z");
  const name = "Export tokens and cost by day, harness and model as CSV";
  const button = await screen.findByRole("button", { name });
  // The install's zones, which the days are cut in, can load after the button shows.
  await waitFor(() => {
    fireEvent.click(button);
    const url = saved.at(-1);
    expect(`${url?.pathname}${decodeURIComponent(url?.search ?? "")}`).toBe(
      `/api/v0/usage.csv?from=2026-11-01T00:00:00.000Z&to=2026-11-02T00:00:00.000Z&time_zone=${INSTALL_ZONE}`,
    );
  });
});
