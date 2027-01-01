import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import { getMetricUrl } from "@scry/api/endpoints/metrics/metrics";
import {
  getListAlertsMockHandler,
  getListMonitorsMockHandler,
} from "@scry/api/endpoints/monitors/monitors.msw";
import {
  getHistoryImportMockHandler,
  getLagMockHandler,
  getReplaysMockHandler,
} from "@scry/api/endpoints/pipeline/pipeline.msw";
import type {
  MetricResponse,
  PipelineLag,
  StreamFreshness,
  StreamRole,
  TableReadError,
} from "@scry/api/model";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import { cleanup, configure, fireEvent, render, screen, within } from "@testing-library/react";
import { setupServer } from "msw/node";
import { HttpResponse, http } from "msw";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { holdAnswer } from "#/hold-answer";
import { getRouter } from "#/router";

// happy-dom has no canvas, so the chart engine mounts charts that draw nothing.
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockReturnValue({
  setOption: () => undefined,
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

const server = setupServer();

// Each test renders the whole app and loads the page's chunk, which takes seconds on a busy machine.
const RENDER_TIMEOUT = { timeout: 20_000 };
configure({ asyncUtilTimeout: 15_000 });

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

const MINUTE_MS = 60_000;
const BUCKET_MS = 4 * 60 * MINUTE_MS;

/** One series of `pipeline.record_outcomes`: its dimensions by name, and its records per bucket. */
interface SyntheticOutcome {
  readonly dimensions: Readonly<Record<string, string | null>>;
  readonly records: readonly number[];
}

/**
 * One stream's records of `outcome` from `version`, per bucket; a connector's harness is its
 * stream's owner, as the metric names it.
 */
function outcome(
  { harness, stream, version }: { harness?: string; stream: string; version?: string },
  name: string,
  records: readonly number[],
): SyntheticOutcome {
  return {
    dimensions: {
      ...(harness === undefined ? {} : { harness }),
      ...(version === undefined ? {} : { harness_version: version }),
      stream,
      outcome: name,
    },
    records,
  };
}

/** Each harness stream's role, as the lag gives it. A connector's stream has none. */
const ROLES: ReadonlyMap<string, StreamRole> = new Map([
  ["antigravity.transcript", "session_log"],
  ["antigravity.metadata", "custom"],
  ["claude-code.hook", "hooks"],
  ["claude-code.otel", "otel"],
  ["claude-code.quota", "custom"],
  ["claude-code.transcript", "session_log"],
  ["codex.hook", "hooks"],
  ["codex.otel", "otel"],
  ["codex.rollout", "session_log"],
  ["grok-build.otel", "otel"],
  ["grok-build.updates", "session_log"],
  ["grok-build.sdk", "custom"],
]);

/** A stream's newest raw row, `minutes` ago, with its role. */
function newestRow(stream: string, minutes: number): StreamFreshness {
  return {
    stream,
    newest: new Date(Date.now() - minutes * MINUTE_MS).toISOString(),
    role: ROLES.get(stream) ?? null,
  };
}

const TRANSCRIPT = { harness: "claude-code", stream: "claude-code.transcript", version: "2.1.318" };
const OTEL = { harness: "claude-code", stream: "claude-code.otel", version: "2.1.99" };
const ROLLOUT = { harness: "codex", stream: "codex.rollout", version: "0.166.0" };
const PROXY = { harness: "synthetic-proxy", stream: "synthetic-proxy.requests" };

/**
 * Claude Code's transcripts work, its OTel logs stopped 40 minutes ago while its transcripts went
 * on, and its hooks have sent nothing; Codex's rollouts lost records; a connector works.
 */
const OUTCOMES: readonly SyntheticOutcome[] = [
  outcome(TRANSCRIPT, "mapped", [10, 10, 10]),
  outcome(OTEL, "mapped", [5, 0, 0]),
  outcome(ROLLOUT, "mapped", [3, 3, 3]),
  outcome(ROLLOUT, "unmapped", [0, 2, 0]),
  outcome(ROLLOUT, "malformed", [0, 0, 1]),
  outcome(PROXY, "mapped", [4, 4, 4]),
];
const QUIET_OTEL = newestRow("claude-code.otel", 40);
const FRESHNESS: readonly StreamFreshness[] = [
  newestRow("claude-code.transcript", 1),
  QUIET_OTEL,
  newestRow("claude-code.hook", 2),
  newestRow("codex.rollout", 1),
  // A connector's store keeps its own pace, so its age is never weighed against another's.
  newestRow("synthetic-proxy.requests", 180),
];

/**
 * Answers `pipeline.record_outcomes` from `outcomes`, summed over the dimensions a read leaves
 * out, to reads spanning at least `minSpanMs` and with none to shorter ones, every other metric
 * with no series, and the lag with `freshness` and `freshnessErrors`.
 */
function serveSources(
  outcomes: readonly SyntheticOutcome[],
  freshness: readonly StreamFreshness[],
  {
    lagRows = 0,
    freshnessErrors = [],
    minSpanMs = 0,
    sourcePageSize = 1000,
    sourceFailure = () => false,
    sourceAnswer,
    normalizerInputs = [],
    cursors = [],
    onSourceRead = () => undefined,
  }: {
    lagRows?: number;
    freshnessErrors?: TableReadError[];
    minSpanMs?: number;
    sourcePageSize?: number;
    sourceFailure?: (search: URLSearchParams) => boolean;
    sourceAnswer?: Promise<void>;
    normalizerInputs?: PipelineLag["normalizer_inputs"];
    cursors?: PipelineLag["cursors"];
    onSourceRead?: (search: URLSearchParams) => void;
  } = {},
) {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getListAlertsMockHandler({ alerts: [] }),
    getListMonitorsMockHandler({ monitors: [] }),
    getReplaysMockHandler({ items: [], next_page_token: null }),
    getLagMockHandler({
      lag_rows: lagRows,
      cursors,
      normalizer_inputs: normalizerInputs,
      settle_loops: [],
      freshness: [...freshness],
      freshness_errors: freshnessErrors,
      replays: [],
      counting_start: "2020-01-01T00:00:00Z",
    }),
    getMetricMockHandler(async ({ params, request }) => {
      const search = new URL(request.url).searchParams;
      const from = search.get("from") ?? "";
      const to = search.get("to") ?? "";
      const isBucketed = search.has("bucket");
      const isServed = Date.parse(to) - Date.parse(from) >= minSpanMs;
      const dimensions = search.getAll("group_by").filter((name) => name !== "");
      const selectedStream = search
        .getAll("filter")
        .find((filter) => filter.startsWith("stream:"))
        ?.slice("stream:".length);
      if (selectedStream !== undefined) {
        onSourceRead(search);
        await sourceAnswer;
      }
      const kept = new Map<string, { dimensions: Array<string | null>; records: number[] }>();
      const served = params.metricId === "pipeline.record_outcomes" && isServed ? outcomes : [];
      for (const one of served) {
        if (selectedStream !== undefined && one.dimensions["stream"] !== selectedStream) continue;
        const values = dimensions.map((name) => one.dimensions[name] ?? null);
        const key = JSON.stringify(values);
        const sums = kept.get(key)?.records ?? [];
        kept.set(key, {
          dimensions: values,
          records: one.records.map((count, index) => (sums[index] ?? 0) + count),
        });
      }
      const groups = [...kept.values()];
      const pageStart = Number(search.get("page_token") ?? "0");
      const pageEnd = selectedStream === undefined ? groups.length : pageStart + sourcePageSize;
      return {
        metric: params.metricId,
        from,
        to,
        bucket: isBucketed ? { count: 4, unit: "hour", time_zone: "UTC" } : null,
        dimensions,
        values: [
          {
            name: "records",
            description: "",
            unit: "count",
            is_additive: true,
            empty_bucket: "zero",
          },
        ],
        series: groups.slice(pageStart, pageEnd).map((series) => ({
          dimensions: series.dimensions,
          // A total is one point over the range; buckets start 4 hours apart, on the 4-hour
          // boundaries the API cuts at.
          points: isBucketed
            ? series.records.map((count, index) => ({
                start: new Date(
                  (Math.floor(Date.parse(from) / BUCKET_MS) + index) * BUCKET_MS,
                ).toISOString(),
                samples: count,
                values: [count],
              }))
            : [
                {
                  start: from,
                  samples: 1,
                  values: [series.records.reduce((sum, count) => sum + count, 0)],
                },
              ],
        })),
        next_page_token: pageEnd < groups.length ? String(pageEnd) : null,
      } satisfies MetricResponse;
    }),
  );
  const metricPath = new URL(
    getMetricUrl("pipeline.record_outcomes", { from: "", to: "" }),
    "http://localhost",
  ).pathname;
  server.use(
    http.get(`*${metricPath}`, async ({ request }) => {
      const search = new URL(request.url).searchParams;
      if (search.has("filter") && sourceFailure(search)) {
        await sourceAnswer;
        return HttpResponse.json({ title: "Source counts unavailable" }, { status: 503 });
      }
      return undefined;
    }),
  );
}

/** Renders the app at `path`. */
function renderAt(path: string) {
  const router = getRouter();
  router.update({ ...router.options, history: createMemoryHistory({ initialEntries: [path] }) });
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={router} />, { container: document });
}

/** The Sources panel, once its rows load. */
async function findSources(): Promise<HTMLElement> {
  const section = (await screen.findByRole("heading", { name: "Sources" })).closest("section");
  if (section === null) throw new Error("cannot find the Sources panel");
  await within(section).findByRole("table");
  return section;
}

/** The stream a source link names: its label's id in brackets, or the label itself when it is one. */
function linkedStream(element: HTMLElement): string | null {
  const label = within(element).queryByRole("link")?.getAttribute("aria-label");
  if (label === undefined || label === null) return null;
  return /\(([^)]+)\)$/u.exec(label)?.[1] ?? label;
}

/** The cells of a source link or harness fold row, independent of its readable display name. */
function rowCells(panel: HTMLElement, name: string): Array<string | null> {
  const row = within(panel)
    .getAllByRole("row")
    .find(
      (candidate) =>
        within(candidate)
          .queryAllByRole("cell")
          .some((cell) => linkedStream(cell) === name) ||
        within(candidate).queryByRole("button", { name }) !== null,
    );
  if (row === undefined) throw new Error(`cannot find the row of ${name}`);
  return within(row)
    .getAllByRole("cell")
    .map((cell) => linkedStream(cell) ?? cell.textContent);
}

test(
  "Antigravity labels both source links with their role and stream id",
  RENDER_TIMEOUT,
  async () => {
    const harness = "antigravity";
    const streams = ["antigravity.transcript", "antigravity.metadata"];
    serveSources(
      streams.map((stream) => outcome({ harness, stream }, "mapped", [1])),
      streams.map((stream) => newestRow(stream, 1)),
    );
    renderAt("/settings/pipeline?tab=sources");
    const sources = within(await findSources());
    const group = sources.getByRole("button", { name: "Antigravity" });
    if (group.getAttribute("aria-expanded") === "false") fireEvent.click(group);
    for (const name of [
      "Transcripts (antigravity.transcript)",
      "Metadata (antigravity.metadata)",
    ]) {
      expect(sources.getByRole("link", { name })).toBeDefined();
    }
  },
);

test(
  "checks each stream: lost records, not received in a while, listening and working",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS);
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    // Source, check, last received, records, 7 days, version.
    expect(rowCells(sources, "claude-code.transcript")).toEqual([
      "claude-code.transcript",
      "Working",
      "1 min ago",
      "30",
      "",
      "2.1.318",
    ]);
    // 39 minutes behind the transcripts, past the 15 a source may trail its harness's newest.
    expect(rowCells(sources, "claude-code.otel").slice(0, 4)).toEqual([
      "claude-code.otel",
      "Not received in a while",
      "40 min ago",
      "5",
    ]);
    expect(rowCells(sources, "claude-code.hook").slice(0, 4)).toEqual([
      "claude-code.hook",
      "Listening",
      "2 min ago",
      "0",
    ]);
    expect(rowCells(sources, "codex.rollout").slice(0, 2)).toEqual([
      "codex.rollout",
      "2 unmapped, 1 malformed",
    ]);
    // The harness's newest version by its numbers, and its streams' records together.
    const claude = rowCells(sources, "Claude Code");
    expect(claude[3]).toBe("35");
    expect(claude[5]).toBe("2.1.318");
    expect(claude[1]).toContain("claude-code.otel: Not received in a while");
  },
);

test(
  "opens a row holding a problem folded out, and folds a row in or out when its name is clicked",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS);
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    const connectors = within(sources).getByRole("button", { name: "Connectors" });
    expect(connectors.getAttribute("aria-expanded")).toBe("false");
    expect(within(sources).queryByRole("link", { name: "synthetic-proxy.requests" })).toBeNull();
    fireEvent.click(connectors);
    // A connector's old row isn't weighed against another source.
    expect(rowCells(sources, "synthetic-proxy.requests")[1]).toBe("Working");

    const claude = within(sources).getByRole("button", { name: "Claude Code" });
    expect(claude.getAttribute("aria-expanded")).toBe("true");
    fireEvent.click(claude);
    expect(claude.getAttribute("aria-expanded")).toBe("false");
    expect(
      within(sources).queryByRole("link", { name: "Transcripts (claude-code.transcript)" }),
    ).toBeNull();
  },
);

test(
  "opens Sources with no tab in the URL and names its sources with a problem in the bar and header",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS);
    renderAt("/settings/pipeline");

    const bar = await screen.findByRole("navigation", { name: "Pipeline health tabs" });
    const tab = await within(bar).findByRole("link", { name: /^Sources 2 of 5 sources$/u });
    // A warning wears the triangle; the label alone names the state.
    expect(tab.querySelector("svg.lucide-triangle-alert")).not.toBeNull();
    const sources = await findSources();
    expect(tab.getAttribute("aria-current")).toBe("page");
    expect(
      within(sources).getByText(
        "2 harnesses and 1 connector: 1 source loses records, 1 not received in a while, 1 listening",
      ),
    ).toBeTruthy();
    fireEvent.click(within(sources).getByRole("button", { name: "About sources" }));
    expect(
      await screen.findByText(/^Sources group by harness and stream, since scry doesn't yet/u),
    ).toBeTruthy();
  },
);

test(
  "counts each connector once in the header, whatever its streams, and not records that name none",
  RENDER_TIMEOUT,
  async () => {
    serveSources(
      [
        ...OUTCOMES,
        outcome({ ...PROXY, stream: "synthetic-proxy.errors" }, "mapped", [1, 1, 1]),
        { dimensions: { outcome: "mapped" }, records: [1, 1, 1] },
      ],
      FRESHNESS,
    );
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    expect(
      within(sources).getByText(
        "2 harnesses and 1 connector: 1 source loses records, 1 not received in a while, 1 listening",
      ),
    ).toBeTruthy();
  },
);

test("says no records yet when no source has sent any", RENDER_TIMEOUT, async () => {
  serveSources([], []);
  renderAt("/settings/pipeline?tab=sources");

  const section = (await screen.findByRole("heading", { name: "Sources" })).closest("section");
  if (section === null) throw new Error("cannot find the Sources panel");
  expect(await within(section).findByText("No records yet")).toBeTruthy();
});

test(
  "doesn't call a quota stream not received while its harness's transcripts flow",
  RENDER_TIMEOUT,
  async () => {
    // Polled hourly, so its newest row is 40 minutes behind the transcripts' as a matter of course.
    serveSources(OUTCOMES, [...FRESHNESS, newestRow("claude-code.quota", 40)]);
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    expect(rowCells(sources, "claude-code.quota").slice(0, 3)).toEqual([
      "claude-code.quota",
      "Listening",
      "40 min ago",
    ]);
    // The OTel logs, which flow as Claude Code works, still read as not received.
    expect(rowCells(sources, "claude-code.otel")[1]).toBe("Not received in a while");
  },
);

test(
  "doesn't call a harness's streams not received while only its custom source goes on",
  RENDER_TIMEOUT,
  async () => {
    // Claude Code went unused for 20 minutes, while its quota poll still ran a minute ago.
    serveSources(OUTCOMES, [
      newestRow("claude-code.transcript", 20),
      newestRow("claude-code.otel", 21),
      newestRow("claude-code.hook", 22),
      newestRow("claude-code.quota", 1),
    ]);
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    // Nothing wrong, so its row opens folded.
    const claude = within(sources).getByRole("button", { name: "Claude Code" });
    expect(claude.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(claude);
    expect(rowCells(sources, "claude-code.transcript")[1]).toBe("Working");
    expect(rowCells(sources, "claude-code.otel")[1]).toBe("Working");
    expect(rowCells(sources, "claude-code.hook")[1]).toBe("Listening");
  },
);

test(
  "judges a harness's streams against its session log, not its OTel metrics or hooks",
  RENDER_TIMEOUT,
  async () => {
    // Codex processes that start without a session sent OTel metrics a minute ago, and a session
    // that kept no rollout ran its hooks 2 hours ago; the last rollout line is 10 hours old.
    serveSources(
      [outcome(ROLLOUT, "mapped", [3, 3, 3])],
      [newestRow("codex.otel", 1), newestRow("codex.hook", 120), newestRow("codex.rollout", 600)],
    );
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    // Nothing wrong, so its row opens folded.
    const codex = within(sources).getByRole("button", { name: "Codex" });
    expect(codex.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(codex);
    expect(rowCells(sources, "codex.rollout")[1]).toBe("Working");
    expect(rowCells(sources, "codex.hook")[1]).toBe("Listening");
    expect(rowCells(sources, "codex.otel")[1]).toBe("Listening");
  },
);

test(
  "groups the transcript, OTel events and SDK run ledger under Grok Build",
  RENDER_TIMEOUT,
  async () => {
    serveSources(
      [outcome({ harness: "grok-build", stream: "grok-build.updates" }, "mapped", [3, 2, 1])],
      [
        newestRow("grok-build.updates", 1),
        newestRow("grok-build.otel", 1),
        newestRow("grok-build.sdk", 60),
      ],
    );
    renderAt("/settings/pipeline?tab=sources");
    const sources = within(await findSources());
    fireEvent.click(sources.getByRole("button", { name: "Grok Build" }));
    for (const name of [
      "Transcripts (grok-build.updates)",
      "OTel (grok-build.otel)",
      "SDK run ledger (grok-build.sdk)",
    ]) {
      expect(sources.getByRole("link", { name })).toBeDefined();
    }
  },
);

test(
  "calls no stream not received while a raw table's read failed, and names the table",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS, {
      freshnessErrors: [{ table: "raw_otel_logs", error: "ClickHouse timed out" }],
    });
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    // Its newest row may be behind only because its table wasn't read, so its row opens folded.
    const claude = within(sources).getByRole("button", { name: "Claude Code" });
    expect(claude.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(claude);
    expect(rowCells(sources, "claude-code.otel")[1]).toBe("Working");
    expect(
      within(sources).getByRole("button", {
        name: /^Couldn't read raw_otel_logs, so last received times may be/u,
      }),
    ).toBeTruthy();
  },
);

test(
  "reads the rows behind in the Sources header, and each read the lag couldn't make in its warning",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS, {
      lagRows: 1234,
      freshnessErrors: [{ table: "raw_otel_logs", error: "ClickHouse timed out" }],
      cursors: [
        {
          consumer: "codex/scan",
          version: 2,
          table: "raw_spans",
          pass: "live",
          rows: null,
          rows_error: "Count unavailable",
          failing_since: null,
          last_error: null,
        },
      ],
    });
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    expect(sources.textContent).toContain("1,234 rows behind");
    expect(
      within(sources).getByRole("button", {
        name: "Couldn't read raw_otel_logs, so last received times may be older than they are, and no stream reads as not received in a while: ClickHouse timed out Couldn't count how far codex/scan v2 (live) on raw_spans is behind, so the rows behind leave it out: Count unavailable",
      }),
    ).toBeTruthy();
  },
);

test(
  "names an import still running beside 0 rows behind, which would read as nothing left to do",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS);
    server.use(
      getHistoryImportMockHandler({
        is_importing: true,
        is_waiting_for_disk: false,
        sessions_ready: 1240,
        sessions_total: 5000,
      }),
    );
    renderAt("/settings/pipeline");

    expect((await findSources()).textContent).toContain("0 rows behind");
    expect((await screen.findByRole("note")).textContent).toContain("1,240 of 5,000 sessions");
  },
);

test(
  "groups a connector's records under Connectors, though the metric names its owner as harness",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS);
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    expect(within(sources).getByRole("button", { name: "Connectors" })).toBeTruthy();
    expect(within(sources).queryByRole("button", { name: "synthetic-proxy" })).toBeNull();
  },
);

test("checks the last 7 days whatever the page's range", RENDER_TIMEOUT, async () => {
  // Records answer only a read of days, such as the last 7, not one of the page's hour.
  serveSources(OUTCOMES, FRESHNESS, { minSpanMs: 6 * 24 * 60 * MINUTE_MS });
  renderAt("/settings/pipeline?tab=sources&range=2026-11-01T00:00:00Z/2026-11-01T01:00:00Z");
  const sources = await findSources();

  expect(rowCells(sources, "claude-code.transcript")[3]).toBe("30");
});

test(
  "opens a stream's panel beside the table, and closes it with its button and with Escape",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS);
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    fireEvent.click(within(sources).getByRole("link", { name: "OTel (claude-code.otel)" }));
    const panel = await screen.findByRole("complementary", { name: "claude-code.otel" });
    // Its check, with what it found: 39 minutes behind the transcripts, its harness's session log.
    expect(within(panel).getByText("Not received in a while")).toBeTruthy();
    expect(
      within(panel).getByText(/^Its newest record trails Claude Code's session log by 39 min/u),
    ).toBeTruthy();
    expect(within(panel).getByText("40 min ago")).toBeTruthy();
    expect(within(panel).getAllByRole("definition").at(3)?.textContent).toBe("2.1.99");
    expect(
      within(panel).getByRole("heading", { name: "Volume, records per 4 hours" }),
    ).toBeTruthy();

    fireEvent.click(within(panel).getByRole("button", { name: "Close source" }));
    await vi.waitFor(() => {
      expect(screen.queryByRole("complementary", { name: "claude-code.otel" })).toBeNull();
    });

    fireEvent.click(within(sources).getByRole("link", { name: "Rollouts (codex.rollout)" }));
    await screen.findByRole("complementary", { name: "codex.rollout" });
    fireEvent.keyDown(document, { key: "Escape" });
    await vi.waitFor(() => {
      expect(screen.queryByRole("complementary", { name: "codex.rollout" })).toBeNull();
    });
  },
);

test(
  "hands focus back to the link that opened a stream's panel when it closes",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS);
    renderAt("/settings/pipeline?tab=sources");
    const sources = await findSources();

    const opener = within(sources).getByRole("link", { name: "OTel (claude-code.otel)" });
    opener.focus();
    fireEvent.click(opener);
    const panel = await screen.findByRole("complementary", { name: "claude-code.otel" });
    // A narrow page shows the panel as a sheet, which takes focus.
    const close = within(panel).getByRole("button", { name: "Close source" });
    expect(document.activeElement).toBe(close);

    fireEvent.click(close);
    await vi.waitFor(() => {
      expect(screen.queryByRole("complementary", { name: "claude-code.otel" })).toBeNull();
    });
    expect(document.activeElement).toBe(
      within(sources).getByRole("link", { name: "OTel (claude-code.otel)" }),
    );
  },
);

test("opens the panel a link names, with the records it lost", RENDER_TIMEOUT, async () => {
  serveSources(OUTCOMES, FRESHNESS);
  renderAt("/settings/pipeline?tab=sources&source=codex.rollout");

  const panel = await screen.findByRole("complementary", { name: "codex.rollout" });
  expect(within(panel).getByText("2 unmapped, 1 malformed")).toBeTruthy();
  // Last received, records of the 7 days of every outcome, lost from core, and its version.
  const facts = within(panel)
    .getAllByRole("definition")
    .map((fact) => fact.textContent);
  expect(facts).toEqual(["1 min ago", "12", "3", "0.166.0"]);
  const inputs = within(panel)
    .getByRole("heading", { name: "Current normalizer inputs" })
    .closest("section");
  if (inputs === null) throw new Error("cannot find the current normalizer inputs section");
  expect(within(inputs).getByText("No current normalizer declares this stream.")).toBeTruthy();
  expect(within(inputs).queryByRole("table")).toBeNull();
});

test(
  "lists each source with a problem in Needs a look, with its time, and opens its panel",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS);
    renderAt("/settings/pipeline");
    const heading = await screen.findByRole("heading", { name: "Needs a look" });
    const needs = heading.closest("section");
    if (needs === null) throw new Error("cannot find the Needs a look panel");

    const quiet = await within(needs).findByRole("link", {
      name: /^Not received in a while, claude-code\.otel: /u,
    });
    const quietRow = quiet.closest("tr");
    if (quietRow === null) throw new Error("cannot find the quiet source's row");
    expect(within(quietRow).getByText("claude-code.otel")).toBeTruthy();
    // The displayed time comes from the stream, regardless of when the test started.
    const time = quietRow.querySelector("time");
    expect(Date.parse(time?.dateTime ?? "")).toBe(Date.parse(QUIET_OTEL.newest));

    fireEvent.click(within(needs).getByRole("link", { name: /^Unmapped, codex\.rollout: /u }));
    expect(await screen.findByRole("complementary", { name: "codex.rollout" })).toBeTruthy();
  },
);

test("closes a stream's panel when another tab opens", RENDER_TIMEOUT, async () => {
  serveSources(OUTCOMES, FRESHNESS);
  renderAt("/settings/pipeline?tab=sources&source=codex.rollout");
  await screen.findByRole("complementary", { name: "codex.rollout" });

  const bar = screen.getByRole("navigation", { name: "Pipeline health tabs" });
  fireEvent.click(within(bar).getByRole("link", { name: /^Records/u }));
  await vi.waitFor(() => {
    expect(screen.queryByRole("complementary", { name: "codex.rollout" })).toBeNull();
  });
  expect(getRouter().state.location.search).not.toHaveProperty("source");
});

test("marks no row selected for records that name no stream", RENDER_TIMEOUT, async () => {
  serveSources([...OUTCOMES, { dimensions: { outcome: "mapped" }, records: [1, 1, 1] }], FRESHNESS);
  renderAt("/settings/pipeline?tab=sources");
  const sources = await findSources();

  fireEvent.click(within(sources).getByRole("button", { name: "Connectors" }));
  const row = within(sources).getByText("Unknown stream").closest("tr");
  expect(row?.hasAttribute("aria-current")).toBe(false);
});

test("opens the folded group of the stream a link names", RENDER_TIMEOUT, async () => {
  serveSources([outcome(ROLLOUT, "mapped", [3, 3, 3])], [newestRow("codex.rollout", 1)]);
  renderAt("/settings/pipeline?tab=sources&source=codex.rollout");
  const sources = await findSources();

  // Nothing is wrong, so the group would open folded in.
  expect(within(sources).getByRole("button", { name: "Codex" }).getAttribute("aria-expanded")).toBe(
    "true",
  );
});

test(
  "sets the Sources tab in a stream's link, so a link opened before the URL has a tab works",
  RENDER_TIMEOUT,
  async () => {
    serveSources(OUTCOMES, FRESHNESS);
    renderAt("/settings/pipeline");
    const sources = await findSources();

    const href = within(sources)
      .getByRole("link", { name: "OTel (claude-code.otel)" })
      .getAttribute("href");
    expect(href).toContain("tab=sources");
    expect(href).toContain("source=claude-code.otel");
  },
);

test("reads source kind totals only while a source panel is open", RENDER_TIMEOUT, async () => {
  const reads: URLSearchParams[] = [];
  serveSources(OUTCOMES, FRESHNESS, { onSourceRead: (search) => reads.push(search) });
  renderAt("/settings/pipeline?tab=sources");
  const sources = await findSources();
  expect(reads).toHaveLength(0);
  fireEvent.click(within(sources).getByRole("link", { name: "Rollouts (codex.rollout)" }));
  const panel = await screen.findByRole("complementary", { name: "codex.rollout" });
  expect(await within(panel).findByText("All kinds")).toBeTruthy();
  expect(reads).toHaveLength(1);
});

test(
  "loads every page of only the selected stream's seven-day kind totals",
  RENDER_TIMEOUT,
  async () => {
    const reads: URLSearchParams[] = [];
    serveSources(
      [
        {
          dimensions: { ...outcome(ROLLOUT, "mapped", []).dimensions, record_kind: "first-kind" },
          records: [11],
        },
        {
          dimensions: {
            ...outcome(ROLLOUT, "skipped", []).dimensions,
            record_kind: "later-kind",
            skip_rule: "ignore-heartbeat",
          },
          records: [7],
        },
        {
          dimensions: {
            ...outcome(TRANSCRIPT, "mapped", []).dimensions,
            record_kind: "other-stream-kind",
          },
          records: [99],
        },
      ],
      FRESHNESS,
      {
        minSpanMs: 6 * 24 * 60 * MINUTE_MS,
        sourcePageSize: 1,
        onSourceRead: (search) => reads.push(search),
      },
    );
    renderAt(
      "/settings/pipeline?tab=sources&source=codex.rollout&range=2026-11-01T00:00:00Z/2026-11-01T01:00:00Z",
    );
    const panel = await screen.findByRole("complementary", { name: "codex.rollout" });
    expect(await within(panel).findByText("first-kind")).toBeTruthy();
    expect(within(panel).getByText("later-kind")).toBeTruthy();
    expect(within(panel).getByText("ignore-heartbeat")).toBeTruthy();
    expect(within(panel).queryByText("other-stream-kind")).toBeNull();
    const totals = within(panel).getByText("All kinds").closest("tr");
    expect(totals?.textContent).toContain("18");
    expect(totals?.textContent).toContain("Mapped: 11");
    expect(totals?.textContent).toContain("Skipped by rule: 7");
    expect(within(panel).getByText(/\(UTC, end excluded\)/u)).toBeTruthy();
    expect(reads).toHaveLength(2);
    for (const search of reads) {
      expect(Date.parse(search.get("to") ?? "") - Date.parse(search.get("from") ?? "")).toBe(
        7 * 24 * 60 * MINUTE_MS,
      );
      expect(search.getAll("filter")).toEqual(["stream:codex.rollout"]);
      expect(search.get("limit")).toBe("1000");
      expect(search.has("bucket")).toBe(false);
    }

    fireEvent.click(screen.getByRole("link", { name: "Transcripts (claude-code.transcript)" }));
    const transcript = await screen.findByRole("complementary", { name: "claude-code.transcript" });
    expect(await within(transcript).findByText("other-stream-kind")).toBeTruthy();
    expect(within(transcript).queryByText("later-kind")).toBeNull();
  },
);

test("keeps unknown kind, version and skip-rule identities explicit", RENDER_TIMEOUT, async () => {
  serveSources(
    [{ dimensions: { stream: ROLLOUT.stream, outcome: "skipped" }, records: [4] }],
    FRESHNESS,
  );
  renderAt("/settings/pipeline?tab=sources&source=codex.rollout");
  const panel = await screen.findByRole("complementary", { name: "codex.rollout" });
  expect(await within(panel).findByText("Unknown version")).toBeTruthy();
  expect(within(panel).getByText("unreadable")).toBeTruthy();
  expect(within(panel).getByText("Unknown skip rule")).toBeTruthy();
});

test(
  "shows loading and a retryable source count failure, then retains data on failed refresh",
  RENDER_TIMEOUT,
  async () => {
    let shouldFail = true;
    const answer = holdAnswer();
    serveSources(
      [
        {
          dimensions: { ...outcome(ROLLOUT, "mapped", []).dimensions, record_kind: "kept-kind" },
          records: [13],
        },
        {
          dimensions: {
            ...outcome(ROLLOUT, "malformed", []).dimensions,
            record_kind: "second-page-kind",
          },
          records: [2],
        },
      ],
      FRESHNESS,
      {
        sourceFailure: (search) => shouldFail && search.has("page_token"),
        sourcePageSize: 1,
        sourceAnswer: answer.held,
      },
    );
    const router = getRouter();
    router.options.context.queryClient.setDefaultOptions({ queries: { retry: false } });
    router.update({
      ...router.options,
      history: createMemoryHistory({
        initialEntries: ["/settings/pipeline?tab=sources&source=codex.rollout"],
      }),
    });
    render(<RouterProvider router={router} />, { container: document });
    const panel = await screen.findByRole("complementary", { name: "codex.rollout" });
    expect(await within(panel).findByText("Loading source record kinds")).toBeTruthy();
    answer.release();
    expect(await within(panel).findByRole("alert")).toBeTruthy();
    expect(within(panel).queryByText("All kinds")).toBeNull();
    expect(within(panel).queryByText("kept-kind")).toBeNull();
    shouldFail = false;
    fireEvent.click(within(panel).getByRole("button", { name: "Retry" }));
    expect(await within(panel).findByText("kept-kind")).toBeTruthy();
    expect(within(panel).getByText("second-page-kind")).toBeTruthy();
    shouldFail = true;
    // The refresh failure stays beside the last good counts, as it does on a periodic refetch.
    await router.options.context.queryClient.invalidateQueries({
      predicate: ({ queryKey }) => JSON.stringify(queryKey).includes('"stream:codex.rollout"'),
    });
    expect(await within(panel).findByRole("alert")).toBeTruthy();
    expect(within(panel).getByText(/Showing data from /u)).toBeTruthy();
    expect(within(panel).getByText("kept-kind")).toBeTruthy();
  },
);

test(
  "matches current normalizers to the shared live scan's complete cursor identity",
  RENDER_TIMEOUT,
  async () => {
    const cursor = {
      consumer: "codex/scan",
      version: null,
      table: "raw_otel_logs",
      pass: "live",
      rows: 17,
      rows_error: null,
      failing_since: null,
      last_error: null,
    } satisfies PipelineLag["cursors"][number];
    serveSources(OUTCOMES, FRESHNESS, {
      normalizerInputs: [
        {
          id: "rollout-reader",
          version: 3,
          table: "raw_otel_logs",
          streams: [ROLLOUT.stream],
          scan_consumer: "codex/scan",
          scan_version: null,
        },
        {
          id: "connector-reader",
          version: 5,
          table: "raw_otel_logs",
          streams: [ROLLOUT.stream],
          scan_consumer: "connector-reader",
          scan_version: 5,
        },
        {
          id: "missing-reader",
          version: 1,
          table: "raw_otel_logs",
          streams: [ROLLOUT.stream],
          scan_consumer: "missing/scan",
          scan_version: null,
        },
        {
          id: "other-reader",
          version: 1,
          table: "raw_otel_logs",
          streams: [TRANSCRIPT.stream],
          scan_consumer: "codex/scan",
          scan_version: null,
        },
      ],
      cursors: [
        { ...cursor, version: 3, rows: 999 },
        { ...cursor, table: "raw_spans", rows: 888 },
        { ...cursor, pass: "backfill", rows: 777 },
        cursor,
        { ...cursor, consumer: "connector-reader", version: 4, rows: 666 },
        {
          ...cursor,
          consumer: "connector-reader",
          version: 5,
          rows: null,
          rows_error: "Count unavailable",
          last_error: "Read failed",
          failing_since: "2026-11-01T00:00:00Z",
        },
      ],
    });
    renderAt("/settings/pipeline?tab=sources&source=codex.rollout");
    const panel = await screen.findByRole("complementary", { name: "codex.rollout" });
    expect(within(panel).getByText("rollout-reader v3")).toBeTruthy();
    const inputs = within(panel)
      .getByRole("heading", { name: "Current normalizer inputs" })
      .closest("section");
    if (inputs === null) throw new Error("cannot find the current normalizer inputs section");
    expect(within(inputs).getByRole("table")).toBeTruthy();
    expect(within(panel).getByText("connector-reader v5")).toBeTruthy();
    expect(within(panel).getByText("17 rows behind in shared scan")).toBeTruthy();
    expect(within(panel).getByText("Shared scan lag unknown: Count unavailable")).toBeTruthy();
    expect(within(panel).getByText("Shared scan failed: Read failed")).toBeTruthy();
    expect(within(panel).getByText("Shared scan state unknown.")).toBeTruthy();
    expect(within(panel).queryByText("other-reader v1")).toBeNull();
    expect(within(panel).queryByText(/999|888|777|666/u)).toBeNull();
  },
);

test(
  "folds long kind, skip and normalizer lists without truncating the counted totals",
  RENDER_TIMEOUT,
  async () => {
    serveSources(
      Array.from({ length: 12 }, (_, index) => ({
        dimensions: {
          ...outcome(ROLLOUT, "skipped", []).dimensions,
          record_kind: `kind-${index + 1}`,
          skip_rule: `rule-${index + 1}`,
        },
        records: [index + 1],
      })),
      FRESHNESS,
      {
        sourcePageSize: 4,
        normalizerInputs: Array.from({ length: 12 }, (_, index) => ({
          id: `reader-${index + 1}`,
          version: 1,
          table: "raw_otel_logs",
          streams: [ROLLOUT.stream],
          scan_consumer: "codex/scan",
          scan_version: null,
        })),
      },
    );
    renderAt("/settings/pipeline?tab=sources&source=codex.rollout");
    const panel = await screen.findByRole("complementary", { name: "codex.rollout" });
    const kinds = await within(panel).findByRole("button", { name: "Show all 12 kind totals" });
    const skips = within(panel).getByRole("button", { name: "Show all 12 skip totals" });
    const readers = within(panel).getByRole("button", { name: "Show all 12 normalizer inputs" });
    expect(within(panel).getByText("All kinds").closest("tr")?.textContent).toContain("78");
    expect(within(panel).queryByText("kind-12")).toBeNull();
    expect(within(panel).queryByText("rule-12")).toBeNull();
    expect(within(panel).queryByText("reader-12 v1")).toBeNull();

    fireEvent.click(kinds);
    expect(within(panel).getByText("kind-12")).toBeTruthy();
    fireEvent.click(skips);
    expect(within(panel).getByText("rule-12")).toBeTruthy();
    fireEvent.click(readers);
    expect(within(panel).getByText("reader-12 v1")).toBeTruthy();
    expect(within(panel).getAllByRole("button", { name: "Show fewer" })).toHaveLength(3);
    fireEvent.click(kinds);
    fireEvent.click(skips);
    fireEvent.click(readers);
    expect(within(panel).queryByText("kind-12")).toBeNull();
    expect(within(panel).queryByText("rule-12")).toBeNull();
    expect(within(panel).queryByText("reader-12 v1")).toBeNull();
  },
);
