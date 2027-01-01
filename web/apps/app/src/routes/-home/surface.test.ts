import { getRunQueryMockHandler } from "@scry/api/endpoints/monitors/monitors.msw";
import { MetricResponse } from "@scry/api/model";
import type { MetricResponseOutput, QueryRequest, QueryResult } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, renderHook, waitFor } from "@testing-library/react";
import { setupServer } from "msw/node";
import { createElement } from "react";
import type { ReactNode } from "react";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import type { SpendBasis } from "#/lib/billing";
import { useSurface } from "./surface";

const server = setupServer();

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => server.close());

type SurfacePointTuple = [
  bucket: number,
  metered: number,
  overflow: number,
  included: number,
  unknown: number,
  newTokens: number,
];

function bucketedResponse({
  from,
  to,
  starts,
  timeZone = "UTC",
  count = 4,
  unit = "hour",
}: {
  from: string;
  to: string;
  starts: readonly string[];
  timeZone?: string;
  count?: number;
  unit?: "minute" | "hour" | "day" | "week";
}): MetricResponseOutput {
  return MetricResponse.parse({
    metric: "usage.cost_estimated",
    from,
    to,
    bucket: { count, unit, time_zone: timeZone },
    dimensions: ["billing_kind"],
    values: [
      {
        name: "cost_estimated",
        description: "",
        unit: "nano_usd",
        is_additive: true,
        empty_bucket: "zero",
      },
    ],
    series:
      starts.length === 0
        ? []
        : [
            {
              dimensions: ["metered"],
              points: starts.map((start) => ({ start, samples: 1, values: [1e9] })),
            },
          ],
    next_page_token: null,
  });
}

function surfaceResult(
  rows: ReadonlyArray<[string | null, number, readonly SurfacePointTuple[]]>,
  {
    isTruncated = false,
    columns = ["surface", "bucket_count", "surface_points"],
  }: { isTruncated?: boolean; columns?: string[] } = {},
): QueryResult {
  return {
    columns,
    column_types: [
      "String",
      "Int32",
      "Array(Tuple(Int64, Float64, Float64, Float64, Float64, Float64))",
    ],
    rows: rows.map(([surface, bucketCount, points]) => [
      surface,
      bucketCount,
      points.map((point) => [...point]),
    ]),
    is_truncated: isTruncated,
    read: { rows_read: 120, bytes_read: 4096, elapsed_ms: 12 },
  };
}

function wrapperFor(client: QueryClient) {
  return function QueryWrapper({ children }: { children: ReactNode }) {
    return createElement(QueryClientProvider, { client }, children);
  };
}

function newClient(): QueryClient {
  return new QueryClient({ defaultOptions: { queries: { retry: false } } });
}

test("stays idle and makes no network request while response is undefined", async () => {
  let requests = 0;
  server.use(
    getRunQueryMockHandler(() => {
      requests += 1;
      return surfaceResult([]);
    }),
  );

  const client = newClient();
  const { result } = renderHook(
    () => useSurface({ response: undefined, metric: "spend", basis: "total" }),
    { wrapper: wrapperFor(client) },
  );

  await new Promise((resolve) => {
    // test-wait: observe that a disabled query never dispatches.
    setTimeout(resolve, 20);
  });

  expect(requests).toBe(0);
  expect(result.current.status).toBe("pending");
  expect(result.current.fetchStatus).toBe("idle");
  expect(result.current.data).toBeUndefined();
});

test("sends exact DST bucket boundaries and joins llm_usage_lines with core_session", async () => {
  // America/Los_Angeles fall-back on 2026-11-01: first 4h bucket spans 5 real hours (00:00 PDT to 04:00 PST).
  const starts = ["2026-11-01T07:00:00Z", "2026-11-01T12:00:00Z", "2026-11-01T16:00:00Z"];
  const response = bucketedResponse({
    from: "2026-11-01T07:00:00Z",
    to: "2026-11-01T20:00:00Z",
    starts,
    timeZone: "America/Los_Angeles",
  });

  const captured: QueryRequest[] = [];
  server.use(
    getRunQueryMockHandler(async ({ request }) => {
      const body: QueryRequest = await request.json();
      captured.push(body);
      return surfaceResult([["cli", 3, [[0, 2e9, 0, 0, 0, 1500]]]]);
    }),
  );

  const client = newClient();
  const { result } = renderHook(() => useSurface({ response, metric: "spend", basis: "total" }), {
    wrapper: wrapperFor(client),
  });

  await waitFor(() => expect(result.current.status).toBe("success"));

  expect(captured).toHaveLength(1);
  const [sent] = captured;
  expect(sent?.range_start).toBe("2026-11-01T07:00:00Z");
  expect(sent?.range_end).toBe("2026-11-01T20:00:00Z");
  expect(sent?.query.source).toBe("sql");
  if (sent?.query.source === "sql") {
    expect(sent.query.sql).toContain("FROM llm_usage_lines AS l");
    const sql = sent.query.sql.replaceAll(/\s+/gu, " ");
    expect(sql).toContain("WITH active_sessions AS ( SELECT session_id FROM core_llm_call_line");
    expect(sql).toContain("ts >= fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_from'))");
    expect(sql).toContain("ts < fromUnixTimestamp64Nano(toInt64(getSetting('SQL_scry_to'))");
    expect(sql).toContain(
      "SELECT event_id, any(entrypoint) AS surface FROM core_session WHERE event_id IN active_sessions GROUP BY event_id",
    );
    expect(sql).toContain(
      "FROM core_session_orchestrator WHERE session_id IN active_sessions GROUP BY session_id",
    );
    expect(sent.query.sql).toContain("ON s.event_id = l.session_id");
    expect(sent.query.sql).toContain("ON o.session_id = l.session_id");
    expect(sent.query.sql).toContain("coalesce(nullIf(o.launcher, ''), s.surface, '') AS surface");
    expect(sent.query.parameters).toEqual([
      {
        name: "bucket_starts",
        type: "Array(Int64)",
        value: `[${starts.map((start) => Date.parse(start)).join(",")}]`,
        default: "[]",
      },
    ]);
  }
  expect(result.current.data).toEqual([{ id: "CLI", name: "CLI", values: [2, 0, 0], overall: 2 }]);
});

test("reuses one read across spend bases and new tokens with accurate display units", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T08:00:00Z",
    starts: ["2026-11-03T00:00:00Z", "2026-11-03T04:00:00Z"],
  });

  let requests = 0;
  server.use(
    getRunQueryMockHandler(() => {
      requests += 1;
      return surfaceResult([
        [
          "cli",
          2,
          [
            [0, 1e9, 2e9, 10e9, 5e9, 4_000],
            [1, 3e9, 0, 20e9, 0, 6_000],
          ],
        ],
        [
          "cursor",
          2,
          [
            [0, 0, 0, 50e9, 0, 90_000],
            [1, 0, 0, 25e9, 0, 10_000],
          ],
        ],
      ]);
    }),
  );

  const initialProps: { metric: "spend" | "tokens"; basis: SpendBasis } = {
    metric: "spend",
    basis: "total",
  };
  const client = newClient();
  const { result, rerender } = renderHook(
    ({ metric, basis }: { metric: "spend" | "tokens"; basis: SpendBasis }) =>
      useSurface({ response, metric, basis }),
    {
      initialProps,
      wrapper: wrapperFor(client),
    },
  );

  await waitFor(() => expect(result.current.status).toBe("success"));
  expect(requests).toBe(1);
  expect(result.current.data).toEqual([
    { id: "Cursor", name: "Cursor", values: [50, 25], overall: 75 },
    { id: "CLI", name: "CLI", values: [18, 23], overall: 41 },
  ]);

  // Switching to "spent" keeps only metered + overflow and drops cursor ($0 spent) without refetching.
  rerender({ metric: "spend", basis: "spent" });
  expect(requests).toBe(1);
  expect(result.current.data).toEqual([{ id: "CLI", name: "CLI", values: [3, 3], overall: 6 }]);

  // Switching to "plan_value" keeps only included dollars without refetching.
  rerender({ metric: "spend", basis: "plan_value" });
  expect(requests).toBe(1);
  expect(result.current.data).toEqual([
    { id: "Cursor", name: "Cursor", values: [50, 25], overall: 75 },
    { id: "CLI", name: "CLI", values: [10, 20], overall: 30 },
  ]);

  // Switching to "tokens" reads raw new-token counts from the same cached read.
  rerender({ metric: "tokens", basis: "spent" });
  expect(requests).toBe(1);
  expect(result.current.data).toEqual([
    { id: "Cursor", name: "Cursor", values: [90_000, 10_000], overall: 100_000 },
    { id: "CLI", name: "CLI", values: [4_000, 6_000], overall: 10_000 },
  ]);
});

test("collapses T3 Code and t3-code into T3 Code and preserves missing entrypoints as Unknown", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T08:00:00Z",
    starts: ["2026-11-03T00:00:00Z", "2026-11-03T04:00:00Z"],
  });

  server.use(
    getRunQueryMockHandler(() =>
      surfaceResult([
        ["T3 Code", 2, [[0, 4e9, 0, 0, 0, 100]]],
        [
          "t3-code",
          2,
          [
            [0, 1e9, 0, 0, 0, 50],
            [1, 3e9, 0, 0, 0, 250],
          ],
        ],
        ["", 2, [[0, 2e9, 0, 0, 0, 80]]],
        [null, 2, [[1, 5e9, 0, 0, 0, 120]]],
      ]),
    ),
  );

  const client = newClient();
  const { result } = renderHook(() => useSurface({ response, metric: "spend", basis: "total" }), {
    wrapper: wrapperFor(client),
  });

  await waitFor(() => expect(result.current.status).toBe("success"));
  expect(result.current.data).toEqual([
    { id: "T3 Code", name: "T3 Code", values: [5, 3], overall: 8 },
    { id: "", name: "Unknown", values: [2, 5], overall: 7 },
  ]);
});

test("custom entrypoints with the same display name keep separate spend and tokens", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T04:00:00Z",
    starts: ["2026-11-03T00:00:00Z"],
  });
  server.use(
    getRunQueryMockHandler(() =>
      surfaceResult([
        ["build-agent", 1, [[0, 9e9, 0, 0, 0, 100]]],
        ["build_agent", 1, [[0, 3e9, 0, 0, 0, 200]]],
      ]),
    ),
  );
  const initialProps: { metric: "spend" | "tokens" } = { metric: "spend" };
  const { result, rerender } = renderHook(
    ({ metric }) => useSurface({ response, metric, basis: "total" }),
    { wrapper: wrapperFor(newClient()), initialProps },
  );
  await waitFor(() => expect(result.current.status).toBe("success"));
  const spend = result.current.data ?? [];
  expect(spend.map(({ name, overall }) => [name, overall])).toEqual([
    ["Build agent (build-agent)", 9],
    ["Build agent (build_agent)", 3],
  ]);
  expect(spend[0]?.id).not.toBe(spend[1]?.id);
  rerender({ metric: "tokens" });
  expect(result.current.data?.map(({ id, overall }) => [id, overall])).toEqual([
    [spend[1]?.id, 200],
    [spend[0]?.id, 100],
  ]);
});

test("a custom launcher named after a built-in keeps its own totals and selection", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T04:00:00Z",
    starts: ["2026-11-03T00:00:00Z"],
  });
  let includeBuiltin = false;
  server.use(
    getRunQueryMockHandler(() => {
      const rows: Array<[string, number, SurfacePointTuple[]]> = [
        ["SDK Python", 1, [[0, 3e9, 0, 0, 0, 200]]],
      ];
      if (includeBuiltin) rows.push(["sdk-py", 1, [[0, 9e9, 0, 0, 0, 100]]]);
      return surfaceResult(rows);
    }),
  );
  const initialProps: { metric: "spend" | "tokens" } = { metric: "spend" };
  const { result, rerender } = renderHook(
    ({ metric }) => useSurface({ response, metric, basis: "total" }),
    { wrapper: wrapperFor(newClient()), initialProps },
  );
  await waitFor(() => expect(result.current.status).toBe("success"));
  const selected = result.current.data?.[0]?.id;
  includeBuiltin = true;
  const both = await result.current.refetch();
  expect(both.data?.map(({ name, overall }) => [name, overall])).toEqual([
    ["SDK Python (sdk-py)", 9],
    ["SDK Python", 3],
  ]);
  expect(both.data?.[0]?.id).not.toBe(selected);
  rerender({ metric: "tokens" });
  expect(result.current.data?.map(({ id, overall }) => [id, overall])).toEqual([
    [selected, 200],
    [both.data?.[0]?.id, 100],
  ]);
});

test("only other visible launchers can require a suffix", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T04:00:00Z",
    starts: ["2026-11-03T00:00:00Z"],
  });
  server.use(
    getRunQueryMockHandler(() =>
      surfaceResult([
        ["build-agent", 1, [[0, 9e9, 0, 0, 0, 90]]],
        ["build_agent", 1, [[0, 0, 0, 1e9, 0, 80]]],
        ["cli", 1, [[0, 5e9, 0, 0, 0, 50]]],
        ["web", 1, [[0, 4e9, 0, 0, 0, 40]]],
        ["desktop", 1, [[0, 3e9, 0, 0, 0, 30]]],
        ["cursor", 1, [[0, 2e9, 0, 0, 0, 20]]],
      ]),
    ),
  );
  const initialProps: { metric: "spend" | "tokens"; basis: SpendBasis } = {
    metric: "spend",
    basis: "spent",
  };
  const { result, rerender } = renderHook(
    ({ metric, basis }) => useSurface({ response, metric, basis }),
    { wrapper: wrapperFor(newClient()), initialProps },
  );
  await waitFor(() => expect(result.current.status).toBe("success"));
  const lead = { id: "build-agent", name: "Build agent", overall: 9 };
  expect(result.current.data?.[0]).toMatchObject(lead);
  expect(result.current.data).toHaveLength(5);
  rerender({ metric: "spend", basis: "total" });
  expect(result.current.data?.[0]).toMatchObject(lead);
  expect(result.current.data?.at(-1)).toMatchObject({ name: "Other", overall: 1 });
  rerender({ metric: "tokens", basis: "total" });
  expect(result.current.data?.slice(0, 2).map((line) => line.name)).toEqual([
    "Build agent (build-agent)",
    "Build agent (build_agent)",
  ]);
});

test("merged launcher aliases use the same suffix in either query order", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T04:00:00Z",
    starts: ["2026-11-03T00:00:00Z"],
  });
  const rows: Array<[string, number, SurfacePointTuple[]]> = [
    ["sdk-py", 1, [[0, 4e9, 0, 0, 0, 20]]],
    ["SDK_PY", 1, [[0, 5e9, 0, 0, 0, 10]]],
    ["SDK Python", 1, [[0, 3e9, 0, 0, 0, 15]]],
  ];
  let reversed = false;
  server.use(getRunQueryMockHandler(() => surfaceResult(reversed ? rows.toReversed() : rows)));
  const { result } = renderHook(() => useSurface({ response, metric: "spend", basis: "total" }), {
    wrapper: wrapperFor(newClient()),
  });
  await waitFor(() => expect(result.current.status).toBe("success"));
  const first = result.current.data;
  expect(first?.[0]).toMatchObject({ name: "SDK Python (sdk-py)", overall: 9 });
  reversed = true;
  expect((await result.current.refetch()).data).toEqual(first);

  rows.push(["SDK Python (sdk-py)", 1, [[0, 1e9, 0, 0, 0, 5]]]);
  const literal = await result.current.refetch();
  expect(new Set(literal.data?.map((line) => line.name)).size).toBe(3);
  expect(literal.data?.map((line) => line.overall)).toEqual([9, 3, 1]);
});

test("a launcher keeps its own key as other launchers enter and leave the range", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T04:00:00Z",
    starts: ["2026-11-03T00:00:00Z"],
  });
  let surfaces = ["build-agent"];
  server.use(
    getRunQueryMockHandler(() =>
      surfaceResult(surfaces.map((surface) => [surface, 1, [[0, 1e9, 0, 0, 0, 1]]])),
    ),
  );
  const { result } = renderHook(() => useSurface({ response, metric: "spend", basis: "total" }), {
    wrapper: wrapperFor(newClient()),
  });
  await waitFor(() => expect(result.current.status).toBe("success"));
  const selected = result.current.data?.[0]?.id;
  expect(selected).toBe("build-agent");
  surfaces = ["build_agent", "build-agent"];
  const both = await result.current.refetch();
  expect(both.data?.find((line) => line.id === selected)?.name).toBe("Build agent (build-agent)");
  surfaces = ["build_agent"];
  const replacement = await result.current.refetch();
  expect(replacement.data?.map((line) => line.id)).toEqual(["build_agent"]);
});

test("bounds named surfaces to five plus Other while keeping Unknown separate", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T08:00:00Z",
    starts: ["2026-11-03T00:00:00Z", "2026-11-03T04:00:00Z"],
  });

  server.use(
    getRunQueryMockHandler(() =>
      surfaceResult([
        ["cli", 2, [[0, 70e9, 0, 0, 0, 700]]],
        ["T3 Code", 2, [[0, 60e9, 0, 0, 0, 600]]],
        ["cursor", 2, [[1, 50e9, 0, 0, 0, 500]]],
        ["vscode", 2, [[0, 40e9, 0, 0, 0, 400]]],
        ["sdk-cli", 2, [[1, 30e9, 0, 0, 0, 300]]],
        ["exec", 2, [[0, 20e9, 0, 0, 0, 200]]],
        ["desktop", 2, [[1, 10e9, 0, 0, 0, 100]]],
        ["", 2, [[0, 5e9, 0, 0, 0, 50]]],
      ]),
    ),
  );

  const client = newClient();
  const { result } = renderHook(() => useSurface({ response, metric: "spend", basis: "total" }), {
    wrapper: wrapperFor(client),
  });

  await waitFor(() => expect(result.current.status).toBe("success"));
  expect(result.current.data).toEqual([
    { id: "CLI", name: "CLI", values: [70, 0], overall: 70 },
    { id: "T3 Code", name: "T3 Code", values: [60, 0], overall: 60 },
    { id: "Cursor", name: "Cursor", values: [0, 50], overall: 50 },
    { id: "VS Code", name: "VS Code", values: [40, 0], overall: 40 },
    { id: "SDK CLI", name: "SDK CLI", values: [0, 30], overall: 30 },
    { id: "", name: "Unknown", values: [5, 0], overall: 5 },
    { id: "\u0000other", name: "Other", values: [20, 10], overall: 30 },
  ]);
});

test("reported Unknown and Other stay distinct from missing and folded surfaces", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T04:00:00Z",
    starts: ["2026-11-03T00:00:00Z"],
  });
  server.use(
    getRunQueryMockHandler(() =>
      surfaceResult([
        ["unknown", 1, [[0, 0, 0, 0, 0, 80]]],
        ["other", 1, [[0, 0, 0, 0, 0, 70]]],
        ["cli", 1, [[0, 0, 0, 0, 0, 60]]],
        ["cursor", 1, [[0, 0, 0, 0, 0, 50]]],
        ["desktop", 1, [[0, 0, 0, 0, 0, 40]]],
        [null, 1, [[0, 0, 0, 0, 0, 30]]],
        ["exec", 1, [[0, 0, 0, 0, 0, 20]]],
        ["web", 1, [[0, 0, 0, 0, 0, 15]]],
      ]),
    ),
  );
  const { result } = renderHook(() => useSurface({ response, metric: "tokens", basis: "total" }), {
    wrapper: wrapperFor(newClient()),
  });

  await waitFor(() => expect(result.current.status).toBe("success"));
  expect(result.current.data?.map(({ id, name, overall }) => [id, name, overall])).toEqual([
    ["Unknown", "Via “Unknown”", 80],
    ["Other", "Via “Other”", 70],
    ["CLI", "CLI", 60],
    ["Cursor", "Cursor", 50],
    ["Desktop", "Desktop", 40],
    ["", "Unknown", 30],
    ["\u0000other", "Other", 35],
  ]);
});

test("formats harness surface aliases and keeps blank entrypoints as Unknown", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T08:00:00Z",
    starts: ["2026-11-03T00:00:00Z", "2026-11-03T04:00:00Z"],
  });

  server.use(
    getRunQueryMockHandler(() =>
      surfaceResult([
        ["codex_cli_rs", 2, [[0, 30e9, 0, 0, 0, 300]]],
        ["codex-tui", 2, [[0, 20e9, 0, 0, 0, 200]]],
        ["claude-vscode", 2, [[1, 15e9, 0, 0, 0, 150]]],
        ["sdk-ts", 2, [[1, 10e9, 0, 0, 0, 100]]],
        ["   ", 2, [[0, 5e9, 0, 0, 0, 50]]],
      ]),
    ),
  );

  const client = newClient();
  const { result } = renderHook(() => useSurface({ response, metric: "spend", basis: "total" }), {
    wrapper: wrapperFor(client),
  });

  await waitFor(() => expect(result.current.status).toBe("success"));
  expect(result.current.data).toEqual([
    { id: "Codex CLI", name: "Codex CLI", values: [30, 0], overall: 30 },
    { id: "Codex TUI", name: "Codex TUI", values: [20, 0], overall: 20 },
    { id: "Claude VS Code", name: "Claude VS Code", values: [0, 15], overall: 15 },
    { id: "SDK TS", name: "SDK TS", values: [0, 10], overall: 10 },
    { id: "", name: "Unknown", values: [5, 0], overall: 5 },
  ]);
});

test("fails the query when ClickHouse reports a truncated answer", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T04:00:00Z",
    starts: ["2026-11-03T00:00:00Z"],
  });

  server.use(
    getRunQueryMockHandler(() =>
      surfaceResult([["cli", 1, [[0, 1e9, 0, 0, 0, 100]]]], { isTruncated: true }),
    ),
  );

  const client = newClient();
  const { result } = renderHook(() => useSurface({ response, metric: "spend", basis: "total" }), {
    wrapper: wrapperFor(client),
  });

  await waitFor(() => expect(result.current.status).toBe("error"));
  expect(result.current.data).toBeUndefined();
  expect(result.current.error).toBeInstanceOf(Error);
  expect(result.current.error instanceof Error ? result.current.error.message : "").toContain(
    "truncated",
  );
});

test("fails the query on unexpected columns or out-of-range bucket indices", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T04:00:00Z",
    starts: ["2026-11-03T00:00:00Z"],
  });

  server.use(getRunQueryMockHandler(() => surfaceResult([["cli", 1, [[2, 1e9, 0, 0, 0, 100]]]])));

  const client = newClient();
  const { result } = renderHook(() => useSurface({ response, metric: "spend", basis: "total" }), {
    wrapper: wrapperFor(client),
  });

  await waitFor(() => expect(result.current.status).toBe("error"));
  expect(result.current.data).toBeUndefined();

  server.use(getRunQueryMockHandler(() => surfaceResult([], { columns: ["wrong", "columns"] })));
  const second = renderHook(() => useSurface({ response, metric: "spend", basis: "total" }), {
    wrapper: wrapperFor(newClient()),
  });

  await waitFor(() => expect(second.result.current.status).toBe("error"));
  expect(second.result.current.data).toBeUndefined();

  server.use(getRunQueryMockHandler(() => surfaceResult([["cli", 3, [[0, 1e9, 0, 0, 0, 100]]]])));
  const third = renderHook(() => useSurface({ response, metric: "spend", basis: "total" }), {
    wrapper: wrapperFor(newClient()),
  });

  await waitFor(() => expect(third.result.current.status).toBe("error"));
  expect(third.result.current.data).toBeUndefined();
});

test("fetches again when the response range or bucket boundaries change", async () => {
  const first = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T04:00:00Z",
    starts: ["2026-11-03T00:00:00Z"],
  });
  const second = bucketedResponse({
    from: "2026-11-04T00:00:00Z",
    to: "2026-11-04T08:00:00Z",
    starts: ["2026-11-04T00:00:00Z", "2026-11-04T04:00:00Z"],
  });

  let requests = 0;
  server.use(
    getRunQueryMockHandler(async ({ request }) => {
      requests += 1;
      const body: QueryRequest = await request.json();
      if (body.range_start === first.from) {
        return surfaceResult([["cli", 1, [[0, 2e9, 0, 0, 0, 200]]]]);
      }
      return surfaceResult([["T3 Code", 2, [[1, 9e9, 0, 0, 0, 900]]]]);
    }),
  );

  const client = newClient();
  const { result, rerender } = renderHook(
    ({ response }: { response: MetricResponseOutput | undefined }) =>
      useSurface({ response, metric: "spend", basis: "total" }),
    { initialProps: { response: first }, wrapper: wrapperFor(client) },
  );

  await waitFor(() => expect(result.current.status).toBe("success"));
  expect(requests).toBe(1);
  expect(result.current.data).toEqual([{ id: "CLI", name: "CLI", values: [2], overall: 2 }]);

  rerender({ response: second });
  await waitFor(() =>
    expect(result.current.data).toEqual([
      { id: "T3 Code", name: "T3 Code", values: [0, 9], overall: 9 },
    ]),
  );
  expect(requests).toBe(2);
});

test("returns empty series without a network request when response has zero buckets", async () => {
  const response = bucketedResponse({
    from: "2026-11-03T00:00:00Z",
    to: "2026-11-03T08:00:00Z",
    starts: [],
  });

  let requests = 0;
  server.use(
    getRunQueryMockHandler(() => {
      requests += 1;
      return surfaceResult([]);
    }),
  );

  const client = newClient();
  const { result } = renderHook(() => useSurface({ response, metric: "spend", basis: "spent" }), {
    wrapper: wrapperFor(client),
  });

  await waitFor(() => expect(result.current.status).toBe("success"));
  expect(requests).toBe(0);
  expect(result.current.data).toEqual([]);
});
