import {
  getListMetricsMockHandler,
  getMetricMockHandler,
} from "@scry/api/endpoints/metrics/metrics.msw";
import {
  getListAlertsMockHandler,
  getListMonitorsMockHandler,
} from "@scry/api/endpoints/monitors/monitors.msw";
import { getLagUrl } from "@scry/api/endpoints/pipeline/pipeline";
import {
  getLagMockHandler,
  getReplaysMockHandler,
} from "@scry/api/endpoints/pipeline/pipeline.msw";
import type { MetricResponse, ReplayRun } from "@scry/api/model";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import {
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
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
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

const MINUTE_MS = 60_000;
const HOUR_MS = 60 * MINUTE_MS;

/** The page's clock, which stands still, so each run's age and time left read exactly. */
const NOW_MS = Date.parse("2026-11-07T12:00:00Z");

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(NOW_MS);
});
afterEach(() => {
  vi.useRealTimers();
  cleanup();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

/** An instant `ms` before the page's clock, as the API writes it. */
function ago(ms: number): string {
  return new Date(NOW_MS - ms).toISOString();
}

/** A run with no bumps, no stall, not ended, started an hour ago; `run` overrides any field. */
function replayRun(id: number, run: Partial<ReplayRun>): ReplayRun {
  return {
    id: `00000000-0000-4000-8000-${String(id).padStart(12, "0")}`,
    trigger: "session",
    owner: null,
    session_id: null,
    bumps: [],
    steps_done: 0,
    steps_total: null,
    started_at: ago(HOUR_MS),
    ended_at: null,
    stall: null,
    ...run,
  };
}

const FAILURE = "ClickHouse refused the insert after 3 retries: memory limit, code 241";

/** A purge's run that ended after 41 minutes. */
const DONE = replayRun(3, {
  trigger: "purge_secret",
  steps_done: 2912,
  steps_total: 2912,
  started_at: ago(46 * HOUR_MS),
  ended_at: ago(46 * HOUR_MS - 41 * MINUTE_MS),
});

/** A version bump's run replaced by a newer bump, so it ended, keeping the failure it stopped on. */
const FAILED = replayRun(4, {
  trigger: "version_bump",
  owner: "codex",
  bumps: [
    { kind: "changed", normalizer: "codex.rollout", from_version: 1, to_version: 2 },
    { kind: "changed", normalizer: "codex.otel", from_version: 4, to_version: 5 },
    { kind: "added", normalizer: "codex.decision", to_version: 1 },
    { kind: "removed", normalizer: "codex.events", from_version: 3 },
  ],
  steps_done: 233,
  steps_total: 233,
  started_at: ago(70 * HOUR_MS),
  ended_at: ago(69 * HOUR_MS),
  stall: { kind: "failing", reason: FAILURE, since: ago(70 * HOUR_MS - 9 * MINUTE_MS) },
});

/** One run in each state, newest started first, as the API sends them. */
const RUNS: readonly ReplayRun[] = [
  // 100 steps in an hour leaves 300 for three more.
  replayRun(1, {
    trigger: "version_bump",
    owner: "codex",
    bumps: [{ kind: "changed", normalizer: "codex.rollout", from_version: 2, to_version: 3 }],
    steps_done: 100,
    steps_total: 400,
  }),
  replayRun(2, {
    trigger: "all",
    steps_done: 3,
    steps_total: 9,
    started_at: ago(2 * HOUR_MS),
    stall: {
      kind: "waiting",
      reason: "its normalizer is still loading",
      since: ago(2 * HOUR_MS - 2 * MINUTE_MS),
    },
  }),
  DONE,
  FAILED,
];

/**
 * Answers the newest replays with `runs`, the lag with the runs of `runs` and `older` that haven't
 * ended, and every metric with no series.
 */
function serveReplays(runs: readonly ReplayRun[], older: readonly ReplayRun[] = []) {
  server.use(
    getReplaysMockHandler({ items: [...runs], next_page_token: null }),
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getListAlertsMockHandler({ alerts: [] }),
    getListMonitorsMockHandler({ monitors: [] }),
    getLagMockHandler({
      lag_rows: 0,
      normalizer_inputs: [],
      settle_loops: [],
      cursors: [],
      freshness: [],
      freshness_errors: [],
      replays: [...older, ...runs].filter((run) => run.ended_at === null),
      counting_start: null,
    }),
    getMetricMockHandler(({ params, request }): MetricResponse => {
      const search = new URL(request.url).searchParams;
      return {
        metric: params.metricId,
        from: search.get("from") ?? "",
        to: search.get("to") ?? "",
        bucket: search.has("bucket") ? { count: 4, unit: "hour", time_zone: "UTC" } : null,
        dimensions: search.getAll("group_by"),
        values: [],
        series: [],
        next_page_token: null,
      };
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

/** The Replays panel, once its rows load. */
async function findReplays(): Promise<HTMLElement> {
  const section = (await screen.findByRole("heading", { name: "Replays" })).closest("section");
  if (section === null) throw new Error("cannot find the Replays panel");
  await within(section).findByRole("table");
  return section;
}

/** The cells of the row one of whose cells reads `text`. */
function rowCells(panel: HTMLElement, text: string): HTMLElement[] {
  const row = within(panel)
    .getAllByRole("row")
    .find((candidate) =>
      within(candidate)
        .queryAllByRole("cell")
        .some((cell) => cell.textContent === text),
    );
  if (row === undefined) throw new Error(`cannot find the row of ${text}`);
  return within(row).getAllByRole("cell");
}

/** The tab bar's Replays link, once its figure loads. */
async function findReplaysTab(figure: string): Promise<HTMLElement> {
  const bar = await screen.findByRole("navigation", { name: "Pipeline health tabs" });
  return within(bar).findByRole("link", { name: `Replays ${figure}` });
}

test(
  "shows each run's state, trigger, normalizers, sessions, start and how long it took",
  RENDER_TIMEOUT,
  async () => {
    serveReplays(RUNS);
    // The page reads each start in its zone, UTC here.
    renderAt("/settings/pipeline?tab=replays&zone=UTC");
    const replays = await findReplays();

    // Status, trigger, normalizer, sessions, progress, started, took.
    expect(rowCells(replays, "codex.rollout v2 to v3").map((cell) => cell.textContent)).toEqual([
      "Running",
      "Version bump",
      "codex.rollout v2 to v3",
      "100 of 400",
      "",
      "Nov 7, 11:00",
      "about 3 h left",
    ]);
    expect(rowCells(replays, "3 of 9").map((cell) => cell.textContent)).toEqual([
      "Waiting",
      "On demand",
      "–",
      "3 of 9",
      "",
      "Nov 7, 10:00",
      "stopped after 2 min",
    ]);
    expect(rowCells(replays, "2,912 of 2,912").map((cell) => cell.textContent)).toEqual([
      "Done",
      "Purge",
      "–",
      "2,912 of 2,912",
      "",
      "Nov 5, 14:00",
      "41 m 00 s",
    ]);
    // The failure, in the tip a screen reader reads with the state.
    expect(rowCells(replays, "233 of 233").map((cell) => cell.textContent)).toEqual([
      `Failed: ${FAILURE}`,
      "Version bump",
      "codex.rollout v1 to v2, codex.otel v4 to v5, codex.decision new at v1, codex.events v3 removed",
      "233 of 233",
      "",
      "Nov 4, 14:00",
      "stopped after 9 min",
    ]);
  },
);

test(
  "wraps a run's normalizers and drops the trigger, bar, start and time taken on a phone",
  RENDER_TIMEOUT,
  async () => {
    serveReplays(RUNS);
    renderAt("/settings/pipeline?tab=replays");
    const replays = await findReplays();

    const [, trigger, normalizers, , bar, started, took] = rowCells(replays, "233 of 233");
    expect(normalizers?.className).toContain("whitespace-normal");
    for (const cell of [trigger, bar, started, took]) {
      expect(cell?.className).toContain("max-sm:hidden");
    }
  },
);

test(
  "names the running run's sessions in the tab bar, and says how to start one",
  RENDER_TIMEOUT,
  async () => {
    serveReplays(RUNS);
    renderAt("/settings/pipeline?tab=replays");

    const tab = await findReplaysTab("100 of 400");
    expect(tab.querySelector(".text-warning")).toBeNull();
    const replays = await findReplays();
    expect(
      within(replays).getByRole("button", { name: "scry replay --session <id>" }),
    ).toBeTruthy();
    // How a run starts is in the title's info tip; the command stays beside it.
    fireEvent.click(within(replays).getByRole("button", { name: "About replays" }));
    expect(
      await screen.findByText(
        /A version bump starts one on its own, newest sessions first; start one by hand with scry replay\./u,
      ),
    ).toBeTruthy();
  },
);

test(
  "warns in the tab bar when the newest run failed, and opens Replays with no tab in the URL",
  RENDER_TIMEOUT,
  async () => {
    // Started after the purge's run, and stopped on a failure.
    const newest = replayRun(6, {
      trigger: "version_bump",
      steps_done: 5,
      steps_total: 5,
      ended_at: ago(30 * MINUTE_MS),
      stall: { kind: "failing", reason: FAILURE, since: ago(40 * MINUTE_MS) },
    });
    serveReplays([newest, DONE]);
    renderAt("/settings/pipeline");

    const tab = await findReplaysTab("Failed");
    // A warning wears the triangle; the label alone names the state.
    expect(tab.querySelector("svg.lucide-triangle-alert")).not.toBeNull();
    await findReplays();
    expect(tab.getAttribute("aria-current")).toBe("page");
  },
);

test(
  "shows a run paused for disk as a warning, with why, in its row and in the tab bar",
  RENDER_TIMEOUT,
  async () => {
    const reason =
      "ClickHouse has 2048 MiB free past its reserve, under the 4096 MiB a replay keeps free";
    const paused = replayRun(7, {
      trigger: "version_bump",
      steps_done: 3,
      steps_total: 9,
      stall: { kind: "low_disk", reason, since: ago(10 * MINUTE_MS) },
    });
    serveReplays([paused, DONE]);
    renderAt("/settings/pipeline?tab=replays");

    const tab = await findReplaysTab("3 of 9");
    expect(tab.querySelector("svg.lucide-triangle-alert")).not.toBeNull();
    const [status] = rowCells(await findReplays(), "3 of 9");
    // Why, in the tip a screen reader reads with the state.
    expect(status?.textContent).toBe(`Paused: ${reason}`);
    expect(status?.closest("tr")?.className).toContain("bg-warning-tint");
  },
);

test(
  "lists a run still running that started before the newest runs, and names its steps in the bar",
  RENDER_TIMEOUT,
  async () => {
    // Started before every run on the newest page, which holds only ended runs.
    const long = replayRun(5, {
      trigger: "all",
      steps_done: 812,
      steps_total: 1904,
      started_at: ago(80 * HOUR_MS),
    });
    serveReplays([DONE, FAILED], [long]);
    renderAt("/settings/pipeline?tab=replays");

    await findReplaysTab("812 of 1,904");
    const replays = await findReplays();
    expect(rowCells(replays, "812 of 1,904")[0]?.textContent).toBe("Running");
    // Newest started first, the long run last.
    expect(
      within(replays)
        .getAllByRole("row")
        .slice(1)
        .map((row) => within(row).getAllByRole("cell")[3]?.textContent),
    ).toEqual(["2,912 of 2,912", "233 of 233", "812 of 1,904"]);
  },
);

test(
  "lists the newest runs when the runs still running can't be read, and says older ones may be missing",
  RENDER_TIMEOUT,
  async () => {
    serveReplays(RUNS);
    server.use(
      http.get(`*${getLagUrl()}`, () =>
        HttpResponse.json(
          {
            type: "/problems/internal",
            title: "Internal",
            status: 500,
            detail: "ClickHouse is down",
          },
          { status: 500, headers: { "content-type": "application/problem+json" } },
        ),
      ),
    );
    renderAt("/settings/pipeline?tab=replays");

    await findReplaysTab("100 of 400");
    const replays = await findReplays();
    expect(rowCells(replays, "100 of 400")[0]?.textContent).toBe("Running");
    expect(rowCells(replays, "233 of 233")[0]?.textContent).toBe(`Failed: ${FAILURE}`);
    // The failed read is a warning icon by the title; its card carries the retry.
    fireEvent.click(
      within(replays).getByRole("button", {
        name: /^Runs still going didn't load, so one may be missing\./u,
      }),
    );
    const card = await waitFor(() => {
      const popover = document.querySelector<HTMLElement>("[data-slot=popover-content]");
      if (popover === null) throw new Error("no warning card");
      return popover;
    });
    expect(within(card).getByRole("button", { name: "Retry" })).toBeTruthy();
  },
);

test("names the newest ended run's state in the tab bar", RENDER_TIMEOUT, async () => {
  serveReplays([DONE, FAILED]);
  renderAt("/settings/pipeline?tab=replays");

  const tab = await findReplaysTab("Done");
  expect(tab.querySelector(".text-warning")).toBeNull();
});

test("says no replays yet, and none in the tab bar, before any run", RENDER_TIMEOUT, async () => {
  serveReplays([]);
  renderAt("/settings/pipeline?tab=replays");

  await findReplaysTab("none");
  const section = (await screen.findByRole("heading", { name: "Replays" })).closest("section");
  if (section === null) throw new Error("cannot find the Replays panel");
  expect(await within(section).findByText("No replays yet")).toBeTruthy();
});
