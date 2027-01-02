import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { getGetNotificationsMockHandler } from "@scry/api/endpoints/notifications/notifications.msw";
import { getInboxMockHandler } from "@scry/api/endpoints/attention/attention.msw";
import {
  getCompileMetricUrl,
  getListMonitorsQueryKey,
  getListRunsQueryKey,
} from "@scry/api/endpoints/monitors/monitors";
import {
  getCompileMetricMockHandler,
  getDescribeSchemaMockHandler,
  getListActivityMockHandler,
  getListAlertsMockHandler,
  getListChangesMockHandler,
  getListMonitorsMockHandler,
  getListRunsMockHandler,
  getRunQueryMockHandler,
} from "@scry/api/endpoints/monitors/monitors.msw";
import { CompileRequest, QueryRequest } from "@scry/api/model";
import type { MonitorOutput, SqlParameterOutput } from "@scry/api/model";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import {
  act,
  cleanup,
  configure,
  fireEvent,
  render,
  screen,
  waitFor,
} from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { monitorFixture, stateFixture } from "#/lib/monitor-fixtures";
import { DAY_MS, rangeSearchValue } from "#/lib/time-range";
import { getRouter } from "#/router";

// Only the chart engine is replaced: happy-dom has no canvas.
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockReturnValue({
  setOption: () => undefined,
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

const server = setupServer(getGetNotificationsMockHandler({ destinations: [] }));
const RENDER_TIMEOUT = { timeout: 30_000 };
configure({ asyncUtilTimeout: 20_000 });
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
  localStorage.clear();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});
afterAll(() => server.close());

const NOW = Date.parse("2026-01-05T12:00:00Z");
const SQL = "SELECT {n:UInt64}, {d:Decimal(20,4)}, {s:String}, {empty:String}";
const BINDINGS = [
  { name: "n", type: "UInt64", value: "9007199254740993", default: "1" },
  { name: "d", type: "Decimal(20,4)", value: "12345.6700", default: "0.0000" },
  { name: "s", type: "String", value: "雪 & ?", default: "seed" },
  { name: "empty", type: "String", value: "", default: "not empty" },
] as const satisfies readonly SqlParameterOutput[];

function metricMonitor(): MonitorOutput {
  return monitorFixture("00000000-0000-4000-8000-000000000001", "Synthetic monitor");
}

function serve(monitors: MonitorOutput[], reads: QueryRequest[]) {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW);
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getInboxMockHandler({ items: [] }),
    getListMonitorsMockHandler(() => ({ monitors })),
    getListAlertsMockHandler(() => ({ alerts: monitors.map((m) => stateFixture(m, "ok")) })),
    getListActivityMockHandler({ monitors: [] }),
    getListChangesMockHandler({ changes: [], next_page_token: null }),
    getMetricMockHandler(({ params, request }) => {
      const search = new URL(request.url).searchParams;
      return {
        metric: params.metricId,
        from: search.get("from") ?? "",
        to: search.get("to") ?? "",
        bucket: null,
        dimensions: [],
        values: [],
        series: [],
        next_page_token: null,
      };
    }),
    getListRunsMockHandler({ runs: [], next_page_token: null, next_run_at: null }),
    getDescribeSchemaMockHandler({ tables: [] }),
    getRunQueryMockHandler(async ({ request }) => {
      reads.push(QueryRequest.parse(await request.json()));
      return {
        columns: ["result"],
        column_types: ["String"],
        rows: [["Synthetic query result"]],
        is_truncated: false,
        read: null,
      };
    }),
  );
}

function renderAt(path = `/monitors/${metricMonitor().id}`) {
  const router = getRouter();
  router.options.context.queryClient.setDefaultOptions({ queries: { retry: false } });
  router.update({ ...router.options, history: createMemoryHistory({ initialEntries: [path] }) });
  render(<RouterProvider router={router} />, { container: document });
  return router;
}

function selectedRange(days: number): string {
  return rangeSearchValue({
    kind: "absolute",
    startMs: NOW - days * DAY_MS,
    durationMs: days * DAY_MS,
  });
}

test(
  "SQL bindings survive overview navigation and the actual Query copy/reopen",
  RENDER_TIMEOUT,
  async () => {
    const monitor = {
      ...metricMonitor(),
      query: { source: "sql", sql: SQL, parameters: [...BINDINGS] },
    } satisfies MonitorOutput;
    const reads: QueryRequest[] = [];
    serve([monitor], reads);
    const copies: string[] = [];
    vi.stubGlobal("navigator", {
      platform: navigator.platform,
      userAgent: navigator.userAgent,
      clipboard: {
        writeText: async (text: string) => {
          copies.push(text);
        },
      },
    });
    renderAt();

    const link = await screen.findByRole("link", { name: "Open in Query" });
    const href = new URL(link.getAttribute("href") ?? "", "https://example.test");
    expect(JSON.parse(href.searchParams.get("parameters") ?? "null")).toEqual(BINDINGS);
    expect(href.searchParams.get("range")).toBe(selectedRange(7));
    expect(reads).toHaveLength(0);
    fireEvent.click(link);
    await screen.findByText("Synthetic query result");
    expect(reads).toEqual([
      {
        query: monitor.query,
        range_start: new Date(NOW - 7 * DAY_MS).toISOString(),
        range_end: new Date(NOW).toISOString(),
      },
    ]);

    fireEvent.click(screen.getByRole("button", { name: "Copy link" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Copy link, relative time" }));
    await screen.findByText("Link copied.");
    const copied = new URL(copies[0] ?? "");
    cleanup();
    renderAt(`${copied.pathname}${copied.search}`);
    await screen.findByText("Synthetic query result");
    expect(reads).toHaveLength(2);
    expect(reads[1]).toEqual(reads[0]);
  },
);

test(
  "a parameter-free SQL monitor opens the selected day instead of its per-run range",
  RENDER_TIMEOUT,
  async () => {
    const monitor = {
      ...metricMonitor(),
      query: { source: "sql", sql: "SELECT 1 AS value", parameters: [] },
    } satisfies MonitorOutput;
    const reads: QueryRequest[] = [];
    serve([monitor], reads);
    renderAt();
    fireEvent.click(await screen.findByRole("button", { name: "24 h" }));
    // The span lives in the URL, so the link follows once that navigation lands.
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "24 h" }).getAttribute("aria-pressed")).toBe(
        "true",
      );
    });
    fireEvent.click(screen.getByRole("link", { name: "Open in Query" }));
    await screen.findByText("Synthetic query result");
    expect(reads[0]).toEqual({
      query: monitor.query,
      range_start: new Date(NOW - DAY_MS).toISOString(),
      range_end: new Date(NOW).toISOString(),
    });
  },
);

test(
  "invalid stored bindings reach the actual consumer error without execution",
  RENDER_TIMEOUT,
  async () => {
    const monitor = {
      ...metricMonitor(),
      query: { source: "sql", sql: SQL, parameters: [] },
    } satisfies MonitorOutput;
    const reads: QueryRequest[] = [];
    serve([monitor], reads);
    renderAt();
    fireEvent.click(await screen.findByRole("link", { name: "Open in Query" }));
    expect(await screen.findByRole("alert")).toBeTruthy();
    expect(screen.queryByRole("textbox", { name: "Query SQL" })).toBeNull();
    expect(reads).toEqual([]);
  },
);

test(
  "a metric without SQL shows the request for the selected window instead of retrying",
  RENDER_TIMEOUT,
  async () => {
    const monitor = metricMonitor();
    const reads: QueryRequest[] = [];
    serve([monitor], reads);
    const message = "This metric has no SQL.";
    server.use(
      http.post(`*${getCompileMetricUrl()}`, () =>
        HttpResponse.json(
          {
            type: "/problems/validation",
            title: "Validation failed",
            detail: null,
            status: 422,
            errors: [{ field: "/query/metric_id", message }],
          },
          { status: 422 },
        ),
      ),
    );
    renderAt();
    fireEvent.click(await screen.findByRole("button", { name: "Open in Query" }));
    await screen.findByText(message);
    const code = screen.getByRole("region", { name: "Code" });
    expect(QueryRequest.parse(JSON.parse(code.textContent))).toEqual({
      query: monitor.query,
      group_by: monitor.group_by,
      range_start: new Date(NOW - 7 * DAY_MS).toISOString(),
      range_end: new Date(NOW).toISOString(),
    });
    expect(screen.queryByRole("button", { name: "Retry Query" })).toBeNull();
    expect(reads).toEqual([]);
  },
);

test(
  "metric compilation fails visibly, then retries with exact compiled SQL and bindings",
  RENDER_TIMEOUT,
  async () => {
    const monitor = metricMonitor();
    const reads: QueryRequest[] = [];
    const compiled: CompileRequest[] = [];
    serve([monitor], reads);
    server.use(
      http.post(`*${getCompileMetricUrl()}`, async ({ request }) => {
        compiled.push(CompileRequest.parse(await request.json()));
        return HttpResponse.json(
          { type: "/problems/internal", title: "Compile unavailable", status: 503, detail: null },
          { status: 503 },
        );
      }),
    );
    renderAt();
    fireEvent.click(await screen.findByRole("button", { name: "Open in Query" }));
    expect(await screen.findByText("Compile unavailable")).toBeTruthy();
    expect(reads).toEqual([]);
    expect(compiled).toEqual([{ query: monitor.query, group_by: monitor.group_by }]);

    server.use(getCompileMetricMockHandler({ sql: SQL, parameters: [...BINDINGS] }));
    fireEvent.click(screen.getByRole("button", { name: "Retry Query" }));
    await screen.findByText("Synthetic query result");
    expect(reads[0]?.query).toEqual({ source: "sql", sql: SQL, parameters: BINDINGS });
    expect(reads[0]?.range_start).toBe(new Date(NOW - 7 * DAY_MS).toISOString());
    expect(reads[0]?.range_end).toBe(new Date(NOW).toISOString());
  },
);

test(
  "a delayed compile keeps the initiating window through a background clock refresh",
  RENDER_TIMEOUT,
  async () => {
    const monitor = metricMonitor();
    const reads: QueryRequest[] = [];
    serve([monitor], reads);
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    server.use(
      getCompileMetricMockHandler(async () => {
        await answered;
        return { sql: SQL, parameters: [...BINDINGS] };
      }),
    );
    const router = renderAt();
    const open = await screen.findByRole("button", { name: "Open in Query" });
    fireEvent.click(open);
    await waitFor(() => expect(open.getAttribute("aria-busy")).toBe("true"));
    expect(open.hasAttribute("disabled")).toBe(true);
    expect(reads).toEqual([]);
    try {
      vi.setSystemTime(NOW + 120_000);
      await act(() =>
        router.options.context.queryClient.refetchQueries({
          queryKey: getListRunsQueryKey(monitor.id),
        }),
      );
    } finally {
      answer();
    }
    await screen.findByText("Synthetic query result");
    expect(reads).toHaveLength(1);
    expect(reads[0]?.range_start).toBe(new Date(NOW - 7 * DAY_MS).toISOString());
    expect(reads[0]?.range_end).toBe(new Date(NOW).toISOString());
  },
);

test.each(["span", "groups", "source", "leave"] as const)(
  "a %s change invalidates the pending metric handoff",
  RENDER_TIMEOUT,
  async (change) => {
    const monitors = [metricMonitor()];
    const reads: QueryRequest[] = [];
    serve(monitors, reads);
    let answer: () => void = () => undefined;
    const answered = new Promise<void>((resolve) => {
      answer = resolve;
    });
    server.use(
      getCompileMetricMockHandler(async () => {
        await answered;
        return { sql: SQL, parameters: [...BINDINGS] };
      }),
    );
    const router = renderAt();
    const open = await screen.findByRole("button", { name: "Open in Query" });
    fireEvent.click(open);
    await waitFor(() => expect(open.getAttribute("aria-busy")).toBe("true"));
    try {
      switch (change) {
        case "span":
          fireEvent.click(screen.getByRole("button", { name: "24 h" }));
          break;
        case "groups":
          monitors[0] = { ...metricMonitor(), group_by: ["harness"] };
          await act(() =>
            router.options.context.queryClient.refetchQueries({
              queryKey: getListMonitorsQueryKey(),
            }),
          );
          await waitFor(() =>
            expect(
              screen.getByRole("button", { name: "Open in Query" }).hasAttribute("disabled"),
            ).toBe(false),
          );
          break;
        case "source":
          monitors[0] = {
            ...metricMonitor(),
            query: { source: "sql", sql: "SELECT 2 AS value", parameters: [] },
          };
          await act(() =>
            router.options.context.queryClient.refetchQueries({
              queryKey: getListMonitorsQueryKey(),
            }),
          );
          expect(await screen.findByRole("link", { name: "Open in Query" })).toBeTruthy();
          break;
        case "leave":
          await act(() =>
            router.navigate({ to: "/query", search: { range: "1h", parameters: [] } }),
          );
          await waitFor(() => expect(router.state.location.pathname).toBe("/query"));
          break;
        default: {
          const unknown: never = change;
          throw new Error(`cannot change handoff ${String(unknown)}`);
        }
      }
      const cache = router.options.context.queryClient.getMutationCache();
      await act(async () => {
        const settled = new Promise<void>((resolve) => {
          const unsubscribe = cache.subscribe(() => {
            if (cache.getAll().every((mutation) => mutation.state.status !== "pending")) {
              unsubscribe();
              resolve();
            }
          });
        });
        answer();
        await settled;
      });
      expect(router.state.location.pathname).toBe(
        change === "leave" ? "/query" : `/monitors/${metricMonitor().id}`,
      );
      expect(router.state.location.search.sql).toBeUndefined();
      expect(reads).toEqual([]);
    } finally {
      answer();
    }
  },
);
