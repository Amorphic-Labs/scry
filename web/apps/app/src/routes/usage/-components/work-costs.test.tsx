import { exactDollars, ranked } from "../../../../dev-data/rankings.ts";
import { getWorkCostsUrl } from "@scry/api/endpoints/usage-cost/usage-cost";
import { getWorkCostsMockHandler } from "@scry/api/endpoints/usage-cost/usage-cost.msw";
import type { WorkCost, WorkCosts, WorkGroup } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { HttpResponse, delay, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";
import { stubHasShown } from "#/lib/has-shown-stub";
import { DAY_MS } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import { renderInRouter } from "#/test-router";
import { RepositoryCostsPanel } from "./work-costs";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
beforeEach(() => {
  stubHasShown({ hasShown: true });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.unstubAllGlobals();
});
afterAll(() => {
  server.close();
});

const TIME_WINDOW: TimeWindow = {
  range: { kind: "relative", durationMs: 7 * DAY_MS },
  compare: "off",
};
const REPOSITORY = "git.larkspur.example/larkspur/tern-api";

/** A group whose calls cost `dollars` spent, metered, leaving out `unpricedLines` call lines. */
function group(
  dollars: number,
  keys: WorkGroup,
  { unpricedLines }: { unpricedLines: number },
): WorkCost {
  return {
    ...keys,
    session_count: 1,
    cost_estimated_nano_usd: { included: 0, overflow: 0, metered: dollars * 1e9, unknown: 0 },
    cost_usd: exactDollars({ included: 0, overflow: 0, metered: dollars * 1e9, unknown: 0 }),
    unpriced_line_count: unpricedLines,
  };
}

function pullRequest(number: number, title: string, dollars: number, branch: string): WorkCost {
  return group(
    dollars,
    {
      kind: "pull_request",
      repository: REPOSITORY,
      branch,
      pull_request: {
        url: `https://git.larkspur.example/larkspur/tern-api/pull/${String(number)}`,
        number,
        title,
      },
    },
    { unpricedLines: 0 },
  );
}

const REPOSITORIES: WorkCosts = {
  ...ranked([
    group(9, { kind: "repository", repository: REPOSITORY }, { unpricedLines: 0 }),
    group(2, { kind: "repository", repository: null }, { unpricedLines: 0 }),
  ]),
  is_truncated: false,
};
const BRANCHES: WorkCosts = {
  ...ranked([
    group(6, { kind: "branch", repository: REPOSITORY, branch: "feat/auth" }, { unpricedLines: 1 }),
    group(3, { kind: "branch", repository: REPOSITORY, branch: "main" }, { unpricedLines: 0 }),
  ]),
  is_truncated: false,
};
const PULL_REQUESTS: WorkCosts = {
  ...ranked([
    pullRequest(7, "Add auth", 4, "feat/auth"),
    pullRequest(8, "Fix auth", 2, "feat/auth"),
    group(3, { kind: "no_pull_request" }, { unpricedLines: 0 }),
  ]),
  is_truncated: false,
};
/** The answer to each read, by its grouping; the repository's reads must name it. */
const GROUPS: Record<string, WorkCosts> = {
  repository: REPOSITORIES,
  branch: BRANCHES,
  pull_request: PULL_REQUESTS,
};

/** Serves each read from `groups` by its grouping, and records the repository each sheet read names. */
function serve(groups: Record<string, WorkCosts>): Array<string | null> {
  const filters: Array<string | null> = [];
  server.use(
    getWorkCostsMockHandler(({ request }) => {
      const search = new URL(request.url).searchParams;
      const grouping = search.get("group_by") ?? "";
      if (grouping !== "repository") filters.push(search.get("repository"));
      return groups[grouping] ?? { ...ranked([]), is_truncated: false };
    }),
  );
  return filters;
}

/** The problem the API answers with when its store is down. */
const STORE_DOWN = {
  type: "/problems/internal",
  title: "Server error",
  status: 500,
  detail: "store down",
};

/** Every work costs read, whatever its query. */
const WORK_COSTS_URL = `*${getWorkCostsUrl({ from: "", to: "", group_by: "branch" }).split("?")[0]}`;

/** The read's grouping, as its `group_by` names it. */
function groupingOf(request: Request): string {
  return new URL(request.url).searchParams.get("group_by") ?? "";
}

/**
 * `problem` for each read whose grouping is in `failing`, a store that is down by default, and
 * every other read from `groups`.
 */
function failSheetReads(
  failing: readonly string[] = ["branch", "pull_request"],
  {
    groups = GROUPS,
    problem = STORE_DOWN,
  }: { groups?: Record<string, WorkCosts>; problem?: typeof STORE_DOWN } = {},
) {
  server.use(
    http.get(WORK_COSTS_URL, ({ request }) => {
      const grouping = groupingOf(request);
      return failing.includes(grouping)
        ? HttpResponse.json(problem, {
            status: problem.status,
            headers: { "content-type": "application/problem+json" },
          })
        : HttpResponse.json(groups[grouping] ?? { ...ranked([]), is_truncated: false });
    }),
  );
}

/** Renders the panel over `client` at `url`, whose `basis` is the top bar's. */
async function renderPanel(client: QueryClient, url: string): Promise<void> {
  await renderInRouter(
    <QueryClientProvider client={client}>
      <RepositoryCostsPanel
        rankings={null}
        timeWindow={TIME_WINDOW}
        nowMs={Date.parse("2026-11-11T12:00:00Z")}
        inRange="in the last 7 days"
        isPageStale={false}
      />
    </QueryClientProvider>,
    url,
  );
}

/** Renders the panel over `client`, on money spent, and opens the repository's sheet. */
async function openSheet(client: QueryClient): Promise<HTMLElement> {
  await renderPanel(client, "/?basis=spent");
  fireEvent.click(await screen.findByRole("button", { name: "larkspur/tern-api" }));
  return screen.findByRole("dialog");
}

function testClient(): QueryClient {
  return new QueryClient({ defaultOptions: { queries: { retry: false } } });
}

test("a repository reads as owner/name and opens its branches with each one's pull requests under it", async () => {
  const filters = serve(GROUPS);
  const sheet = await openSheet(testClient());

  // Calls with no repository have a row of their own, which opens nothing.
  expect(screen.getByText("No repository").closest("button")).toBeNull();
  await within(sheet).findByText("feat/auth");
  const rows = within(sheet)
    .getAllByRole("row")
    .slice(1)
    .map((row) => row.textContent);
  // Branches by cost, each pull request under its own branch; calls with none aren't a row.
  expect(rows).toEqual([
    expect.stringContaining("feat/auth"),
    expect.stringContaining("#7 Add auth"),
    expect.stringContaining("#8 Fix auth"),
    expect.stringContaining("main"),
  ]);
  expect(rows[0]).toContain("Leaves out 1 unpriced call line");
  expect(rows[0]).not.toContain("unpriced call lines");
  expect(within(sheet).getByRole("link", { name: "#7 Add auth" })).toHaveProperty(
    "href",
    "https://git.larkspur.example/larkspur/tern-api/pull/7",
  );
  expect(filters).toEqual([REPOSITORY, REPOSITORY]);
  // Nothing was cut or failed, so the sheet names no caveat.
  expect(within(sheet).queryByRole("button", { name: /Shows the costliest|refresh/ })).toBeNull();
});

test("the sheet says what a read cut at its limit left out", async () => {
  // #9's branch is past the branches read, so the warning names it with the branches left out.
  serve({
    ...GROUPS,
    branch: { ...BRANCHES, is_truncated: true },
    pull_request: {
      ...PULL_REQUESTS,
      items: [...PULL_REQUESTS.items, pullRequest(9, "Old work", 1, "feat/old")],
      is_truncated: true,
    },
  });
  const sheet = await openSheet(testClient());

  await within(sheet).findByText("feat/auth");
  expect(
    within(sheet).getByRole("button", {
      name: "Shows the costliest 2 branches; the rest, and their pull requests, are left out. Shows the costliest pull requests only, so a branch can list fewer than it led to.",
    }),
  ).toBeDefined();
  expect(within(sheet).queryByRole("link", { name: "#9 Old work" })).toBeNull();
});

test("a refresh that fails keeps the sheet's rows and says so", async () => {
  serve(GROUPS);
  const client = testClient();
  const sheet = await openSheet(client);
  await within(sheet).findByText("feat/auth");

  failSheetReads();
  await client.refetchQueries();

  expect(
    await within(sheet).findByRole("button", {
      name: /^Couldn't refresh: .* Showing data from .*\. Pull requests are left out until they refresh with their branches\.$/,
    }),
  ).toBeDefined();
  expect(within(sheet).getByText("feat/auth")).toBeDefined();
  // Both reads failed, and their rows may be of different spans, so the pull requests are left out.
  expect(within(sheet).queryByRole("link", { name: "#7 Add auth" })).toBeNull();
});

/** The reads after the window moved: `feat/auth` now costs $1, less than its #7 did before. */
const MOVED_GROUPS: Record<string, WorkCosts> = {
  ...GROUPS,
  branch: {
    ...BRANCHES,
    items: [
      group(
        1,
        { kind: "branch", repository: REPOSITORY, branch: "feat/auth" },
        { unpricedLines: 0 },
      ),
    ],
  },
};

test.each(["branch", "pull_request"])(
  "a refresh whose %s read alone fails leaves the pull requests out rather than nest rows of two spans",
  async (failing) => {
    serve(GROUPS);
    const client = testClient();
    const sheet = await openSheet(client);
    await within(sheet).findByText("feat/auth");

    failSheetReads([failing], { groups: MOVED_GROUPS });
    await client.refetchQueries();

    expect(
      await within(sheet).findByRole("button", {
        name: /^Couldn't refresh: .* Pull requests are left out until they refresh with their branches\.$/,
      }),
    ).toBeDefined();
    expect(within(sheet).getByText("feat/auth")).toBeDefined();
    expect(within(sheet).queryByRole("link", { name: "#7 Add auth" })).toBeNull();
  },
);

test("a refresh whose pull request read is still retrying leaves the pull requests out", async () => {
  serve(GROUPS);
  const client = new QueryClient({
    defaultOptions: { queries: { retry: 1, retryDelay: 60_000 } },
  });
  const sheet = await openSheet(client);
  await within(sheet).findByText("feat/auth");

  failSheetReads(["pull_request"], { groups: MOVED_GROUPS });
  void client.refetchQueries();

  expect(
    await within(sheet).findByRole("button", {
      name: "Pull requests are left out until they refresh with their branches.",
    }),
  ).toBeDefined();
  expect(within(sheet).queryByRole("link", { name: "#7 Add auth" })).toBeNull();
  await client.cancelQueries();
});

test("a refresh whose branch read lands before its pull request read leaves the pull requests out until both land", async () => {
  serve(GROUPS);
  const client = testClient();
  const sheet = await openSheet(client);
  await within(sheet).findByRole("link", { name: "#7 Add auth" });

  // The next refresh moves the branches, and the pull requests' read answers only when released.
  let release = () => {};
  const released = new Promise<void>((resolve) => {
    release = resolve;
  });
  server.use(
    http.get(WORK_COSTS_URL, async ({ request }) => {
      const grouping = groupingOf(request);
      if (grouping === "pull_request") await released;
      return HttpResponse.json(MOVED_GROUPS[grouping] ?? { ...ranked([]), is_truncated: false });
    }),
  );
  const refresh = client.refetchQueries();

  await waitFor(() => {
    expect(within(sheet).queryByText("main")).toBeNull();
  });
  expect(within(sheet).queryByRole("link", { name: "#7 Add auth" })).toBeNull();
  expect(within(sheet).queryByRole("button", { name: /Pull requests are left out/ })).toBeNull();

  release();
  await refresh;
  expect(await within(sheet).findByRole("link", { name: "#7 Add auth" })).toBeDefined();
});

test("a refetch after the pull request read alone failed leaves the pull requests out while it runs", async () => {
  serve(GROUPS);
  const client = testClient();
  const sheet = await openSheet(client);
  await within(sheet).findByText("main");
  failSheetReads(["pull_request"]);
  await client.refetchQueries();
  await within(sheet).findByRole("button", { name: /Pull requests are left out/ });

  // The next refresh moves the branches, while the pull requests' read hangs.
  server.use(
    http.get(WORK_COSTS_URL, async ({ request }) => {
      const grouping = groupingOf(request);
      if (grouping === "pull_request") await delay("infinite");
      return HttpResponse.json(MOVED_GROUPS[grouping] ?? { ...ranked([]), is_truncated: false });
    }),
  );
  void client.refetchQueries();

  await waitFor(() => {
    expect(within(sheet).queryByText("main")).toBeNull();
  });
  expect(within(sheet).queryByRole("link", { name: "#7 Add auth" })).toBeNull();
  await client.cancelQueries();
});

test("a refresh that fails both reads after the branch read alone failed leaves the pull requests out", async () => {
  serve(GROUPS);
  const client = testClient();
  const sheet = await openSheet(client);
  await within(sheet).findByText("feat/auth");
  failSheetReads(["branch"], { groups: MOVED_GROUPS });
  await client.refetchQueries();
  await within(sheet).findByRole("button", { name: /Pull requests are left out/ });

  // Both fail now, with another problem, so the warning shows once this refresh has rendered.
  failSheetReads(["branch", "pull_request"], {
    problem: { type: "/problems/busy", title: "Busy", status: 503, detail: "too many reads" },
  });
  await client.refetchQueries();

  expect(
    await within(sheet).findByRole("button", {
      name: /^Couldn't refresh: scry is busy\. .* Pull requests are left out until they refresh with their branches\.$/,
    }),
  ).toBeDefined();
  expect(within(sheet).queryByRole("link", { name: "#7 Add auth" })).toBeNull();
});

test("a sheet whose first read fails shows the error row with Retry", async () => {
  failSheetReads();
  const sheet = await openSheet(testClient());

  const alert = await within(sheet).findByRole("alert");
  expect(within(alert).getByRole("button", { name: "Retry" })).toBeDefined();
  expect(within(sheet).queryByText("feat/auth")).toBeNull();
});

test.each([
  { url: "/", rankBy: "total" },
  { url: "/?basis=spent", rankBy: "spent" },
  { url: "/?basis=plan_value", rankBy: "plan_value" },
])("the panel at $url ranks its repositories by the top bar's basis", async ({ url, rankBy }) => {
  const ranks: Array<string | null> = [];
  server.use(
    getWorkCostsMockHandler(({ request }) => {
      ranks.push(new URL(request.url).searchParams.get("rank_by"));
      return { ...ranked([]), is_truncated: false };
    }),
  );
  await renderPanel(testClient(), url);

  await waitFor(() => {
    expect(ranks).toEqual([rankBy]);
  });
});
