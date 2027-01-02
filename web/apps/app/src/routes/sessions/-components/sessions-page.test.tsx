import {
  getGetSessionMockHandler,
  getListSessionsMockHandler,
  getSearchMockHandler,
} from "@scry/api/endpoints/sessions/sessions.msw";
import { getGetSessionUrl } from "@scry/api/endpoints/sessions/sessions";
import { getHistoryImportMockHandler } from "@scry/api/endpoints/pipeline/pipeline.msw";
import { listSessionsParamsLimitMax } from "@scry/api/model";
import type { SessionFacets, SessionListItem, SessionPage, SessionTree } from "@scry/api/model";
import { focusManager } from "@tanstack/react-query";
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
import { HttpResponse, delay, http } from "msw";
import { setupServer } from "msw/node";
import {
  afterAll,
  afterEach,
  beforeAll,
  beforeEach,
  expect,
  onTestFinished,
  test,
  vi,
} from "vite-plus/test";
import { mountChart } from "#/components/charts/echarts-engine";
import { NO_VALUE } from "#/components/charts/format";
import { holdAnswer } from "#/hold-answer";
import { setAppearance } from "#/lib/appearance";
import { BILLING_UNKNOWN_REASON } from "#/lib/billing";
import { getRouter } from "#/router";
import { shellHandlers } from "#/test-shell";
import { sessionDetail } from "../$sessionId/-components/session-fixtures";
import { listItem, sessionSummary, treeRollup } from "./session-fixtures";
import { SEARCH_PAUSE_MS, listMemory } from "./sessions-page";

// The Sessions tab's count reads the unfiltered list as well; these tests count the page's own reads.
vi.mock(import("./running-count"), () => ({ RunningCount: () => null }));

// The preload test starts on Settings, whose chart preview needs a canvas absent in happy-dom.
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockReturnValue({
  setOption: () => undefined,
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

/** Answers a root's header read with `rootTree`, the tree its child rows list. */
function rootTreeHandler(rootTree: SessionTree) {
  return getGetSessionMockHandler({
    ...sessionDetail({ id: rootTree.root_session_id }),
    root_tree: rootTree,
  });
}

const server = setupServer(...shellHandlers);

// Each test renders the whole app and loads the page's chunk, which takes seconds on a busy
// machine, so both the test and each query that waits for the page get longer than their defaults.
const RENDER_TIMEOUT = { timeout: 20_000 };
configure({ asyncUtilTimeout: 15_000 });

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
// The list a test doesn't answer itself; a test's own `server.use` takes precedence.
beforeEach(() => {
  server.use(getListSessionsMockHandler(({ request }) => sessionPage(request)));
});
afterEach(() => {
  cleanup();
  localStorage.clear();
  Object.assign(listMemory, { query: null, pages: [null], scrollTop: 0, openedId: null });
  focusManager.setFocused(undefined);
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

const FACETS: SessionFacets = {
  harness: [
    { value: "claude-code", session_count: 1 },
    { value: "codex", session_count: 1 },
  ],
  status: [{ value: "ok", session_count: 2 }],
  model: [{ value: "claude-opus-4", session_count: 2 }],
  cwd: [{ value: "/work/scry", session_count: 2 }],
  project: [{ value: "", session_count: 2 }],
};

const ROOT_ID = "1".repeat(32);
const RUN_ID = "9".repeat(32);

/**
 * A page with one Claude Code root and its subagent rolled up and one Codex root, or, for background
 * runs, one Claude Code run with a subagent; each list keeps only the harnesses the request names.
 */
function sessionPage(request: Request): SessionPage {
  const params = new URL(request.url).searchParams;
  const harnesses = params.getAll("harness");
  const people = [
    listItem(
      { id: ROOT_ID, title: "Write the plan", harness: "claude-code" },
      treeRollup({
        child_session_count: 1,
        cost_estimated_nano_usd: { included: 9_080_000_000, overflow: 0, metered: 0, unknown: 0 },
        error_count: 2,
      }),
    ),
    listItem({ id: "2".repeat(32), title: "Review the PR", harness: "codex" }),
  ];
  const background = [
    listItem(
      { id: RUN_ID, title: "Name the thread", is_background: true },
      treeRollup({ child_session_count: 1 }),
    ),
  ];
  let candidates = [...people, ...background];
  if (params.get("origin") === "background") candidates = background;
  if (params.get("origin") === "person") candidates = people;
  const items = candidates.filter(
    (item) => harnesses.length === 0 || harnesses.includes(item.session.harness),
  );
  return {
    items,
    next_page_token: null,
    session_count: items.length,
    facets: FACETS,
    as_of: new Date().toISOString(),
  };
}

/** A 400 problem, as the API answers a query it refuses. */
function problem() {
  return HttpResponse.json(
    { type: "/problems/bad-request", title: "Bad request", status: 400, detail: "range too long" },
    { status: 400, headers: { "content-type": "application/problem+json" } },
  );
}

/** Whether a list request is the strip's read, which alone names a limit without asking for background runs. */
function isStartsRead(request: Request): boolean {
  const params = new URL(request.url).searchParams;
  return params.has("limit");
}

/** A handler under which the strip's read answers the 400 problem, and the list's reads their page. */
function failingStartsHandler() {
  return http.get("*/api/v0/sessions", ({ request }) =>
    isStartsRead(request) ? problem() : HttpResponse.json(sessionPage(request)),
  );
}

function renderPage(path: string) {
  const router = getRouter();
  router.update({ ...router.options, history: createMemoryHistory({ initialEntries: [path] }) });
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={router} />, { container: document });
  return router;
}

test("the empty list clears metadata search and facets together", RENDER_TIMEOUT, async () => {
  server.use(
    getListSessionsMockHandler(({ request }) => {
      const page = sessionPage(request);
      return new URL(request.url).searchParams.has("search")
        ? { ...page, items: [], session_count: 0 }
        : page;
    }),
  );
  const router = renderPage("/sessions?search=absent&harness=%5B%22codex%22%5D");
  fireEvent.click(await screen.findByRole("button", { name: "Clear search and filters" }));
  await screen.findByRole("link", { name: "Review the PR" });
  expect(router.state.location.search.search).toBeUndefined();
  expect(router.state.location.search.harness).toBeUndefined();
  expect(
    screen.getByRole<HTMLInputElement>("searchbox", { name: "Search titles, ids, projects" }).value,
  ).toBe("");
});

/** Refetches every read, as the top bar's refresh does, by invalidating them. */
function refresh(router: ReturnType<typeof renderPage>) {
  // invalidateQueries doesn't reject; each read shows its own failure.
  void router.options.context.queryClient.invalidateQueries();
}

test(
  "metadata search and column sorting reach the full-population API and keep its returned order",
  RENDER_TIMEOUT,
  async () => {
    const requests: URLSearchParams[] = [];
    const project = "example.com/Org/Repo";
    const alpha = listItem({
      id: "a".repeat(32),
      title: "Alpha",
      project,
      cwd: "/work/branch-one",
    });
    const zeta = listItem({
      id: "b".repeat(32),
      title: "Zeta",
      project: "example.com/Org/Other",
      cwd: "/work/branch-two",
    });
    server.use(
      getListSessionsMockHandler(({ request }) => {
        const params = new URL(request.url).searchParams;
        if (!params.has("limit")) requests.push(params);
        let items = [alpha, zeta];
        if (params.get("sort") === "cost") items = [zeta, alpha];
        if (params.get("search") === "Repo") items = [alpha];
        return {
          items,
          facets: { ...FACETS, project: [{ value: project, session_count: 1 }] },
          session_count: items.length,
          next_page_token: null,
          as_of: new Date().toISOString(),
        };
      }),
    );
    const router = renderPage("/sessions");
    await screen.findByRole("link", { name: "Alpha" });
    fireEvent.click(
      within(screen.getByRole("columnheader", { name: "Cost" })).getByRole("button", {
        name: "Cost",
      }),
    );
    await waitFor(() => expect(requests.at(-1)?.get("sort")).toBe("cost"));
    await waitFor(() =>
      expect(
        screen
          .getAllByRole("link")
          .filter((link) => ["Alpha", "Zeta"].includes(link.textContent))
          .map((link) => link.textContent),
      ).toEqual(["Zeta", "Alpha"]),
    );
    expect(requests.at(-1)?.get("direction")).toBe("desc");
    expect(requests.at(-1)?.get("origin")).toBe("all");
    expect(requests.at(-1)?.get("running_first")).toBe("true");
    const search = screen.getByRole("searchbox", { name: "Search titles, ids, projects" });
    search.focus();
    fireEvent.change(search, { target: { value: "  Repo  " } });
    await waitFor(() => expect(requests.at(-1)?.get("search")).toBe("Repo"));
    expect(document.activeElement).toBe(search);
    await waitFor(() => expect(screen.queryByRole("link", { name: "Zeta" })).toBeNull());
    expect(router.state.location.search.search).toBe("Repo");
    expect(requests.at(-1)?.has("q")).toBe(false);
    expect(screen.getByRole("link", { name: "Alpha" }).closest("tr")?.textContent).toContain(
      project,
    );
    await act(async () => {
      await router.navigate({
        to: "/sessions",
        search: { search: "Repo", sort: "cost", direction: "desc", running_first: false },
      });
    });
    await waitFor(() => expect(requests.at(-1)?.get("running_first")).toBe("false"));
  },
);

test(
  "the Cost sort sends the top bar's cost basis and lists the sessions in the order it returns",
  RENDER_TIMEOUT,
  async () => {
    const requests: URLSearchParams[] = [];
    // The start strip's reads, which name a limit.
    const stripRequests: URLSearchParams[] = [];
    const alpha = listItem({ id: "a".repeat(32), title: "Alpha" });
    const zeta = listItem({ id: "b".repeat(32), title: "Zeta" });
    server.use(
      getListSessionsMockHandler(({ request }) => {
        const params = new URL(request.url).searchParams;
        (params.has("limit") ? stripRequests : requests).push(params);
        const items = params.get("basis") === "spent" ? [zeta, alpha] : [alpha, zeta];
        return {
          items,
          facets: FACETS,
          session_count: items.length,
          next_page_token: null,
          as_of: new Date().toISOString(),
        };
      }),
    );
    const router = renderPage("/sessions?basis=spent");
    await screen.findByRole("link", { name: "Alpha" });
    // Another sort orders by no money, so it leaves the basis out of its read.
    expect(requests.at(-1)?.get("sort")).toBe("started");
    expect(requests.at(-1)?.has("basis")).toBe(false);

    await act(async () => {
      await router.navigate({
        to: "/sessions",
        search: { sort: "cost", basis: "spent" },
      });
    });
    await waitFor(() => expect(requests.at(-1)?.get("basis")).toBe("spent"));
    // The strip reads by start under every sort, which no basis orders.
    expect(stripRequests.length).toBeGreaterThan(0);
    expect(stripRequests.every((params) => !params.has("basis"))).toBe(true);
    const titles = () =>
      screen
        .getAllByRole("link")
        .filter((link) => ["Alpha", "Zeta"].includes(link.textContent))
        .map((link) => link.textContent);
    await waitFor(() => expect(titles()).toEqual(["Zeta", "Alpha"]));

    await act(async () => {
      await router.navigate({
        to: "/sessions",
        search: { sort: "cost", basis: undefined },
      });
    });
    await waitFor(() => expect(requests.at(-1)?.has("basis")).toBe(false));
    await waitFor(() => expect(titles()).toEqual(["Alpha", "Zeta"]));
  },
);

test(
  "Filter chooses canonical Project and its applied pill removes the server filter",
  RENDER_TIMEOUT,
  async () => {
    const project = "example.com/Org/Repo";
    const requests: string[][] = [];
    server.use(
      getListSessionsMockHandler(({ request }) => {
        const params = new URL(request.url).searchParams;
        if (!params.has("limit")) requests.push(params.getAll("project"));
        return {
          ...sessionPage(request),
          facets: { ...FACETS, project: [{ value: project, session_count: 3 }] },
        };
      }),
    );
    const router = renderPage("/sessions");
    await screen.findByRole("link", { name: "Write the plan" });
    fireEvent.click(screen.getByRole("button", { name: "Filter" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Project" }));
    fireEvent.click(
      await screen.findByRole("menuitemcheckbox", { name: new RegExp(project, "u") }),
    );
    await waitFor(() => expect(requests.at(-1)).toEqual([project]));
    fireEvent.click(await screen.findByRole("button", { name: "Remove the Project filter" }));
    await waitFor(() => expect(router.state.location.search.project).toBeUndefined());
    expect(requests).toContainEqual([]);
    expect(screen.queryByRole("button", { name: "Remove the Project filter" })).toBeNull();
  },
);

test(
  "a tool link filters every list read and its filter can be cleared",
  RENDER_TIMEOUT,
  async () => {
    // Tool propagation is the request contract for all three independently cached list reads.
    const toolsByRead = new Map<string, string | null>();
    server.use(
      getListSessionsMockHandler(({ request }) => {
        const page = sessionPage(request);
        const params = new URL(request.url).searchParams;
        const tool = params.get("tool");
        let read = "page";
        if (params.has("limit")) read = "starts";
        expect(params.get("origin")).toBe("all");
        toolsByRead.set(read, tool);
        const items =
          tool === "builtin:Bash"
            ? page.items.filter((item) => item.session.id === ROOT_ID)
            : page.items;
        return { ...page, items, session_count: items.length };
      }),
    );
    renderPage("/sessions?tool=builtin%3ABash");
    await screen.findByText("Write the plan");
    expect(screen.queryByText("Review the PR")).toBeNull();
    await waitFor(() => {
      expect(Object.fromEntries(toolsByRead)).toEqual({
        page: "builtin:Bash",
        starts: "builtin:Bash",
      });
    });
    fireEvent.click(await screen.findByRole("button", { name: "Remove the Tool filter" }));
    await screen.findByText("Review the PR");
    expect(screen.queryByRole("button", { name: "Remove the Tool filter" })).toBeNull();
    await waitFor(() => {
      expect(Object.fromEntries(toolsByRead)).toEqual({
        page: null,
        starts: null,
      });
    });
  },
);

test.each([false, true])(
  "message search hides the inactive tool filter (direct URL: %s)",
  RENDER_TIMEOUT,
  async (isDirectUrl) => {
    server.use(getSearchMockHandler({ items: [], next_page_token: null }));
    const router = renderPage(`/sessions?tool=builtin%3ABash${isDirectUrl ? "&q=resume" : ""}`);
    if (!isDirectUrl) {
      await screen.findByRole("button", { name: "Remove the Tool filter" });
      await act(async () => {
        await router.navigate({
          to: "/sessions",
          search: { tool: "builtin:Bash", q: "resume" },
        });
      });
      const searchBox = await screen.findByRole("searchbox", { name: "Search messages" });
      fireEvent.change(searchBox, { target: { value: "resume" } });
      const form = searchBox.closest("form");
      if (form === null) throw new Error("the search box is in no form");
      fireEvent.submit(form);
    }
    await screen.findByText(/^No message in the /u);
    expect(screen.queryByRole("button", { name: "Remove the Tool filter" })).toBeNull();
  },
);

test(
  "a hover on a link to the page reads the list but not the start strip, which opening the page reads",
  RENDER_TIMEOUT,
  async () => {
    // The strip's read alone names a limit without asking for background runs.
    const reads = { page: 0, starts: 0 };
    server.use(
      getListSessionsMockHandler(({ request }) => {
        const params = new URL(request.url).searchParams;
        if (params.has("limit")) reads.starts += 1;
        else reads.page += 1;
        return sessionPage(request);
      }),
    );
    const router = renderPage("/settings");
    await act(async () => {
      await router.preloadRoute({ to: "/sessions" });
    });
    await waitFor(() => {
      expect(reads).toEqual({ page: 1, starts: 0 });
    });

    await act(async () => {
      await router.navigate({ to: "/sessions" });
    });
    await screen.findByRole("figure", { name: "Sessions started per 4 hours" });
    expect(reads).toEqual({ page: 1, starts: 1 });
  },
);

test("the menu's link for the page names it Sessions", RENDER_TIMEOUT, async () => {
  renderPage("/sessions");

  const pages = await screen.findByRole("navigation", { name: "Pages" });
  const link = await within(pages).findByRole("link", { name: "Sessions" });
  expect(link.getAttribute("href")).toBe("/sessions");
});

test(
  "a start alone has no duration, but an end at the start measures zero",
  RENDER_TIMEOUT,
  async () => {
    const start = "2026-11-01T01:00:00Z";
    const point = { start, last_activity_at: start, end: null, status: "unknown" } as const;
    server.use(
      getListSessionsMockHandler(({ request }) => ({
        ...sessionPage(request),
        items: [
          listItem({ ...point, id: ROOT_ID, title: "Only a start" }, { duration_ms: 0 }),
          listItem({ ...point, id: RUN_ID, title: "Ended", end: start }, { duration_ms: 0 }),
        ],
      })),
    );
    renderPage("/sessions");

    const unended = (await screen.findByRole("link", { name: "Only a start" })).closest("tr");
    const ended = screen.getByRole("link", { name: "Ended" }).closest("tr");
    const duration = screen.getByRole("columnheader", { name: "Duration" }).closest("th");
    if (!duration) throw new Error("missing duration header");
    expect(unended?.cells[duration.cellIndex]?.textContent).toBe(NO_VALUE);
    expect(ended?.cells[duration.cellIndex]?.textContent).toBe("0 ms");
  },
);

test("a root's duration spans its whole tree, as the API rolls it up", RENDER_TIMEOUT, async () => {
  // The root itself ran 01:00 to 01:20; a child session ran on to 01:25.
  server.use(
    getListSessionsMockHandler(({ request }) => {
      const items =
        new URL(request.url).searchParams.get("origin") === "background"
          ? []
          : [listItem({ id: ROOT_ID, title: "Write the plan" }, { duration_ms: 25 * 60_000 })];
      return {
        items,
        next_page_token: null,
        session_count: items.length,
        facets: FACETS,
        as_of: new Date().toISOString(),
      };
    }),
  );
  renderPage("/sessions");

  const row = (await screen.findByRole("link", { name: "Write the plan" })).closest("tr");
  if (row === null) throw new Error("the session has no row");
  expect(within(row).getByText("25 m 00 s")).toBeDefined();
});

/** What `trigger`'s shared tooltip says once hovered. */
async function tipOf(trigger: HTMLElement | undefined) {
  if (trigger === undefined) throw new Error("no element to hover");
  fireEvent.pointerEnter(trigger);
  fireEvent.mouseEnter(trigger);
  fireEvent.mouseMove(trigger);
  return (
    await waitFor(() => {
      const tip = document.querySelector("[data-slot=tooltip-content]");
      if (tip === null) throw new Error("no tooltip is open");
      return tip;
    })
  ).textContent;
}

test("the session list distinguishes untitled roots before grouping", RENDER_TIMEOUT, async () => {
  server.use(
    getListSessionsMockHandler(({ request }) => ({
      ...sessionPage(request),
      items: [
        listItem({ id: RUN_ID, title: " ", harness: "codex" }),
        listItem({ id: ROOT_ID, title: null }),
      ],
    })),
  );
  localStorage.setItem("scry.sessions-group", JSON.stringify("harness"));
  renderPage("/sessions");
  const first = await screen.findByRole("link", { name: /^#1 · scry · /u });
  const second = screen.getByRole("link", { name: /^#2 · scry · /u });
  expect(first.getAttribute("href")).toContain(`/sessions/${ROOT_ID}`);
  expect(second.getAttribute("href")).toContain(`/sessions/${RUN_ID}`);
});

test("an untitled session reads as its first prompt, set apart from a title", async () => {
  server.use(
    getListSessionsMockHandler(({ request }) => ({
      ...sessionPage(request),
      items: [
        listItem({ id: RUN_ID, title: null, first_prompt: "Why does the import stall?" }),
        listItem({ id: ROOT_ID, title: "Write the plan" }),
      ],
    })),
  );
  renderPage("/sessions");
  const link = await screen.findByRole("link", { name: "Why does the import stall?" });
  expect(link.getAttribute("href")).toContain(`/sessions/${RUN_ID}`);
  const muted = "muted-to-ellipsis";
  expect(screen.getByText("Why does the import stall?").className).toContain(muted);
  expect(screen.getByText("Write the plan").className).not.toContain(muted);
});

/** Answers the list with `item` alone and no background runs, and returns its row once drawn. */
async function soleRow(item: ReturnType<typeof listItem>) {
  server.use(
    getListSessionsMockHandler(({ request }) => {
      const items = new URL(request.url).searchParams.get("origin") === "background" ? [] : [item];
      return {
        items,
        next_page_token: null,
        session_count: items.length,
        facets: FACETS,
        as_of: new Date().toISOString(),
      };
    }),
  );
  renderPage("/sessions");
  const link = await screen.findByRole("link", { name: item.session.title ?? "" });
  const row = link.closest("tr");
  if (row === null) throw new Error("the session has no row");
  return { link, row };
}

test.each([
  { status: "ok" as const, isRunning: false, name: "Done" },
  { status: "error" as const, isRunning: false, name: "Failed" },
  { status: "cancelled" as const, isRunning: false, name: "Cancelled" },
  { status: "denied" as const, isRunning: false, name: "Denied" },
  { status: "unknown" as const, isRunning: false, name: "Unknown" },
  { status: "unknown" as const, isRunning: true, name: "Running" },
])(
  "a $status row that is running: $isRunning reads $name beside its status icon",
  RENDER_TIMEOUT,
  async ({ status, isRunning, name }) => {
    const { row } = await soleRow(
      listItem({ id: ROOT_ID, title: "Write the plan", status, is_running: isRunning }),
    );

    const cell = row.cells[0];
    if (cell === undefined) throw new Error("the row has no status cell");
    expect(cell.textContent).toBe(name);
  },
);

test(
  "a row with many pull requests shows the highest-numbered and +N",
  RENDER_TIMEOUT,
  async () => {
    const { row } = await soleRow(
      listItem({
        id: ROOT_ID,
        title: "Add a retry to the nightly report upload",
        // Highest number first, as the API sends them.
        artifacts: Array.from({ length: 12 }, (_, index) => ({
          kind: "pull_request" as const,
          role: "opened" as const,
          number: 141 - index,
          repository: "acme/scry",
          title: null,
          url: `https://example.com/acme/scry/pull/${String(141 - index)}`,
          first_seen_at: "2026-11-01T01:00:00Z",
          last_seen_at: "2026-11-01T01:00:00Z",
        })),
      }),
    );

    const chips = within(row).getAllByRole("link", { name: /^#\d+$/u });
    expect(chips.map((pr) => pr.textContent)).toEqual(["#141"]);
    const more = within(row).getByRole("button", { name: "Show all 12 pull requests" });
    expect(more.textContent).toBe("+11");
  },
);

test(
  "a row's chip leaves its repository to the popover when its pull requests span several",
  RENDER_TIMEOUT,
  async () => {
    const pullRequest = (repository: string, number: number) => ({
      kind: "pull_request" as const,
      role: "opened" as const,
      number,
      repository,
      title: null,
      url: `https://example.com/${repository}/pull/${String(number)}`,
      first_seen_at: "2026-11-01T01:00:00Z",
      last_seen_at: "2026-11-01T01:00:00Z",
    });
    const { row } = await soleRow(
      listItem({
        id: ROOT_ID,
        title: "Write the plan",
        artifacts: [pullRequest("acme/notes", 12), pullRequest("acme/scry", 141)],
      }),
    );

    const [chip] = within(row).getAllByRole("link", { name: /#\d+$/u });
    expect(chip?.textContent).toBe("#12");
    expect(await tipOf(chip)).toBe("acme/notes#12");
    fireEvent.click(within(row).getByRole("button", { name: "Show all 2 pull requests" }));
    const listed = within(screen.getByRole("dialog")).getAllByRole("link");
    expect(listed.map((link) => link.textContent)).toEqual(["notes#12", "scry#141"]);
  },
);

test(
  "a row shows the pull requests its session opened and folds the referenced ones into +N",
  RENDER_TIMEOUT,
  async () => {
    const pullRequest = (number: number, role: "opened" | "referenced") => ({
      kind: "pull_request" as const,
      role,
      number,
      repository: "acme/scry",
      title: null,
      url: `https://example.com/acme/scry/pull/${String(number)}`,
      first_seen_at: "2026-11-01T01:00:00Z",
      last_seen_at: "2026-11-01T01:00:00Z",
    });
    const { row } = await soleRow(
      listItem({
        id: ROOT_ID,
        title: "Ship the parser",
        artifacts: [
          pullRequest(144, "referenced"),
          pullRequest(143, "opened"),
          pullRequest(142, "referenced"),
          pullRequest(141, "referenced"),
        ],
      }),
    );

    const chips = within(row).getAllByRole("link", { name: /^#\d+$/u });
    expect(chips.map((pr) => pr.textContent)).toEqual(["#143"]);
    const referenced = within(row).getByRole("button", {
      name: "Show 3 referenced pull requests",
    });
    expect(referenced.textContent).toBe("+3");
    fireEvent.click(referenced);
    const listed = within(screen.getByRole("dialog")).getAllByRole("link");
    expect(listed.map((link) => link.textContent)).toEqual(["#144", "#142", "#141"]);
  },
);

test("a row's model shows the most-used and +1", RENDER_TIMEOUT, async () => {
  const opus = "claude-opus-4-5";
  const { row } = await soleRow(
    listItem({ id: ROOT_ID, title: "Write the plan", models: [opus, "claude-haiku-4"] }),
  );

  // A model's cell reads its name and holds its raw id on hover.
  expect(await tipOf(within(row).getByText("Opus 4.5"))).toBe(opus);
  expect(within(row).queryByText("Haiku 4")).toBeNull();
  fireEvent.click(within(row).getByRole("button", { name: "Show all 2 models" }));
  const listed = within(screen.getByRole("dialog")).getByText("Haiku 4");
  expect(listed.textContent).toBe("Haiku 4");
});

test(
  "a click on a model in a row's 'Show all' popover leaves the row unmarked",
  RENDER_TIMEOUT,
  async () => {
    const { row } = await soleRow(
      listItem({
        id: ROOT_ID,
        title: "Write the plan",
        models: ["claude-opus-4-5", "claude-haiku-4"],
      }),
    );

    fireEvent.click(within(row).getByRole("button", { name: "Show all 2 models" }));
    // The popover sits outside the row, though React passes its clicks up through it.
    fireEvent.click(within(await screen.findByRole("dialog")).getByText("Haiku 4"));
    expect(row.dataset["state"]).not.toBe("selected");

    // The title still marks the row; its click stays on this page.
    row.addEventListener("click", (event) => {
      event.preventDefault();
    });
    fireEvent.click(within(row).getByRole("link", { name: "Write the plan" }));
    await waitFor(() => {
      expect(row.dataset["state"]).toBe("selected");
    });
  },
);

test(
  "a row's start reads its day past a day ago, and its day and time on hover as the header writes them",
  RENDER_TIMEOUT,
  async () => {
    const { row } = await soleRow(listItem({ id: ROOT_ID, title: "Write the plan" }));

    // "Nov 1" and "Nov 1, 01:00" in the zone the test runs in, with the year once it's past.
    const started = within(row).getByRole("time");
    expect(started.getAttribute("dateTime")).toBe("2026-11-01T01:00:00Z");
    expect(started.textContent).toMatch(/^[A-Z][a-z]{2} \d{1,2}(, \d{4})?$/u);
    expect(await tipOf(started)).toMatch(/^[A-Z][a-z]{2} \d{1,2}(, \d{4})?, \d{2}:\d{2}$/u);
  },
);

test(
  "each root shows its tree's cost and errors, and its child sessions open beneath it",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      rootTreeHandler({
        root_session_id: ROOT_ID,
        nodes: [
          {
            session: sessionSummary({ id: ROOT_ID }),
            tree: treeRollup({ child_session_count: 1 }),
            tree_parent_session_id: null,
          },
          {
            session: sessionSummary({
              id: "3".repeat(32),
              title: "Explore the store",
              parent_session_id: ROOT_ID,
              relation: "subagent",
            }),
            tree: treeRollup({}),
            tree_parent_session_id: ROOT_ID,
          },
        ],
      }),
    );
    renderPage("/sessions");

    const row = (await screen.findByRole("link", { name: "Write the plan" })).closest("tr");
    if (row === null) throw new Error("the session has no row");
    const costColumn = [...(row.closest("table")?.querySelectorAll("thead th") ?? [])].findIndex(
      (header) => header.textContent.includes("Cost"),
    );
    expect(costColumn).toBeGreaterThanOrEqual(0);
    // The cell reads the top bar's basis, the total at API prices by default, then its split.
    expect(row.cells[costColumn]?.textContent).toBe(
      "≈Total at API prices, $9.08, Plan value ≈$9.08",
    );
    expect(within(row).getByText("2")).toBeDefined();

    fireEvent.click(within(row).getByRole("button", { name: "Show 1 child session" }));
    expect(await screen.findByRole("link", { name: "Explore the store" })).toBeDefined();
  },
);

test(
  "a tree's cost names why its billing is unknown, and a dash stands for one with only unpriced calls",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getListSessionsMockHandler(({ request }) => ({
        items:
          new URL(request.url).searchParams.get("origin") === "background"
            ? []
            : [
                listItem(
                  { id: "5".repeat(32), title: "Billing unknown" },
                  treeRollup({
                    cost_estimated_nano_usd: {
                      included: 0,
                      overflow: 0,
                      metered: 0,
                      unknown: 2_676_819_400,
                    },
                  }),
                ),
                listItem(
                  { id: "6".repeat(32), title: "No prices" },
                  treeRollup({ unpriced_line_count: 12 }),
                ),
                listItem({
                  id: "7".repeat(32),
                  title: "SDK run",
                  harness: "grok-build",
                  entrypoint: "cursor-sdk",
                  llm_call_count: 0,
                  tool_call_count: 0,
                  models: [],
                }),
              ],
        next_page_token: null,
        session_count: 3,
        facets: FACETS,
        as_of: new Date().toISOString(),
      })),
    );
    renderPage("/sessions");

    const row = async (name: string) => {
      const found = (await screen.findByRole("link", { name })).closest("tr");
      if (found === null) throw new Error(`${name} has no row`);
      return found;
    };
    const unknown = await row("Billing unknown");
    expect(unknown.textContent).toContain("$2.68");
    expect(unknown.textContent).toContain(BILLING_UNKNOWN_REASON);
    const unpriced = await row("No prices");
    expect(unpriced.textContent).toContain(NO_VALUE);
    expect(unpriced.textContent).not.toContain("$0.00");
    expect(unpriced.textContent).toContain("Leaves out 12 unpriced call lines");
    const sdk = await row("SDK run");
    expect(sdk.textContent).toContain(NO_VALUE);
    expect(sdk.textContent).not.toContain("$0.00");
    // The Cost header defines the billing kinds, so a row's split holds no definition.
    const costHeader = screen.getByRole("columnheader", { name: /Cost/ });
    expect(within(costHeader).getByRole("button", { name: "About spend" })).toBeDefined();
  },
);

test("each level of child sessions indents one step further", RENDER_TIMEOUT, async () => {
  const ids = ["3", "4", "5"].map((digit) => digit.repeat(32));
  server.use(
    rootTreeHandler({
      root_session_id: ROOT_ID,
      nodes: [
        {
          session: sessionSummary({ id: ROOT_ID }),
          tree: treeRollup({ child_session_count: 3 }),
          tree_parent_session_id: null,
        },
        ...ids.map((id, index) => ({
          session: sessionSummary({ id, title: `Level ${String(index + 1)}` }),
          tree: treeRollup({}),
          tree_parent_session_id: index === 0 ? ROOT_ID : (ids[index - 1] ?? null),
        })),
      ],
    }),
  );
  renderPage("/sessions");

  const row = (await screen.findByRole("link", { name: "Write the plan" })).closest("tr");
  if (row === null) throw new Error("the session has no row");
  fireEvent.click(within(row).getByRole("button", { name: "Show 1 child session" }));
  const indents = await Promise.all(
    ["Level 1", "Level 2", "Level 3"].map(async (name) =>
      (await screen.findByRole("link", { name })).parentElement?.style.getPropertyValue("--indent"),
    ),
  );
  expect(indents).toEqual(["1.5rem", "3rem", "4.5rem"]);
});

test(
  "All origins keeps each real background run visible in the globally ordered flat list",
  RENDER_TIMEOUT,
  async () => {
    renderPage("/sessions");

    // The toolbar counts every session the range holds, and the background runs among them.
    expect(await screen.findByText("3 sessions")).toBeDefined();

    const run = await screen.findByRole("link", { name: "Name the thread" });
    expect(run.closest("tr")?.textContent).toContain("Background");
    expect(screen.queryByRole("button", { name: /^Background ·/u })).toBeNull();
  },
);

test(
  "a background run and its loading child row keep one cell per column",
  RENDER_TIMEOUT,
  async () => {
    // The run's header, which holds its tree, never answers, so its child sessions stay loading.
    server.use(
      http.get(`*${getGetSessionUrl(RUN_ID)}`, async () => {
        await delay("infinite");
        return HttpResponse.json(null);
      }),
    );
    renderPage("/sessions");

    const run = (await screen.findByRole("link", { name: "Name the thread" })).closest("tr");
    if (run === null) throw new Error("the run has no row");
    fireEvent.click(within(run).getByRole("button", { name: "Show 1 child session" }));
    await screen.findByText("Loading child sessions…");

    // A cell spanning every column would count the columns a phone hides, and squeeze the rest.
    const table = run.closest("table");
    if (table === null) throw new Error("the run is in no table");
    const columnCount = table.querySelectorAll("thead th").length;
    const cellCounts = [...table.querySelectorAll<HTMLTableRowElement>("tbody tr")].map(
      (row) => row.cells.length,
    );
    expect(cellCounts).toHaveLength(4);
    expect(new Set(cellCounts)).toEqual(new Set([columnCount]));
    expect(table.querySelector("td[colspan]")).toBeNull();
  },
);

test(
  "every column but Harness, which the title's logo shows, has a working sort control",
  RENDER_TIMEOUT,
  async () => {
    renderPage("/sessions");
    await screen.findByRole("link", { name: "Write the plan" });
    // The columns every table shows; a wide one adds more (`defaultSessionColumns`).
    const labels = [
      "Status",
      "Session",
      "Model",
      "Project",
      "Started",
      "Duration",
      "Tool calls",
      "Cost",
      "Request errors",
    ];
    const heads = screen.getAllByRole("columnheader");
    expect(heads.map((head) => head.textContent)).toEqual(labels);
    for (const [index, head] of heads.entries())
      expect(within(head).getByRole("button", { name: labels[index] ?? "" })).toBeTruthy();
  },
);

test(
  "the strip over the list counts the sessions and background runs started in each bucket by harness, and a bar narrows the range to its bucket",
  RENDER_TIMEOUT,
  async () => {
    // An hour ago, inside the default 7-day range, read by the page's clock.
    const start = new Date(Date.now() - 3_600_000).toISOString();
    server.use(
      getListSessionsMockHandler(() => {
        const items = [
          listItem({ id: RUN_ID, start, is_background: true }),
          listItem({ id: ROOT_ID, title: "Write the plan", start, is_running: true }),
          listItem({ id: "2".repeat(32), harness: "codex", start, status: "error" }),
        ];
        return {
          items,
          next_page_token: null,
          session_count: items.length,
          facets: FACETS,
          as_of: new Date().toISOString(),
        };
      }),
    );
    renderPage("/sessions");

    // Each bar names its 4 hours and its counts: "29 Thu, 08:00–12:00: 2 Claude Code, 1 Codex,
    // 1 failed"; a bar with sessions links to its bucket's range.
    const strip = await screen.findByRole("figure", { name: "Sessions started per 4 hours" });
    expect(within(strip).getAllByRole("img", { name: /: no sessions$/u })).toHaveLength(41);
    const bar = within(strip).getByRole("link", {
      name: /^\d{1,2} [A-Z][a-z]{2}, \d{2}:\d{2}–\d{2}:\d{2}: 2 Claude Code, 1 Codex, 1 failed$/u,
    });
    expect(
      new URL(bar.getAttribute("href") ?? "", "http://localhost").searchParams.get("range"),
    ).toMatch(/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z\/\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$/u);
    // Running isn't a stored status, so the toolbar and the strip's "now" count the rows that run.
    expect(document.body.textContent).toContain("1 running");
  },
);

test(
  "a day bar of the strip names both its ends, since its buckets start at the range's start",
  RENDER_TIMEOUT,
  async () => {
    // Two days ago, inside the 30-day range, whose strip counts by day.
    const start = new Date(Date.now() - 2 * 86_400_000).toISOString();
    server.use(
      getListSessionsMockHandler(({ request }) => {
        const items =
          new URL(request.url).searchParams.get("origin") === "background"
            ? []
            : [listItem({ id: ROOT_ID, title: "Write the plan", start })];
        return {
          items,
          next_page_token: null,
          session_count: items.length,
          facets: FACETS,
          as_of: new Date().toISOString(),
        };
      }),
    );
    renderPage("/sessions?range=30d");

    // "Nov 3, 14:23–Nov 4, 14:23: 1 Claude Code", not "Nov 3", which would name a midnight day.
    const strip = await screen.findByRole("figure", { name: "Sessions started per day" });
    expect(
      within(strip).getByRole("link", {
        name: /^[A-Z][a-z]{2} \d{1,2}, \d{2}:\d{2}–[A-Z][a-z]{2} \d{1,2}, \d{2}:\d{2}: 1 Claude Code$/u,
      }),
    ).toBeDefined();
    // Past two weeks the axis names its days with their month, as every chart's does.
    expect(strip.textContent).toMatch(/[A-Z][a-z]{2} \d{1,2}/u);
    expect(strip.textContent).not.toMatch(/\d{1,2} (Mon|Tue|Wed|Thu|Fri|Sat|Sun)/u);
  },
);

test(
  "a refresh of the strip's read that fails keeps its bars under its error, which names their time and retries, the list still fresh",
  RENDER_TIMEOUT,
  async () => {
    const router = renderPage("/sessions");
    const strip = await screen.findByRole("figure", { name: "Sessions started per 4 hours" });

    server.use(failingStartsHandler());
    refresh(router);

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Bad request.");
    expect(within(alert).getByText(/^Showing data from \d{2}:\d{2}\.$/u)).toBeDefined();
    expect(within(strip).getAllByRole("img")).toHaveLength(42);
    // The list's reads answered, so the strip's is the page's only error.
    expect(screen.getAllByRole("alert")).toHaveLength(1);

    server.use(getListSessionsMockHandler(({ request }) => sessionPage(request)));
    fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.queryByRole("alert")).toBeNull();
    });
  },
);

test(
  "a strip whose read fails to load shows its error with a retry in place of its bars, the list still shown",
  RENDER_TIMEOUT,
  async () => {
    server.use(failingStartsHandler());
    renderPage("/sessions");

    await screen.findByRole("link", { name: "Write the plan" });
    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Bad request.");
    expect(within(alert).queryByText(/^Showing data from/u)).toBeNull();
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeDefined();
    expect(screen.queryByRole("figure", { name: /^Sessions started / })).toBeNull();
  },
);

test(
  "the toolbar counts the page's sessions, and / focuses the search",
  RENDER_TIMEOUT,
  async () => {
    renderPage("/sessions");
    await screen.findByRole("link", { name: "Write the plan" });

    expect(screen.getByText("3 sessions")).toBeDefined();

    fireEvent.keyDown(document.body, { key: "/" });
    expect(document.activeElement).toBe(
      screen.getByRole("searchbox", { name: "Search titles, ids, projects" }),
    );
  },
);

test(
  "with single-key shortcuts off, /, ? and G then H fire nothing, while Ctrl+K still opens the palette",
  RENDER_TIMEOUT,
  async () => {
    setAppearance({ hasSingleKeyShortcuts: false });
    onTestFinished(() => setAppearance({ hasSingleKeyShortcuts: true }));
    const router = renderPage("/sessions");
    await screen.findByRole("link", { name: "Write the plan" });

    fireEvent.keyDown(document.body, { key: "/" });
    expect(document.activeElement).toBe(document.body);
    fireEvent.keyDown(document.body, { key: "?" });
    fireEvent.keyDown(document.body, { key: "g" });
    fireEvent.keyDown(document.body, { key: "h" });
    expect(screen.queryByRole("dialog", { name: "Keyboard shortcuts" })).toBeNull();
    expect(router.state.location.pathname).toBe("/sessions");

    fireEvent.keyDown(document.body, { key: "k", ctrlKey: true });
    expect(await screen.findByRole("dialog", { name: "Command palette" })).toBeDefined();
    fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });

    // Turned back on, they work at once.
    act(() => setAppearance({ hasSingleKeyShortcuts: true }));
    fireEvent.keyDown(document.body, { key: "?" });
    expect(await screen.findByRole("dialog", { name: "Keyboard shortcuts" })).toBeDefined();
  },
);

test("with single-key shortcuts off, the search box shows no / hint", RENDER_TIMEOUT, async () => {
  renderPage("/sessions");
  const box = await screen.findByRole("searchbox", { name: "Search titles, ids, projects" });
  expect(box.closest("search")?.textContent).toContain("/");

  setAppearance({ hasSingleKeyShortcuts: false });
  onTestFinished(() => setAppearance({ hasSingleKeyShortcuts: true }));
  await waitFor(() => {
    expect(box.closest("search")?.textContent).not.toContain("/");
  });
});

test(
  "with single-key shortcuts off, Ctrl+B folds and opens the sidebar, but not from the search box or a key a handler took",
  RENDER_TIMEOUT,
  async () => {
    setAppearance({ hasSingleKeyShortcuts: false });
    onTestFinished(() => setAppearance({ hasSingleKeyShortcuts: true }));
    renderPage("/sessions");
    await screen.findByRole("link", { name: "Write the plan" });
    const pressChord = (target: Element) =>
      fireEvent.keyDown(target, { key: "b", code: "KeyB", ctrlKey: true });

    // Typing in the search box, and a key an editor's own keymap took, each leave the sidebar open.
    const editor = document.createElement("div");
    editor.addEventListener("keydown", (event) => event.preventDefault());
    document.body.append(editor);
    onTestFinished(() => editor.remove());
    for (const target of [
      screen.getByRole("searchbox", { name: "Search titles, ids, projects" }),
      editor,
    ]) {
      pressChord(target);
      expect(screen.getByRole("button", { name: "Collapse sidebar" })).toBeDefined();
    }

    // On the page it folds the sidebar, and again opens it.
    pressChord(document.body);
    await screen.findByRole("button", { name: "Expand sidebar" });
    pressChord(document.body);
    await screen.findByRole("button", { name: "Collapse sidebar" });
  },
);

test(
  "a click on a pull request chip leaves the row unmarked, while one on its title marks it",
  RENDER_TIMEOUT,
  async () => {
    const { row } = await soleRow(
      listItem({
        id: ROOT_ID,
        title: "Write the plan",
        artifacts: [
          {
            kind: "pull_request" as const,
            role: "opened" as const,
            number: 141,
            repository: "acme/scry",
            title: null,
            url: "https://example.com/acme/scry/pull/141",
            first_seen_at: "2026-11-01T01:00:00Z",
            last_seen_at: "2026-11-01T01:00:00Z",
          },
        ],
      }),
    );

    // The chip opens its pull request in a new tab, which a click here would only try to fetch.
    row.addEventListener("click", (event) => {
      event.preventDefault();
    });
    fireEvent.click(within(row).getByRole("link", { name: "#141" }));
    expect(row.dataset["state"]).not.toBe("selected");
    fireEvent.click(within(row).getByRole("link", { name: "Write the plan" }));
    await waitFor(() => {
      expect(row.dataset["state"]).toBe("selected");
    });
  },
);

test(
  "a start strip whose next read is pending keeps the last read's span, never a 1970 one",
  RENDER_TIMEOUT,
  async () => {
    renderPage("/sessions");
    await screen.findByRole("figure", { name: "Sessions started per 4 hours" });

    server.use(
      getListSessionsMockHandler(async ({ request }) => {
        if (isStartsRead(request)) await delay("infinite");
        return sessionPage(request);
      }),
    );
    fireEvent.click(rail().getByRole("checkbox", { name: "Codex" }));
    await waitFor(() => {
      expect(rail().getByRole("checkbox", { name: "Codex" })).toHaveProperty("checked", true);
    });

    const strip = screen.getByRole("figure");
    const labels = [...strip.querySelectorAll("[aria-label]")].map((bar) =>
      bar.getAttribute("aria-label"),
    );
    expect(labels.length).toBeGreaterThan(0);
    expect(`${strip.textContent}${labels.join()}${strip.innerHTML}`).not.toMatch(/1969|1970/u);
  },
);

test(
  "a failed All-origins page keeps disabled paging controls without a fabricated count",
  RENDER_TIMEOUT,
  async () => {
    // The first page fails, so the footer has no count; the background runs hold more than one read.
    server.use(
      http.get("*/api/v0/sessions", ({ request }) => {
        const params = new URL(request.url).searchParams;
        return params.has("limit") ? HttpResponse.json(sessionPage(request)) : problem();
      }),
    );
    renderPage("/sessions");

    expect((await screen.findByRole("alert")).textContent).toContain("Bad request.");
    expect(screen.getByRole("button", { name: "Next page" }).hasAttribute("disabled")).toBe(true);
    expect(screen.getByRole("button", { name: "Previous page" }).hasAttribute("disabled")).toBe(
      true,
    );
    expect(screen.queryByText(/^Background runs: the newest/u)).toBeNull();
  },
);

test(
  "Next follows the server cursor and Previous returns to the flat All-origins page",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getListSessionsMockHandler(({ request }) => {
        const params = new URL(request.url).searchParams;
        const page = (items: SessionPage["items"], token: string | null): SessionPage => ({
          items,
          next_page_token: token,
          session_count: 3,
          facets: FACETS,
          as_of: new Date().toISOString(),
        });
        return params.get("page_token") === "page-2"
          ? page(
              [
                listItem({
                  title: "Name the thread",
                  is_background: true,
                  id: RUN_ID,
                  start: "2026-10-30T12:00:00Z",
                }),
                listItem({
                  id: "6".repeat(32),
                  title: "Older plan",
                  start: "2026-10-29T12:00:00Z",
                }),
              ],
              null,
            )
          : page(
              [
                listItem({
                  id: "5".repeat(32),
                  title: "Newer plan",
                  start: "2026-11-02T12:00:00Z",
                }),
              ],
              "page-2",
            );
      }),
    );
    renderPage("/sessions");

    await screen.findByRole("link", { name: "Newer plan" });
    expect(screen.queryByRole("button", { name: /^Background · / })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await screen.findByRole("link", { name: "Older plan" });
    expect(
      screen.getByRole("link", { name: "Name the thread" }).closest("tr")?.textContent,
    ).toContain("Background");

    fireEvent.click(screen.getByRole("button", { name: "Previous page" }));
    await screen.findByRole("link", { name: "Newer plan" });
    expect(screen.queryByRole("button", { name: /^Background · / })).toBeNull();
  },
);

test("a background run's child sessions open beneath it", RENDER_TIMEOUT, async () => {
  server.use(
    rootTreeHandler({
      root_session_id: RUN_ID,
      nodes: [
        {
          session: sessionSummary({ id: RUN_ID, is_background: true }),
          tree: treeRollup({ child_session_count: 1 }),
          tree_parent_session_id: null,
        },
        {
          session: sessionSummary({
            id: "7".repeat(32),
            title: "Check the title",
            parent_session_id: RUN_ID,
            relation: "subagent",
          }),
          tree: treeRollup({}),
          tree_parent_session_id: RUN_ID,
        },
      ],
    }),
  );
  renderPage("/sessions");

  const row = (await screen.findByRole("link", { name: "Name the thread" })).closest("tr");
  if (row === null) throw new Error("the run has no row");
  fireEvent.click(within(row).getByRole("button", { name: "Show 1 child session" }));
  expect(await screen.findByRole("link", { name: "Check the title" })).toBeDefined();
});

test("checking a harness filters the list to it", RENDER_TIMEOUT, async () => {
  const router = renderPage("/sessions");

  await screen.findByRole("link", { name: "Review the PR" });
  fireEvent.click(screen.getByRole("checkbox", { name: "Codex" }));
  await waitFor(() => {
    expect(screen.queryByRole("link", { name: "Write the plan" })).toBeNull();
    expect(screen.getByRole("link", { name: "Review the PR" })).toBeDefined();
  });
  expect(router.state.location.search).toMatchObject({ harness: ["codex"] });
});

test(
  "a filter value the range holds no session for stays checked, so it can be cleared",
  RENDER_TIMEOUT,
  async () => {
    const router = renderPage(`/sessions?cwd=${encodeURIComponent(JSON.stringify(["/gone"]))}`);

    const gone = await screen.findByRole("checkbox", { name: "/gone" });
    expect(gone).toHaveProperty("checked", true);
    fireEvent.click(screen.getByRole("button", { name: "Clear Working folder" }));
    await screen.findByRole("link", { name: "Write the plan" });
    expect(router.state.location.search).not.toHaveProperty("cwd");
  },
);

test(
  "the filters use the full-population All-origins counts exactly once",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getListSessionsMockHandler(({ request }) => ({
        ...sessionPage(request),
        facets: {
          harness: [
            { value: "codex", session_count: 4 },
            { value: "claude-code", session_count: 1 },
          ],
          status: [{ value: "ok", session_count: 5 }],
          model: [{ value: "gpt-5-codex-mini", session_count: 3 }],
          cwd: [{ value: "", session_count: 3 }],
          project: [{ value: "", session_count: 5 }],
        },
      })),
    );
    renderPage("/sessions");

    const filters = await screen.findByRole("region", { name: "Filter sessions" });
    const mini = await within(filters).findByRole("checkbox", { name: "gpt-5-codex-mini" });
    expect(mini.closest("label")?.textContent).toContain("3");
    const harnesses = within(filters)
      .getAllByRole("checkbox")
      .filter((box) => ["Codex", "Claude Code"].includes(box.getAttribute("aria-label") ?? ""))
      .map((box) => box.closest("label")?.textContent);
    // Codex's 1 session and 3 runs now outnumber Claude Code's 1, so it leads.
    expect(harnesses).toEqual([
      expect.stringMatching(/^Codex4/u),
      expect.stringMatching(/^Claude Code1/u),
    ]);
    const ok = within(filters).getByRole("checkbox", { name: "Done" }).closest("label");
    expect(ok?.textContent).toMatch(/^Done5/u);
  },
);

test(
  "the Status facet keeps successful and unknown outcomes independently selectable",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      getListSessionsMockHandler(({ request }) => ({
        ...sessionPage(request),
        facets: {
          ...FACETS,
          status: [
            { value: "ok", session_count: 2 },
            { value: "unknown", session_count: 3 },
            { value: "error", session_count: 4 },
          ],
        },
      })),
    );
    const router = renderPage("/sessions");

    const filters = await screen.findByRole("region", { name: "Filter sessions" });
    const status = await within(filters).findByRole("region", { name: "Status" });
    expect(within(status).queryByRole("checkbox", { name: "No end recorded" })).toBeNull();
    const done = within(status).getByRole("checkbox", { name: "Done" });
    expect(done.closest("label")?.textContent).toMatch(/^Done2/u);
    const unknownBox = () =>
      within(screen.getByRole("region", { name: "Status" })).getByRole("checkbox", {
        name: "Running/unknown",
      });
    expect(unknownBox().closest("label")?.textContent).toMatch(/^Running\/unknown3/u);

    fireEvent.click(done);
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ status: ["ok"] });
      expect(unknownBox()).toHaveProperty("checked", false);
    });
    fireEvent.click(unknownBox());
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ status: ["ok", "unknown"] });
    });
    // The filtered read redraws the rail, so each look finds the checkbox anew.
    const doneBox = () =>
      within(screen.getByRole("region", { name: "Status" })).getByRole("checkbox", {
        name: "Done",
      });
    await waitFor(() => {
      expect(doneBox()).toHaveProperty("checked", true);
    });
    fireEvent.click(doneBox());
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ status: ["unknown"] });
      expect(unknownBox()).toHaveProperty("checked", true);
    });
    fireEvent.click(unknownBox());
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty("status");
    });
  },
);

test("a filter applies to the background runs too", RENDER_TIMEOUT, async () => {
  renderPage(`/sessions?harness=${encodeURIComponent(JSON.stringify(["codex"]))}`);

  await screen.findByRole("link", { name: "Review the PR" });
  expect(screen.queryByRole("button", { name: /^Background · / })).toBeNull();
  expect(screen.queryByRole("link", { name: "Name the thread" })).toBeNull();
});

test(
  "an All-origins read that fails shows the error with a retry, never an empty list",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      http.get("*/api/v0/sessions", ({ request }) =>
        new URL(request.url).searchParams.get("origin") === "all"
          ? problem()
          : HttpResponse.json({
              items: [],
              next_page_token: null,
              session_count: 0,
              facets: FACETS,
              as_of: new Date().toISOString(),
            } satisfies SessionPage),
      ),
    );
    renderPage("/sessions");

    const alert = await screen.findByRole("alert");
    expect(alert.textContent).toContain("Bad request.");
    expect(within(alert).getByRole("button", { name: "Retry" })).toBeDefined();
    expect(screen.queryByText(/^No sessions in the/)).toBeNull();
  },
);

test.each([
  { read: "All origins", origin: "all" },
  { read: "person-started sessions", origin: "person" },
] as const)(
  "a refresh of the $read that fails keeps the list's rows under the error",
  RENDER_TIMEOUT,
  async ({ origin }) => {
    const router = renderPage(`/sessions?origin=${origin}`);
    await screen.findByRole("link", { name: "Write the plan" });

    // The strip names its own read's failure, so its read still answers.
    server.use(
      http.get("*/api/v0/sessions", ({ request }) =>
        !isStartsRead(request) && new URL(request.url).searchParams.get("origin") === origin
          ? problem()
          : HttpResponse.json(sessionPage(request)),
      ),
    );
    refresh(router);

    expect(await screen.findByText(/^Showing data from \d{2}:\d{2}\.$/u)).toBeDefined();
    expect(screen.getByRole("alert").textContent).toContain("Bad request.");
    expect(screen.getByRole("link", { name: "Write the plan" })).toBeDefined();
  },
);

test(
  "a refresh that fails the list too keeps its rows when the strip's read never answered",
  RENDER_TIMEOUT,
  async () => {
    server.use(failingStartsHandler());
    const router = renderPage("/sessions");
    await screen.findByRole("link", { name: "Write the plan" });

    server.use(http.get("*/api/v0/sessions", () => problem()));
    refresh(router);

    expect(await screen.findByText(/^Showing data from \d{2}:\d{2}\.$/u)).toBeDefined();
    expect(screen.getByRole("link", { name: "Write the plan" })).toBeDefined();
  },
);

test("a search refresh that fails keeps its hits under the error", RENDER_TIMEOUT, async () => {
  server.use(
    getSearchMockHandler({
      items: [
        {
          session_id: ROOT_ID,
          message_id: "4".repeat(32),
          ts: "2026-11-01T01:05:00Z",
          role: "user",
          is_injected: false,
          snippet: "Fix the resume path in link.rs",
        },
      ],
      next_page_token: null,
    }),
  );
  const router = renderPage("/sessions?q=resume");
  await screen.findByRole("link", { name: "Fix the resume path in link.rs" });

  server.use(http.get("*/api/v0/search", () => problem()));
  refresh(router);

  // The panel's warning names the failure and when its hits are from.
  expect(
    await screen.findByRole("button", {
      name: /^Couldn't refresh: Bad request\. Showing data from \d{2}:\d{2}\.$/u,
    }),
  ).toBeDefined();
  expect(screen.getByRole("link", { name: "Fix the resume path in link.rs" })).toBeDefined();
});

test("a hit the harness wrote reads as injected, apart from a prompt", RENDER_TIMEOUT, async () => {
  const hit = (id: string, isInjected: boolean | null, snippet: string) => ({
    session_id: ROOT_ID,
    message_id: id.repeat(32),
    ts: "2026-11-01T01:05:00Z",
    role: "user" as const,
    is_injected: isInjected,
    snippet,
  });
  server.use(
    getSearchMockHandler({
      items: [
        hit("4", true, "Contents of CLAUDE.md for the resume path"),
        hit("5", false, "Fix the resume path in link.rs"),
        hit("6", null, "Resume the path, as sent"),
      ],
      next_page_token: null,
    }),
  );
  renderPage("/sessions?q=resume");

  const injected = await screen.findByRole("link", {
    name: "Contents of CLAUDE.md for the resume path",
  });
  const row = (link: HTMLElement) => link.closest("li") ?? link;
  expect(within(row(injected)).getByText("Injected by the harness")).toBeDefined();
  for (const prompt of ["Fix the resume path in link.rs", "Resume the path, as sent"]) {
    const item = row(screen.getByRole("link", { name: prompt }));
    expect(within(item).queryByText("Injected by the harness")).toBeNull();
    expect(within(item).getByText("user")).toBeDefined();
  }
});

test(
  "a list that fails to load says the filters failed, and still clears them",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      http.get("*/api/v0/sessions", ({ request }) =>
        new URL(request.url).searchParams.get("origin") === "background"
          ? HttpResponse.json(sessionPage(request))
          : problem(),
      ),
    );
    const router = renderPage(`/sessions?harness=${encodeURIComponent(JSON.stringify(["codex"]))}`);

    const filters = await screen.findByRole("region", { name: "Filter sessions" });
    expect(await within(filters).findByText("Counts didn't load")).toBeDefined();
    fireEvent.click(within(filters).getByRole("button", { name: "Clear filters" }));
    await within(filters).findByText("Counts didn't load");
    expect(router.state.location.search).not.toHaveProperty("harness");
  },
);

test(
  "a filter value the list can't take, and any other key in the URL, never reach its request",
  RENDER_TIMEOUT,
  async () => {
    renderPage("/sessions?harness=bogus&background=true");

    expect(await screen.findByRole("link", { name: "Write the plan" })).toBeDefined();
    expect(screen.getByRole("link", { name: "Review the PR" })).toBeDefined();
  },
);

test(
  "a search lists the messages it found, each linking to its session",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      // Only the words searched for find the message.
      getSearchMockHandler(({ request }) => ({
        items:
          new URL(request.url).searchParams.get("q") === "resume"
            ? [
                {
                  session_id: ROOT_ID,
                  message_id: "4".repeat(32),
                  ts: "2026-11-01T01:05:00Z",
                  role: "user",
                  is_injected: false,
                  snippet: "Fix the resume path in link.rs",
                },
              ]
            : [],
        next_page_token: null,
      })),
    );
    renderPage("/sessions?q=resume");

    const hit = await screen.findByRole("link", { name: "Fix the resume path in link.rs" });
    expect(hit.getAttribute("href")).toBe(`/sessions/${ROOT_ID}`);
  },
);

test(
  "Older reads a search's next page of hits, Newer returns to the first, and a new search or range starts at its first",
  RENDER_TIMEOUT,
  async () => {
    const hit = (digit: string, snippet: string) => ({
      session_id: ROOT_ID,
      message_id: digit.repeat(32),
      ts: "2026-11-01T01:05:00Z",
      role: "user" as const,
      is_injected: false,
      snippet,
    });
    // The API takes any page's token for any search and range, so only the page restarting keeps
    // a new search or range from starting past an old one's cursor.
    const pageTokens = new Map<string, Array<string | null>>();
    server.use(
      getSearchMockHandler(({ request }) => {
        const params = new URL(request.url).searchParams;
        const q = params.get("q") ?? "";
        const rangeHours =
          (Date.parse(params.get("to") ?? "") - Date.parse(params.get("from") ?? "")) / 3_600_000;
        const pageToken = params.get("page_token");
        const read = `${q} over ${rangeHours} hours`;
        pageTokens.set(read, [...(pageTokens.get(read) ?? []), pageToken]);
        return pageToken === "hits-2"
          ? { items: [hit("5", `The 51st ${q} hit`)], next_page_token: null }
          : { items: [hit("4", `The first ${q} hit`)], next_page_token: "hits-2" };
      }),
    );
    renderPage("/sessions?q=resume");

    await screen.findByRole("link", { name: "The first resume hit" });
    fireEvent.click(screen.getByRole("button", { name: "Older" }));
    await screen.findByRole("link", { name: "The 51st resume hit" });
    expect(screen.queryByRole("link", { name: "The first resume hit" })).toBeNull();
    expect(screen.getByRole("button", { name: "Older" })).toHaveProperty("disabled", true);

    fireEvent.click(screen.getByRole("button", { name: "Newer" }));
    await screen.findByRole("link", { name: "The first resume hit" });

    // A new search from an older page starts again at its first page.
    fireEvent.click(screen.getByRole("button", { name: "Older" }));
    await screen.findByRole("link", { name: "The 51st resume hit" });
    const searchBox = screen.getByRole("searchbox", { name: "Search messages" });
    fireEvent.change(searchBox, { target: { value: "deploy" } });
    const form = searchBox.closest("form");
    if (form === null) throw new Error("the search box is in no form");
    fireEvent.submit(form);
    await screen.findByRole("link", { name: "The first deploy hit" });
    expect(pageTokens.get("deploy over 168 hours")).toEqual([null]);
    expect(screen.getByRole("button", { name: "Newer" })).toHaveProperty("disabled", true);

    // So does a new range from an older page.
    fireEvent.click(screen.getByRole("button", { name: "Older" }));
    await screen.findByRole("link", { name: "The 51st deploy hit" });
    fireEvent.click(screen.getByRole("button", { name: /Last 7 days/ }));
    fireEvent.click(await screen.findByRole("button", { name: "24h" }));
    await screen.findByRole("link", { name: "The first deploy hit" });
    expect(pageTokens.get("deploy over 24 hours")).toEqual([null]);
    expect(screen.getByRole("button", { name: "Newer" })).toHaveProperty("disabled", true);
  },
);

test(
  "an empty later page of hits says no older message holds the words, not that none does",
  RENDER_TIMEOUT,
  async () => {
    // A refetch of a relative range moves its start past a later page's hits.
    server.use(
      getSearchMockHandler(({ request }) =>
        new URL(request.url).searchParams.get("page_token") === "hits-2"
          ? { items: [], next_page_token: null }
          : {
              items: [
                {
                  session_id: ROOT_ID,
                  message_id: "4".repeat(32),
                  ts: "2026-11-01T01:05:00Z",
                  role: "user",
                  is_injected: false,
                  snippet: "The first hit",
                },
              ],
              next_page_token: "hits-2",
            },
      ),
    );
    renderPage("/sessions?q=resume");

    await screen.findByRole("link", { name: "The first hit" });
    fireEvent.click(screen.getByRole("button", { name: "Older" }));
    expect(await screen.findByText(/^No older message in the /u)).toBeDefined();
    expect(screen.queryByText(/^No message in the /u)).toBeNull();
  },
);

test("a search the API refuses shows the problem's detail", RENDER_TIMEOUT, async () => {
  server.use(http.get("*/api/v0/search", () => problem()));
  renderPage("/sessions?q=resume");

  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("Bad request.");
  // The raw problem waits in the error's details tip.
  fireEvent.click(within(alert).getByRole("button", { name: "Error details" }));
  expect(await screen.findByText("Bad request: range too long")).toBeDefined();
});

test(
  "typing a search reads the list once the typing pauses, not once per key",
  RENDER_TIMEOUT,
  async () => {
    const searched: string[] = [];
    server.use(
      http.get("*/api/v0/sessions", ({ request }) => {
        const text = new URL(request.url).searchParams.get("search");
        if (text !== null) searched.push(isStartsRead(request) ? `strip:${text}` : text);
        return HttpResponse.json(sessionPage(request));
      }),
    );
    renderPage("/sessions");
    await screen.findByText("Write the plan");
    const box = screen.getByRole("searchbox", { name: "Search titles, ids, projects" });

    // Keys 50 ms apart on the test's own clock, so a slow machine can't turn a key into a pause:
    // each key's render commits before the next.
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    onTestFinished(() => {
      vi.useRealTimers();
    });
    for (const typed of ["r", "re", "ret", "retr", "retry"]) {
      fireEvent.change(box, { target: { value: typed } });
      // oxlint-disable-next-line eslint/no-await-in-loop -- the keys must land in turn, 50 ms apart
      await act(() => vi.advanceTimersByTimeAsync(50));
    }
    await act(() => vi.advanceTimersByTimeAsync(3 * SEARCH_PAUSE_MS));
    vi.useRealTimers();

    await waitFor(() => {
      expect(searched).toEqual(expect.arrayContaining(["retry", "strip:retry"]));
    });
    // Nothing reads a half-typed word.
    expect(searched.filter((text) => !text.startsWith("strip:"))).toEqual(["retry"]);
    expect(searched.filter((text) => text.startsWith("strip:"))).toEqual(["strip:retry"]);
  },
);

// The controls below act on five sessions that differ in every facet, so each filter, sort and page
// changes the rows. The server's page is two rows, so five sessions make three pages.
const PAGE_SIZE = 2;
const COST_NANO = 1_000_000_000;

function costOf(usd: number) {
  return treeRollup({
    cost_estimated_nano_usd: { included: usd * COST_NANO, overflow: 0, metered: 0, unknown: 0 },
  });
}

const REPO = "example.com/Org/Repo";
const OTHER = "example.com/Org/Other";

/** Newest first: Alpha plan, Bravo fix, Charlie docs, Delta spike, Echo review. */
const CATALOG: readonly SessionListItem[] = [
  listItem(
    {
      id: "a".repeat(32),
      title: "Alpha plan",
      harness: "claude-code",
      status: "ok",
      models: ["claude-opus-4"],
      project: REPO,
      start: "2026-11-05T01:00:00Z",
      turn_count: 5,
    },
    costOf(1),
  ),
  listItem(
    {
      id: "b".repeat(32),
      title: "Bravo fix",
      harness: "codex",
      status: "error",
      models: ["gpt-5-codex"],
      project: OTHER,
      start: "2026-11-04T01:00:00Z",
      turn_count: 3,
    },
    costOf(5),
  ),
  listItem(
    {
      id: "c".repeat(32),
      title: "Charlie docs",
      harness: "claude-code",
      status: "unknown",
      end: null,
      models: ["claude-opus-4"],
      project: REPO,
      start: "2026-11-03T01:00:00Z",
      turn_count: 9,
    },
    costOf(3),
  ),
  listItem(
    {
      id: "d".repeat(32),
      title: "Delta spike",
      harness: "codex",
      status: "ok",
      models: ["gpt-5-codex"],
      project: OTHER,
      start: "2026-11-02T01:00:00Z",
      turn_count: 1,
    },
    costOf(2),
  ),
  listItem(
    {
      id: "e".repeat(32),
      title: "Echo review",
      harness: "claude-code",
      status: "cancelled",
      models: ["claude-sonnet-4"],
      project: null,
      start: "2026-11-01T01:00:00Z",
      turn_count: 7,
    },
    costOf(4),
  ),
];
const TITLES = new Set(CATALOG.map((item) => item.session.title));

function sortValue(item: SessionListItem, sort: string): number | string {
  switch (sort) {
    case "title":
      return item.session.title ?? "";
    case "turns":
      return item.session.turn_count;
    case "cost":
      return item.tree.cost_estimated_nano_usd.included;
    case "harness":
      return item.session.harness;
    default:
      return Date.parse(item.session.start);
  }
}

/**
 * The catalog as the server answers a list read: the facet values, the search and the sort applied,
 * a page of `PAGE_SIZE` from `page_token` (`page-<offset>`), and the strip's read, which names a
 * limit, whole.
 */
function catalogPage(request: Request): SessionPage {
  const params = new URL(request.url).searchParams;
  const only = (name: string, valueOf: (item: SessionListItem) => string) => {
    const wanted = params.getAll(name);
    return (item: SessionListItem) => wanted.length === 0 || wanted.includes(valueOf(item));
  };
  const text = params.get("search")?.toLowerCase();
  const sign = params.get("direction") === "asc" ? 1 : -1;
  const items = CATALOG.filter(only("harness", (item) => item.session.harness))
    .filter(only("status", (item) => item.session.status))
    .filter(only("model", (item) => item.session.models[0] ?? ""))
    .filter(only("project", (item) => item.session.project ?? ""))
    .filter(
      (item) => text === undefined || (item.session.title ?? "").toLowerCase().includes(text),
    );
  const sort = params.get("sort") ?? "started";
  items.sort((first, second) => {
    const [a, b] = [sortValue(first, sort), sortValue(second, sort)];
    if (a === b) return 0;
    return (a < b ? -1 : 1) * sign;
  });
  const offset = Number(params.get("page_token")?.slice("page-".length) ?? 0);
  const isStrip = isStartsRead(request);
  const next = offset + PAGE_SIZE;
  const counts = (valueOf: (item: SessionListItem) => string) => {
    const tally = new Map<string, number>();
    for (const item of CATALOG) tally.set(valueOf(item), (tally.get(valueOf(item)) ?? 0) + 1);
    return [...tally].map(([value, session_count]) => ({ value, session_count }));
  };
  return {
    items: isStrip ? items : items.slice(offset, next),
    next_page_token: !isStrip && next < items.length ? `page-${String(next)}` : null,
    session_count: items.length,
    facets: {
      harness: counts((item) => item.session.harness),
      status: counts((item) => item.session.status),
      model: counts((item) => item.session.models[0] ?? ""),
      cwd: counts((item) => item.session.cwd ?? ""),
      project: counts((item) => item.session.project ?? ""),
    },
    as_of: new Date().toISOString(),
  };
}

interface Reads {
  /** The page's reads, in order. */
  pages: URLSearchParams[];
  /** The start strip's reads, in order. */
  strips: URLSearchParams[];
}

/** Answers the list from the catalog and logs each read's parameters. */
function recordReads(): Reads {
  const reads: Reads = { pages: [], strips: [] };
  server.use(
    getListSessionsMockHandler(({ request }) => {
      (isStartsRead(request) ? reads.strips : reads.pages).push(new URL(request.url).searchParams);
      return catalogPage(request);
    }),
  );
  return reads;
}

/** Starts counting: the returned function lists the reads made since. */
function readsSince(reads: Reads): () => Reads {
  const at = { pages: reads.pages.length, strips: reads.strips.length };
  return () => ({ pages: reads.pages.slice(at.pages), strips: reads.strips.slice(at.strips) });
}

/** The values a read names for `name`. */
function named(params: URLSearchParams | undefined, name: string): string[] {
  return params?.getAll(name) ?? [];
}

/** Long enough for a stray second read to arrive and for the search's pause to end. */
function settle() {
  // test-wait: observe the full search debounce interval for duplicate reads.
  return act(() => new Promise((resolve) => setTimeout(resolve, SEARCH_PAUSE_MS + 150)));
}

/** The catalog's titles the list shows, in row order. */
function shownTitles(): string[] {
  return screen
    .queryAllByRole("link")
    .map((link) => link.textContent)
    .filter((title) => TITLES.has(title));
}

async function titlesShown(titles: string[]) {
  await waitFor(() => {
    expect(shownTitles()).toEqual(titles);
  });
}

const rail = () => within(screen.getByRole("region", { name: "Filter sessions" }));

/** The header's sort button. */
function sortBy(label: string) {
  fireEvent.click(
    within(screen.getByRole("columnheader", { name: label })).getByRole("button", { name: label }),
  );
}

/** Opens a toolbar menu by its button's name, then returns its item with `itemName`. */
async function menuItem(
  menu: RegExp,
  itemName: string,
  role: "menuitem" | "menuitemradio" | "menuitemcheckbox",
) {
  fireEvent.click(screen.getByRole("button", { name: menu }));
  return screen.findByRole(role, { name: itemName });
}

/** Steps the browser's history back, as its Back button does. */
async function historyBack(router: ReturnType<typeof renderPage>) {
  await act(async () => {
    const previous = router.history.location;
    router.history.back();
    await waitFor(() => {
      expect(router.history.location).not.toBe(previous);
    });
  });
}

const searchField = () => screen.getByRole("searchbox", { name: "Search titles, ids, projects" });

test.each([
  { facet: "harness", name: "Codex", values: ["codex"], titles: ["Bravo fix", "Delta spike"] },
  {
    facet: "status",
    name: "Done",
    values: ["ok"],
    titles: ["Alpha plan", "Delta spike"],
  },
  { facet: "status", name: "Running/unknown", values: ["unknown"], titles: ["Charlie docs"] },
  {
    facet: "model",
    name: "Opus 4",
    values: ["claude-opus-4"],
    titles: ["Alpha plan", "Charlie docs"],
  },
  { facet: "project", name: REPO, values: [REPO], titles: ["Alpha plan", "Charlie docs"] },
])(
  "checking $facet $name in the rail reads the page and the strip once with it, and unchecking returns to the cached list",
  RENDER_TIMEOUT,
  async ({ facet, name, values, titles }) => {
    const reads = recordReads();
    const router = renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    await settle();

    const since = readsSince(reads);
    fireEvent.click(rail().getByRole("checkbox", { name }));
    await titlesShown(titles);
    await settle();
    expect(router.state.location.search).toMatchObject({ [facet]: values });
    expect(since().pages.map((params) => named(params, facet))).toEqual([values]);
    expect(since().strips.map((params) => named(params, facet))).toEqual([values]);

    // A reload of the URL restores the filter: checked, and read with it.
    cleanup();
    const reloaded = readsSince(reads);
    renderPage(router.state.location.href);
    await titlesShown(titles);
    expect(rail().getByRole("checkbox", { name })).toHaveProperty("checked", true);
    expect(reloaded().pages.map((params) => named(params, facet))).toEqual([values]);

    fireEvent.click(rail().getByRole("checkbox", { name }));
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(rail().getByRole("checkbox", { name })).toHaveProperty("checked", false);
  },
);

test(
  "unchecking a facet reads the list again without it from the cache, not the server",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    const router = renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    fireEvent.click(rail().getByRole("checkbox", { name: "Codex" }));
    await titlesShown(["Bravo fix", "Delta spike"]);
    await settle();

    const since = readsSince(reads);
    fireEvent.click(rail().getByRole("checkbox", { name: "Codex" }));
    await titlesShown(["Alpha plan", "Bravo fix"]);
    await settle();
    expect(router.state.location.search).not.toHaveProperty("harness");
    // The unfiltered page and strip were read at the start and are fresh for 30 s.
    expect(since()).toEqual({ pages: [], strips: [] });
  },
);

test(
  "the Filter menu chooses a harness and a status like the rail, and each applied pill removes only its own filter",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    const router = renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);

    fireEvent.click(screen.getByRole("button", { name: "Filter" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Harness" }));
    fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: /^Codex/u }));
    await titlesShown(["Bravo fix", "Delta spike"]);
    expect(router.state.location.search).toMatchObject({ harness: ["codex"] });

    // A checked item leaves the menu open.
    fireEvent.click(await screen.findByRole("menuitem", { name: "Status" }));
    fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: /^Done/u }));
    await titlesShown(["Delta spike"]);
    await settle();
    expect(router.state.location.search).toMatchObject({
      harness: ["codex"],
      status: ["ok"],
    });
    expect(reads.pages.at(-1)?.getAll("status")).toEqual(["ok"]);
    expect(reads.pages.at(-1)?.getAll("harness")).toEqual(["codex"]);
    expect(screen.getByRole("button", { name: "Harness is Codex" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Status is Done" })).toBeDefined();

    fireEvent.click(screen.getByRole("button", { name: "Remove the Harness filter" }));
    await titlesShown(["Alpha plan", "Delta spike"]);
    expect(router.state.location.search).not.toHaveProperty("harness");
    expect(router.state.location.search).toMatchObject({ status: ["ok"] });
    expect(screen.queryByRole("button", { name: "Remove the Harness filter" })).toBeNull();
  },
);

test(
  "clearing the tool filter drops it from the URL and reads the first page of the list without it",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    const router = renderPage("/sessions?tool=builtin%3ABash");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(screen.getByRole("button", { name: "Tool is builtin:Bash" })).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await titlesShown(["Charlie docs", "Delta spike"]);
    expect(reads.pages.map((params) => params.get("tool"))).toEqual([
      "builtin:Bash",
      "builtin:Bash",
    ]);

    const since = readsSince(reads);
    fireEvent.click(screen.getByRole("button", { name: "Remove the Tool filter" }));
    await titlesShown(["Alpha plan", "Bravo fix"]);
    await settle();
    expect(router.state.location.search).not.toHaveProperty("tool");
    expect(since().pages.map((params) => [params.get("tool"), params.get("page_token")])).toEqual([
      [null, null],
    ]);
    expect(since().strips.map((params) => params.get("tool"))).toEqual([null]);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Previous page" }).disabled).toBe(
      true,
    );
  },
);

test(
  "a subagent tool filter displays a formatted label while sending the raw tool id",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    renderPage("/sessions?tool=subagent%3Ageneral-purpose");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(screen.getByRole("button", { name: "Tool is Subagent: General purpose" })).toBeDefined();
    expect(reads.pages.map((params) => params.get("tool"))).toEqual(["subagent:general-purpose"]);
  },
);

test(
  "a column header sorts by its column, a second press flips the direction, and the strip is not read again",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    const router = renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    await settle();

    const since = readsSince(reads);
    sortBy("Cost");
    await titlesShown(["Bravo fix", "Echo review"]);
    expect(router.state.location.search).toMatchObject({ sort: "cost", direction: "desc" });
    expect(screen.getByRole("columnheader", { name: "Cost" }).getAttribute("aria-sort")).toBe(
      "descending",
    );
    sortBy("Cost");
    await titlesShown(["Alpha plan", "Delta spike"]);
    expect(router.state.location.search).toMatchObject({ sort: "cost", direction: "asc" });
    expect(screen.getByRole("columnheader", { name: "Cost" }).getAttribute("aria-sort")).toBe(
      "ascending",
    );
    // Another column starts descending, whatever the last one ended on.
    sortBy("Session");
    await titlesShown(["Echo review", "Delta spike"]);
    expect(router.state.location.search).toMatchObject({ sort: "title", direction: "desc" });
    await settle();

    expect(since().pages.map((params) => [params.get("sort"), params.get("direction")])).toEqual([
      ["cost", "desc"],
      ["cost", "asc"],
      ["title", "desc"],
    ]);
    // The strip always reads newest first, so a sort never changes its read.
    expect(since().strips).toEqual([]);
  },
);

test(
  "the Sort menu picks the key and the direction apart, and its button names the sort",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    const router = renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(screen.getByRole("button", { name: "Sort Started" })).toBeDefined();
    await settle();

    const since = readsSince(reads);
    fireEvent.click(await menuItem(/^Sort/u, "Title", "menuitemradio"));
    await titlesShown(["Echo review", "Delta spike"]);
    expect(router.state.location.search).toMatchObject({ sort: "title", direction: "desc" });
    expect(screen.getByRole("button", { name: "Sort Title" })).toBeDefined();

    fireEvent.click(await menuItem(/^Sort/u, "Ascending", "menuitemradio"));
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(router.state.location.search).toMatchObject({ sort: "title", direction: "asc" });

    // Harness has no column; the menu is the only way to sort by it.
    fireEvent.click(await menuItem(/^Sort/u, "Harness", "menuitemradio"));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ sort: "harness", direction: "asc" });
    });
    expect(screen.getByRole("button", { name: "Sort Harness" })).toBeDefined();
    await settle();

    expect(since().pages.map((params) => [params.get("sort"), params.get("direction")])).toEqual([
      ["title", "desc"],
      ["title", "asc"],
      ["harness", "asc"],
    ]);
    expect(since().strips).toEqual([]);
  },
);

test(
  "the list reads running sessions first unless the URL says otherwise, and the strip never does",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    await settle();
    expect(reads.pages.map((params) => params.get("running_first"))).toEqual(["true"]);
    expect(reads.strips.map((params) => params.get("running_first"))).toEqual(["false"]);

    cleanup();
    const since = readsSince(reads);
    renderPage("/sessions?running_first=false");
    await settle();
    expect(since().pages.map((params) => params.get("running_first"))).toEqual(["false"]);
    expect(since().strips.map((params) => params.get("running_first"))).toEqual(["false"]);
  },
);

test(
  "filter, sort and page combine in one read, and a later change keeps the earlier ones",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    const router = renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);

    fireEvent.click(rail().getByRole("checkbox", { name: "Claude Code" }));
    await titlesShown(["Alpha plan", "Charlie docs"]);
    sortBy("Session");
    await titlesShown(["Echo review", "Charlie docs"]);
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await titlesShown(["Alpha plan"]);
    await settle();

    expect(router.state.location.search).toMatchObject({
      harness: ["claude-code"],
      sort: "title",
      direction: "desc",
    });
    const last = reads.pages.at(-1);
    expect([
      named(last, "harness"),
      last?.get("sort"),
      last?.get("direction"),
      last?.get("page_token"),
    ]).toEqual([["claude-code"], "title", "desc", "page-2"]);
    // The strip names the filter and ignores the sort and the page.
    expect(reads.strips.map((params) => [named(params, "harness"), params.get("sort")])).toEqual([
      [[], "started"],
      [["claude-code"], "started"],
    ]);
    expect(reads.strips.every((params) => !params.has("page_token"))).toBe(true);
  },
);

test(
  "the Back button undoes the last control and shows the earlier list from the cache",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    const router = renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    fireEvent.click(rail().getByRole("checkbox", { name: "Codex" }));
    await titlesShown(["Bravo fix", "Delta spike"]);
    sortBy("Duration");
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ sort: "duration" });
    });
    await settle();

    const since = readsSince(reads);
    await historyBack(router);
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty("sort");
    });
    expect(router.state.location.search).toMatchObject({ harness: ["codex"] });
    await titlesShown(["Bravo fix", "Delta spike"]);
    await historyBack(router);
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(router.state.location.search).not.toHaveProperty("harness");
    await settle();
    expect(since()).toEqual({ pages: [], strips: [] });
  },
);

test(
  "Next reads the page the server's token names and Previous returns to a page already read, and the strip stays",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    const previous = () => screen.getByRole<HTMLButtonElement>("button", { name: "Previous page" });
    const next = () => screen.getByRole<HTMLButtonElement>("button", { name: "Next page" });
    expect([previous().disabled, next().disabled]).toEqual([true, false]);
    await settle();

    const since = readsSince(reads);
    fireEvent.click(next());
    await titlesShown(["Charlie docs", "Delta spike"]);
    fireEvent.click(next());
    await titlesShown(["Echo review"]);
    expect([previous().disabled, next().disabled]).toEqual([false, true]);
    expect(screen.getByText("1 of 5 sessions")).toBeDefined();

    fireEvent.click(previous());
    await titlesShown(["Charlie docs", "Delta spike"]);
    fireEvent.click(previous());
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect([previous().disabled, next().disabled]).toEqual([true, false]);
    await settle();

    // Each page is read once; stepping back shows the cached ones, and the strip has no page.
    expect(since().pages.map((params) => params.get("page_token"))).toEqual(["page-2", "page-4"]);
    expect(since().strips).toEqual([]);
  },
);

test.each([
  {
    change: "a filter",
    act: () => fireEvent.click(rail().getByRole("checkbox", { name: "Claude Code" })),
    titles: ["Alpha plan", "Charlie docs"],
  },
  {
    change: "a sort",
    act: () => sortBy("Cost"),
    titles: ["Bravo fix", "Echo review"],
  },
  {
    change: "a search",
    act: () => fireEvent.change(searchField(), { target: { value: "a" } }),
    titles: ["Alpha plan", "Bravo fix"],
  },
])(
  "$change on a later page starts again at the first page and reads it without a page token",
  RENDER_TIMEOUT,
  async ({ act: change, titles }) => {
    const reads = recordReads();
    renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await titlesShown(["Charlie docs", "Delta spike"]);
    await settle();

    const since = readsSince(reads);
    change();
    await titlesShown(titles);
    await settle();
    expect(since().pages.map((params) => params.get("page_token"))).toEqual([null]);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Previous page" }).disabled).toBe(
      true,
    );
  },
);

test(
  "a next page that fails shows the error, and Previous returns to the first page",
  RENDER_TIMEOUT,
  async () => {
    server.use(
      http.get("*/api/v0/sessions", ({ request }) =>
        new URL(request.url).searchParams.has("page_token")
          ? problem()
          : HttpResponse.json(catalogPage(request)),
      ),
    );
    renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));

    expect((await screen.findByRole("alert")).textContent).toContain("Bad request.");
    expect(shownTitles()).toEqual([]);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Next page" }).disabled).toBe(
      true,
    );
    fireEvent.click(screen.getByRole("button", { name: "Previous page" }));
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(screen.queryByRole("alert")).toBeNull();
  },
);

test(
  "a filter that keeps no session shows the empty list with both page buttons disabled",
  RENDER_TIMEOUT,
  async () => {
    recordReads();
    renderPage(
      `/sessions?harness=${encodeURIComponent(JSON.stringify(["codex"]))}&search=nothing-has-this`,
    );
    await screen.findByText("No sessions match");
    expect(shownTitles()).toEqual([]);
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Next page" }).disabled).toBe(
      true,
    );
    expect(screen.getByRole<HTMLButtonElement>("button", { name: "Previous page" }).disabled).toBe(
      true,
    );
    expect(screen.getByRole("button", { name: "Clear search and filters" })).toBeDefined();
  },
);

test(
  "an empty list says history is still being imported while it is, and still clears a filter",
  RENDER_TIMEOUT,
  async () => {
    recordReads();
    server.use(
      getHistoryImportMockHandler({
        is_importing: true,
        is_waiting_for_disk: false,
        sessions_ready: 1240,
        sessions_total: 5000,
      }),
    );
    renderPage("/sessions?search=nothing-has-this");
    await screen.findByText("Still importing your history; more may appear here.");
    expect(screen.getByRole("note").textContent).toContain("1,240 of 5,000 sessions");
    expect(screen.queryByText("No sessions match")).toBeNull();
    screen.getByRole("button", { name: "Clear search and filters" });
  },
);

test(
  "a read that a newer filter replaces is ignored when its answer arrives",
  RENDER_TIMEOUT,
  async () => {
    const slow: string[] = [];
    const answer = holdAnswer();
    server.use(
      getListSessionsMockHandler(async ({ request }) => {
        const params = new URL(request.url).searchParams;
        // The codex-only page is slow; the page with both harnesses answers at once.
        if (!isStartsRead(request) && params.getAll("harness").join() === "codex") {
          slow.push("started");
          request.signal.addEventListener("abort", () => slow.push("aborted"));
          await answer.held;
          slow.push("answered");
        }
        return catalogPage(request);
      }),
    );
    renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);

    fireEvent.click(rail().getByRole("checkbox", { name: "Codex" }));
    await waitFor(() => {
      expect(slow).toEqual(["started"]);
    });
    fireEvent.click(rail().getByRole("checkbox", { name: "Claude Code" }));
    await titlesShown(["Alpha plan", "Bravo fix"]);
    answer.release();
    await waitFor(() => {
      expect(slow).toContain("answered");
    });
    // Codex alone would show Bravo fix and Delta spike.
    expect(shownTitles()).toEqual(["Alpha plan", "Bravo fix"]);
    expect(rail().getByRole("checkbox", { name: "Codex" })).toHaveProperty("checked", true);
    expect(rail().getByRole("checkbox", { name: "Claude Code" })).toHaveProperty("checked", true);
    // Cancelled as well as ignored: the older read's request was aborted.
    expect(slow).toContain("aborted");
  },
);

test(
  "Group by groups the loaded rows without a read, keeps the pick in this browser, and Reset view clears it",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    await settle();
    const groupHeads = () =>
      [...document.querySelectorAll("td[colspan]")].map((cell) => cell.textContent);
    expect(groupHeads()).toEqual([]);
    expect(screen.queryByRole("button", { name: "Reset view" })).toBeNull();

    const since = readsSince(reads);
    fireEvent.click(await menuItem(/^Group by/u, "Project", "menuitemradio"));
    await waitFor(() => {
      expect(groupHeads()).toEqual(["Repo1", "Other1"]);
    });
    expect(localStorage.getItem("scry.sessions-group")).toBe(JSON.stringify("project"));
    expect(screen.getByRole("button", { name: "Group by Project" })).toBeDefined();
    await settle();
    expect(since()).toEqual({ pages: [], strips: [] });

    // A reload groups the list again.
    cleanup();
    renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(groupHeads()).toEqual(["Repo1", "Other1"]);

    fireEvent.click(await screen.findByRole("button", { name: "Reset view" }));
    await waitFor(() => {
      expect(groupHeads()).toEqual([]);
    });
    expect(localStorage.getItem("scry.sessions-group")).toBe(JSON.stringify("none"));
    expect(screen.getByRole("button", { name: "Group by" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Reset view" })).toBeNull();
  },
);

test("sessions without a git remote say no repository was reported", RENDER_TIMEOUT, async () => {
  localStorage.setItem("scry.sessions-group", JSON.stringify("project"));
  renderPage("/sessions");
  const filters = await screen.findByRole("region", { name: "Filter sessions" });
  await within(filters).findByRole("checkbox", { name: "No repository reported" });
  const [group] = [...document.querySelectorAll("td[colspan]")].map((cell) => cell.textContent);
  expect(group).toMatch(/^No repository reported/u);
});

test("a stored grouping that names no group falls back to none", RENDER_TIMEOUT, async () => {
  recordReads();
  localStorage.setItem("scry.sessions-group", JSON.stringify("branch"));
  renderPage("/sessions");
  await titlesShown(["Alpha plan", "Bravo fix"]);
  expect(document.querySelectorAll("td[colspan]")).toHaveLength(0);
});

const COLUMN_LABELS = [
  "Status",
  "Session",
  "Model",
  "Project",
  "Started",
  "Duration",
  "Tool calls",
  "Cost",
  "Request errors",
];

const headerLabels = () => screen.getAllByRole("columnheader").map((head) => head.textContent);

test(
  "the column chooser adds and removes columns without a read, keeps the pick, and Default columns clears it",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(headerLabels()).toEqual(COLUMN_LABELS);
    expect(screen.getByRole("button", { name: "Columns 9/14" })).toBeDefined();
    await settle();

    const since = readsSince(reads);
    fireEvent.click(await menuItem(/^Columns/u, "Turns", "menuitemcheckbox"));
    await waitFor(() => {
      expect(headerLabels()).toContain("Turns");
    });
    expect(screen.getByRole("button", { name: "Columns 10/14" })).toBeDefined();
    fireEvent.click(await screen.findByRole("menuitemcheckbox", { name: "Request errors" }));
    await waitFor(() => {
      expect(headerLabels()).not.toContain("Request errors");
    });
    // Session is the title that links each row, so it can't be turned off.
    expect(
      screen.getByRole("menuitemcheckbox", { name: "Session" }).getAttribute("aria-disabled"),
    ).toBe("true");
    const stored: unknown = JSON.parse(localStorage.getItem("scry.sessions-columns") ?? "null");
    expect(stored).toContain("turns");
    expect(stored).not.toContain("errors");
    await settle();
    expect(since()).toEqual({ pages: [], strips: [] });

    cleanup();
    renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(headerLabels()).toContain("Turns");
    expect(headerLabels()).not.toContain("Request errors");

    fireEvent.click(await menuItem(/^Columns/u, "Default columns", "menuitem"));
    await waitFor(() => {
      expect(headerLabels()).toEqual(COLUMN_LABELS);
    });
    expect(localStorage.getItem("scry.sessions-columns")).toBeNull();
  },
);

test(
  "a wide table defaults to more columns, and a pick the reader made wins at any width",
  RENDER_TIMEOUT,
  async () => {
    recordReads();
    const width = vi
      .spyOn(HTMLElement.prototype, "getBoundingClientRect")
      .mockReturnValue(new DOMRect(0, 0, 1500, 800));
    try {
      renderPage("/sessions");
      await titlesShown(["Alpha plan", "Bravo fix"]);
      // 280 px beyond the base columns fit Branch (168) and Turns (54), not the 192 px When.
      expect(headerLabels()).toEqual([
        ...COLUMN_LABELS.slice(0, 4),
        "Branch",
        "Started",
        "Duration",
        "Turns",
        "Tool calls",
        "Cost",
        "Request errors",
      ]);
      expect(screen.getByRole("button", { name: "Columns 11/14" })).toBeDefined();

      localStorage.setItem("scry.sessions-columns", JSON.stringify(["session", "cost"]));
      cleanup();
      renderPage("/sessions");
      await titlesShown(["Alpha plan", "Bravo fix"]);
      expect(headerLabels()).toEqual(["Session", "Cost"]);
    } finally {
      width.mockRestore();
    }
  },
);

test.each(["{broken", '{"columns":1}', "7"])(
  "stored columns of %s fall back to the default columns",
  RENDER_TIMEOUT,
  async (stored) => {
    recordReads();
    localStorage.setItem("scry.sessions-columns", stored);
    renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(headerLabels()).toEqual(COLUMN_LABELS);
  },
);

test(
  "Reset view restores the sort, filters, search, grouping and columns together, and hides itself",
  RENDER_TIMEOUT,
  async () => {
    localStorage.setItem("scry.sessions-group", JSON.stringify("harness"));
    localStorage.setItem("scry.sessions-columns", JSON.stringify(["session", "cost"]));
    const reads = recordReads();
    const router = renderPage(
      `/sessions?harness=${encodeURIComponent(JSON.stringify(["codex"]))}&sort=turns&direction=asc&search=a&tool=builtin%3ABash`,
    );
    await titlesShown(["Delta spike", "Bravo fix"]);
    await settle();

    const since = readsSince(reads);
    fireEvent.click(await screen.findByRole("button", { name: "Reset view" }));
    await titlesShown(["Alpha plan", "Bravo fix"]);
    await settle();
    expect(router.state.location.search).not.toHaveProperty("harness");
    expect(router.state.location.search).not.toHaveProperty("sort");
    expect(router.state.location.search).not.toHaveProperty("direction");
    expect(router.state.location.search).not.toHaveProperty("search");
    expect(router.state.location.search).not.toHaveProperty("tool");
    expect(localStorage.getItem("scry.sessions-group")).toBe(JSON.stringify("none"));
    expect(localStorage.getItem("scry.sessions-columns")).toBeNull();
    expect(headerLabels()).toEqual(COLUMN_LABELS);
    expect(searchField()).toHaveProperty("value", "");
    expect(screen.queryByRole("button", { name: "Reset view" })).toBeNull();
    expect(document.querySelectorAll("td[colspan]")).toHaveLength(0);
    expect(
      since().pages.map((params) => [
        named(params, "harness"),
        params.get("sort"),
        params.get("direction"),
        params.get("search"),
        params.get("tool"),
      ]),
    ).toEqual([[[], "started", "desc", null, null]]);
  },
);

test(
  "Enter in the search reads it at once, and the pause's own read does not follow",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    const router = renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    await settle();

    const since = readsSince(reads);
    fireEvent.change(searchField(), { target: { value: "  plan " } });
    const form = searchField().closest("form");
    if (form === null) throw new Error("the search box is in no form");
    fireEvent.submit(form);
    await titlesShown(["Alpha plan"]);
    await settle();
    expect(router.state.location.search).toMatchObject({ search: "plan" });
    expect(since().pages.map((params) => params.get("search"))).toEqual(["plan"]);
    expect(since().strips.map((params) => params.get("search"))).toEqual(["plan"]);
  },
);

test(
  "clearing a draft before the search pause cancels it and keeps focus",
  RENDER_TIMEOUT,
  async () => {
    recordReads();
    const router = renderPage("/sessions");
    await titlesShown(["Alpha plan", "Bravo fix"]);
    fireEvent.change(searchField(), { target: { value: "plan" } });
    fireEvent.click(screen.getByRole("button", { name: "Clear the search" }));
    expect(searchField()).toHaveProperty("value", "");
    expect(document.activeElement).toBe(searchField());
    await settle();
    expect(router.state.location.search).not.toHaveProperty("search");
  },
);

test(
  "the search's clear button empties the box and the URL and reads the list without it",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    const router = renderPage("/sessions?search=plan");
    await titlesShown(["Alpha plan"]);
    expect(searchField()).toHaveProperty("value", "plan");
    await settle();

    const since = readsSince(reads);
    fireEvent.click(screen.getByRole("button", { name: "Clear the search" }));
    await titlesShown(["Alpha plan", "Bravo fix"]);
    await settle();
    expect(router.state.location.search).not.toHaveProperty("search");
    expect(searchField()).toHaveProperty("value", "");
    expect(screen.queryByRole("button", { name: "Clear the search" })).toBeNull();
    expect(since().pages.map((params) => params.get("search"))).toEqual([null]);
  },
);

test(
  "a message search reads only when submitted, steps back with the history, and Back to sessions returns to the list as left",
  RENDER_TIMEOUT,
  async () => {
    const searched: Array<string | null> = [];
    const hit = (word: string) => ({
      session_id: ROOT_ID,
      message_id: "4".repeat(32),
      ts: "2026-11-01T01:05:00Z",
      role: "user" as const,
      is_injected: false,
      snippet: `Hit for ${word}`,
    });
    server.use(
      http.get("*/api/v0/search", ({ request }) => {
        const word = new URL(request.url).searchParams.get("q");
        searched.push(word);
        return HttpResponse.json({ items: [hit(word ?? "")], next_page_token: null });
      }),
    );
    const reads = recordReads();
    const router = renderPage(
      `/sessions?harness=${encodeURIComponent(JSON.stringify(["codex"]))}&search=a`,
    );
    await titlesShown(["Bravo fix", "Delta spike"]);
    await settle();

    await act(async () => {
      await router.navigate({
        to: "/sessions",
        search: { harness: ["codex"], search: "a", q: "plan" },
      });
    });
    await screen.findByRole("link", { name: "Hit for plan" });
    const messages = () => screen.getByRole("searchbox", { name: "Search messages" });
    // Typing alone reads nothing; Enter reads the words once and pushes a history entry.
    fireEvent.change(messages(), { target: { value: "plan b" } });
    await settle();
    expect(searched).toEqual(["plan"]);
    const form = messages().closest("form");
    if (form === null) throw new Error("the search box is in no form");
    fireEvent.submit(form);
    await screen.findByRole("link", { name: "Hit for plan b" });
    await settle();
    expect(searched).toEqual(["plan", "plan b"]);
    expect(router.state.location.search).toMatchObject({ q: "plan b" });

    await historyBack(router);
    await screen.findByRole("link", { name: "Hit for plan" });
    expect(router.state.location.search).toMatchObject({ q: "plan" });
    expect(messages()).toHaveProperty("value", "plan");
    // The earlier hits come from the cache.
    expect(searched).toEqual(["plan", "plan b"]);

    const since = readsSince(reads);
    fireEvent.click(screen.getByRole("button", { name: "Back to sessions" }));
    await titlesShown(["Bravo fix", "Delta spike"]);
    expect(router.state.location.search).not.toHaveProperty("q");
    expect(router.state.location.search).toMatchObject({ harness: ["codex"], search: "a" });
    expect(searchField()).toHaveProperty("value", "a");
    await settle();
    expect(since()).toEqual({ pages: [], strips: [] });
  },
);

test(
  "clearing a message search reads nothing and shows no stale hits",
  RENDER_TIMEOUT,
  async () => {
    const searched: Array<string | null> = [];
    server.use(
      http.get("*/api/v0/search", ({ request }) => {
        searched.push(new URL(request.url).searchParams.get("q"));
        return HttpResponse.json({
          items: [
            {
              session_id: ROOT_ID,
              message_id: "4".repeat(32),
              ts: "2026-11-01T01:05:00Z",
              role: "user",
              is_injected: false,
              snippet: "Hit for plan",
            },
          ],
          next_page_token: null,
        });
      }),
    );
    const router = renderPage("/sessions?q=plan");
    await screen.findByRole("link", { name: "Hit for plan" });
    fireEvent.click(screen.getByRole("button", { name: "Clear the search" }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ q: "" });
    });
    await settle();
    expect(searched).toEqual(["plan"]);
    expect(screen.queryByRole("link", { name: "Hit for plan" })).toBeNull();
    // The way out of an empty message search stays.
    expect(screen.getByRole("button", { name: "Back to sessions" })).toBeDefined();
  },
);

test(
  "coming back from a session shows the same page, marks the opened row, and keeps the scroll",
  RENDER_TIMEOUT,
  async () => {
    // Opening a row shows the session page, which this test doesn't read.
    server.use(http.get("*/api/v0/sessions/*", () => problem()));
    const reads = recordReads();
    const router = renderPage("/sessions?sort=turns");
    await titlesShown(["Charlie docs", "Echo review"]);
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await titlesShown(["Alpha plan", "Bravo fix"]);
    const box = () => {
      const element = document.querySelector("[data-slot=table-container]");
      if (!(element instanceof HTMLElement)) throw new Error("the list has no scroll box");
      return element;
    };
    const row = (title: string) => screen.getByRole("link", { name: title }).closest("tr");
    box().scrollTop = 96;
    fireEvent.scroll(box());
    fireEvent.click(row("Bravo fix") ?? box());
    await waitFor(() => {
      expect(router.state.location.pathname).toBe(`/sessions/${"b".repeat(32)}`);
    });
    await settle();

    const since = readsSince(reads);
    await historyBack(router);
    await titlesShown(["Alpha plan", "Bravo fix"]);
    expect(row("Bravo fix")?.getAttribute("aria-current")).toBe("true");
    expect(row("Alpha plan")?.getAttribute("aria-current")).toBeNull();
    expect(box().scrollTop).toBe(96);
    await settle();
    expect(since()).toEqual({ pages: [], strips: [] });

    fireEvent.keyDown(document.body, { key: "Escape" });
    await waitFor(() => {
      expect(row("Bravo fix")?.getAttribute("aria-current")).toBeNull();
    });

    // The memory holds one view: after another filter, Back shows the first page of the earlier one.
    fireEvent.click(screen.getByRole("button", { name: "Next page" }));
    await titlesShown(["Delta spike"]);
    fireEvent.click(rail().getByRole("checkbox", { name: "Codex" }));
    await titlesShown(["Bravo fix", "Delta spike"]);
    await historyBack(router);
    await titlesShown(["Charlie docs", "Echo review"]);
    expect(document.querySelector("tr[aria-current]")).toBeNull();
  },
);

test(
  "the strip's read follows every filter and the search, and always reads the newest first at its own size",
  RENDER_TIMEOUT,
  async () => {
    const reads = recordReads();
    const json = (values: string[]) => encodeURIComponent(JSON.stringify(values));
    renderPage(
      `/sessions?harness=${json(["codex"])}&status=${json(["ok", "unknown"])}&model=${json(["gpt-5-codex"])}&project=${json([OTHER])}&tool=builtin%3ABash&search=spike&origin=person&sort=turns&direction=asc&running_first=false`,
    );
    await titlesShown(["Delta spike"]);
    await settle();

    const [strip] = reads.strips;
    expect(reads.strips).toHaveLength(1);
    expect(named(strip, "harness")).toEqual(["codex"]);
    expect(named(strip, "status")).toEqual(["ok", "unknown"]);
    expect(named(strip, "model")).toEqual(["gpt-5-codex"]);
    expect(named(strip, "project")).toEqual([OTHER]);
    expect(strip?.get("tool")).toBe("builtin:Bash");
    expect(strip?.get("search")).toBe("spike");
    expect(strip?.get("origin")).toBe("person");
    expect([strip?.get("sort"), strip?.get("direction"), strip?.get("running_first")]).toEqual([
      "started",
      "desc",
      "false",
    ]);
    expect(strip?.get("limit")).toBe(String(listSessionsParamsLimitMax));
    expect(strip?.has("page_token")).toBe(false);
    // Only the list names its sessions, so only its read asks for their first prompts.
    expect([strip?.get("first_prompts"), reads.pages[0]?.has("first_prompts")]).toEqual([
      "false",
      false,
    ]);
    // The page's read names the same filters with the reader's own order.
    expect(reads.pages).toHaveLength(1);
    expect(named(reads.pages[0], "harness")).toEqual(["codex"]);
    expect([reads.pages[0]?.get("sort"), reads.pages[0]?.get("direction")]).toEqual([
      "turns",
      "asc",
    ]);
  },
);

test("the list saves as CSV under its filters, order and range", RENDER_TIMEOUT, async () => {
  const saved: URL[] = [];
  const click = vi.spyOn(HTMLAnchorElement.prototype, "click");
  onTestFinished(() => click.mockRestore());
  click.mockImplementation(function save(this: HTMLAnchorElement) {
    saved.push(new URL(this.href));
  });
  renderPage(
    "/sessions?harness=%5B%22codex%22%5D&sort=cost&range=2026-11-01T00:00:00Z/2026-11-02T00:00:00Z",
  );
  fireEvent.click(await screen.findByRole("button", { name: "Export these sessions as CSV" }));
  const [url] = saved;
  expect(url?.pathname).toBe("/api/v0/sessions.csv");
  expect(Object.fromEntries(url?.searchParams ?? [])).toEqual({
    from: "2026-11-01T00:00:00.000Z",
    to: "2026-11-02T00:00:00.000Z",
    harness: "codex",
    sort: "cost",
    direction: "desc",
    origin: "all",
    running_first: "true",
  });
});
