import { getListMetricsMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { getInboxMockHandler } from "@scry/api/endpoints/attention/attention.msw";
import { getRunQueryUrl } from "@scry/api/endpoints/monitors/monitors";
import {
  getDescribeSchemaMockHandler,
  getListAlertsMockHandler,
  getListMonitorsMockHandler,
  getRunQueryMockHandler,
} from "@scry/api/endpoints/monitors/monitors.msw";
import { QueryRequest, QueryResult } from "@scry/api/model";
import type { QueryResultOutput } from "@scry/api/model";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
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
import { http, HttpResponse } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, onTestFinished, test, vi } from "vite-plus/test";
import { getRouter } from "#/router";
import { EditorView } from "@codemirror/view";
import { recentQuery } from "./query-input";
import { z } from "zod";

const server = setupServer();
const RENDER_TIMEOUT = { timeout: 30_000 };
configure({ asyncUtilTimeout: 20_000 });
const RESULT: QueryResultOutput = {
  columns: ["tool", "count"],
  column_types: ["String", "UInt64"],
  rows: [["synthetic-tool", "9007199254740993"]],
  read: { rows_read: 31, bytes_read: 400, elapsed_ms: 2 },
  is_truncated: false,
};

beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
  globalThis.localStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  vi.useRealTimers();
});
afterAll(() => server.close());

test(
  "Library searches column comments and inserts a quoted column without running",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    let reads = 0;
    server.use(
      getRunQueryMockHandler(() => {
        reads += 1;
        return RESULT;
      }),
    );
    renderAt("/query");
    const search = await screen.findByRole("textbox", { name: "Find a view or column" });
    fireEvent.change(search, { target: { value: "unmatched-value" } });
    expect(screen.getByText("No view or column matches this search.")).toBeDefined();
    fireEvent.change(search, { target: { value: "Session name" } });
    expect(screen.getByRole("button", { name: "sessions One session" })).toBeDefined();
    fireEvent.click(screen.getByRole("button", { name: "More query actions" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Clear the editor" }));
    fireEvent.click(screen.getByRole("button", { name: "Insert name at the cursor" }));
    await waitFor(() =>
      expect(screen.getByRole("textbox", { name: "Query SQL" }).textContent).toBe(
        "SELECT `name`FROM `sessions`",
      ),
    );
    expect(reads).toBe(0);
  },
);

test(
  "Insert from a maximized pane shows the editor before it takes the focus",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    renderAt("/query");
    const search = await screen.findByRole("textbox", { name: "Find a view or column" });
    fireEvent.change(search, { target: { value: "Session name" } });
    fireEvent.click(screen.getByRole("button", { name: "Maximize pane" }));
    // happy-dom lets a hidden element take the focus, so record where the editor was when it did.
    const focusedWhileHidden: boolean[] = [];
    const onFocusIn = (event: FocusEvent) => {
      if (event.target instanceof HTMLElement) {
        focusedWhileHidden.push(event.target.closest("[hidden]") !== null);
      }
    };
    document.addEventListener("focusin", onFocusIn);
    try {
      fireEvent.click(screen.getByRole("button", { name: "Insert name at the cursor" }));
    } finally {
      document.removeEventListener("focusin", onFocusIn);
    }
    expect(focusedWhileHidden).toContain(false);
    expect(focusedWhileHidden).not.toContain(true);
  },
);

test("maximizing the pane restores the unchanged editor", RENDER_TIMEOUT, async () => {
  serveShell();
  renderAt("/query");
  const editor = await screen.findByRole("textbox", { name: "Query SQL" });
  const text = editor.textContent;
  fireEvent.click(screen.getByRole("button", { name: "Maximize pane" }));
  expect(screen.queryByRole("textbox", { name: "Query SQL" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Restore editor" }));
  expect(screen.getByRole("textbox", { name: "Query SQL" }).textContent).toBe(text);
});

test("a run of different SQL keeps the pane maximized", RENDER_TIMEOUT, async () => {
  serveShell();
  const sqls: string[] = [];
  server.use(
    getRunQueryMockHandler(async ({ request }) => {
      sqls.push(JSON.stringify((await request.json()).query));
      return RESULT;
    }),
  );
  const router = renderAt("/query?sql=SELECT%201");
  await screen.findByRole("cell", { name: "synthetic-tool" });
  fireEvent.click(screen.getByRole("button", { name: "Maximize pane" }));

  await act(() => router.navigate({ to: "/query", search: { sql: "SELECT 2" } }));
  await waitFor(() => expect(sqls).toHaveLength(2));
  await screen.findByRole("cell", { name: "synthetic-tool" });
  expect(screen.getByRole("button", { name: "Restore editor" })).toBeDefined();
});

test("the More menu opens the Query keyboard shortcuts", RENDER_TIMEOUT, async () => {
  serveShell();
  renderAt("/query");
  fireEvent.click(await screen.findByRole("button", { name: "More query actions" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Keyboard shortcuts" }));
  const dialog = await screen.findByRole("dialog", { name: "Query keyboard shortcuts" });
  expect(within(dialog).getByText("Run query")).toBeDefined();
  expect(within(dialog).getByText("Ctrl")).toBeDefined();
});

test(
  "a result with nothing to chart opens on its grid, and a row opens every field in full",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    server.use(
      getRunQueryMockHandler({
        ...RESULT,
        columns: ["ts", "id", "attributes", "note"],
        column_types: ["DateTime64(9, 'UTC')", "FixedString(2)", "String", "Nullable(String)"],
        rows: [["2026-01-02 03:04:05.678901234", "00ff", '{"a":[1,2]}', null]],
      }),
    );
    renderAt("/query?sql=SELECT%201");
    await screen.findByRole("cell", { name: "2026-01-02 03:04:05.678" });
    expect(screen.getByRole("cell", { name: "null" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Chart" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Open row 1" }));
    const fields = await screen.findByRole("dialog", { name: "Row 1" });
    const pretty = JSON.stringify({ a: [1, 2] }, null, 2);
    expect(
      within(fields).getByText((_, element) => element?.textContent === pretty, {
        selector: "pre",
      }),
    ).toBeDefined();
    expect(within(fields).getByRole("button", { name: "Copy id" })).toBeDefined();
  },
);

test(
  "Export menus download the bounded positional answer in CSV and JSON",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    const answer = {
      ...RESULT,
      columns: ["value", "value"],
      column_types: ["UInt64", "String"],
      rows: [["9007199254740993", "a,b"]],
    };
    server.use(getRunQueryMockHandler(answer));
    const blobs: Blob[] = [];
    const names: string[] = [];
    vi.spyOn(URL, "createObjectURL").mockImplementation((blob) => {
      if (!(blob instanceof Blob)) throw new Error("download is a Blob");
      blobs.push(blob);
      return "blob:synthetic-export";
    });
    vi.spyOn(URL, "revokeObjectURL").mockImplementation(() => undefined);
    vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
      this: HTMLAnchorElement,
    ) {
      names.push(this.download);
    });
    renderAt("/query?sql=SELECT%201");
    await screen.findByRole("cell", { name: "9007199254740993" });
    fireEvent.click(screen.getByRole("button", { name: "Export" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Download CSV" }));
    fireEvent.click(screen.getByRole("button", { name: "Export" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Download JSON" }));
    expect(names).toEqual(["query.csv", "query.json"]);
    expect(await blobs[0]?.text()).toBe('"value","value"\r\n"9007199254740993","a,b"');
    expect(JSON.parse((await blobs[1]?.text()) ?? "null")).toEqual(answer);
  },
);

test(
  "Cancel request aborts the browser fetch and a late answer cannot become current",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    let finish: () => void = () => {
      throw new Error("query has not started");
    };
    let started = false;
    const signals: AbortSignal[] = [];
    server.use(
      getRunQueryMockHandler(async ({ request }) => {
        signals.push(request.signal);
        started = true;
        await new Promise<void>((resolve) => {
          finish = resolve;
        });
        return RESULT;
      }),
    );
    renderAt("/query?sql=SELECT%201");
    await waitFor(() => expect(started).toBe(true));
    fireEvent.click(screen.getByRole("button", { name: "Cancel request" }));
    await screen.findByText("Browser request cancelled.");
    expect(signals[0]?.aborted).toBe(true);
    await act(async () => {
      finish();
    });
    expect(screen.queryByRole("cell", { name: "9007199254740993" })).toBeNull();
    expect(screen.getByRole("button", { name: "Export" }).hasAttribute("disabled")).toBe(true);
  },
);

test(
  "a failed run retains the last successful answer with its own SQL and range",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    server.use(getRunQueryMockHandler(RESULT));
    renderAt("/query?sql=SELECT%201&range=1h");
    await screen.findByRole("cell", { name: "9007199254740993" });
    await waitFor(() =>
      expect(globalThis.localStorage.getItem("scry.query.history")).toContain("ranAt"),
    );
    server.use(
      http.post(`*${getRunQueryUrl()}`, () =>
        HttpResponse.json(
          {
            type: "/problems/validation",
            title: "Query refused",
            status: 422,
            detail: "Unknown column",
            errors: [],
          },
          { status: 422 },
        ),
      ),
    );
    const editor = EditorView.findFromDOM(screen.getByRole("textbox", { name: "Query SQL" }));
    if (editor === null) throw new Error("missing Query editor");
    await act(async () => {
      editor.dispatch({
        changes: { from: 0, to: editor.state.doc.length, insert: "SELECT missing" },
      });
    });
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    const note = await screen.findByText(/The last result that worked, from/u);
    expect(screen.getByRole("cell", { name: "9007199254740993" })).toBeDefined();
    // The query it answered shows in a card on hover.
    fireEvent.pointerEnter(note, { pointerType: "mouse" });
    fireEvent.mouseEnter(note);
    fireEvent.mouseMove(note);
    await screen.findByText("The query it answered");
    expect(screen.getByText("SELECT 1", { selector: "p" })).toBeDefined();
    expect(screen.getByRole("button", { name: "Export" }).hasAttribute("disabled")).toBe(true);
  },
);

test(
  "recent query actions remove one exact typed query and preserve its neighbors",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    const first = {
      sql: "SELECT {n:UInt64}",
      parameters: [{ name: "n", type: "UInt64", value: "9007199254740993", default: "1" }],
    };
    const second = {
      ...first,
      parameters: [
        {
          ...first.parameters[0],
          name: "n",
          type: "UInt64",
          value: "9007199254740994",
          default: "1",
        },
      ],
    };
    globalThis.localStorage.setItem(
      "scry.query.history",
      JSON.stringify(
        [first, second].map((query) => ({ ...query, ranAt: "2026-01-01T12:00:00.000Z" })),
      ),
    );
    renderAt("/query");
    const recent = await screen.findByRole("region", { name: "Recent queries" });
    const actions = within(recent).getAllByRole("button", { name: `Actions for ${first.sql}` });
    fireEvent.click(actions[0] ?? recent);
    fireEvent.click(await screen.findByRole("menuitem", { name: "Remove" }));
    expect(JSON.parse(globalThis.localStorage.getItem("scry.query.history") ?? "null")).toEqual([
      { ...second, ranAt: "2026-01-01T12:00:00.000Z" },
    ]);
  },
);

test(
  "recent query menus copy, open and explicitly run the exact typed query",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    const query = {
      sql: "SELECT {n:UInt64}",
      parameters: [{ name: "n", type: "UInt64", value: "9007199254740993", default: "1" }],
    };
    const reads: QueryRequest[] = [];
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
    server.use(
      getRunQueryMockHandler(async ({ request }) => {
        reads.push(QueryRequest.parse(await request.json()));
        return RESULT;
      }),
    );
    globalThis.localStorage.setItem(
      "scry.query.history",
      JSON.stringify([{ ...query, ranAt: "2026-01-01T12:00:00.000Z" }]),
    );
    renderAt("/query");
    const action = await screen.findByRole("button", { name: `Actions for ${query.sql}` });
    fireEvent.click(action);
    fireEvent.click(await screen.findByRole("menuitem", { name: "Copy SQL" }));
    await waitFor(() => expect(copies).toEqual([query.sql]));
    fireEvent.click(action);
    fireEvent.click(await screen.findByRole("menuitem", { name: "Open" }));
    await waitFor(() =>
      expect(screen.getByRole("textbox", { name: "Query SQL" }).textContent).toBe(query.sql),
    );
    expect(reads).toHaveLength(0);
    fireEvent.click(action);
    fireEvent.click(await screen.findByRole("menuitem", { name: "Run" }));
    await screen.findByRole("cell", { name: "9007199254740993" });
    expect(reads.map((read) => read.query)).toEqual([{ source: "sql", ...query }]);
  },
);

test(
  "quick queries use the served time column and quote schema identifiers",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    server.use(
      getDescribeSchemaMockHandler({
        tables: [
          {
            name: "synthetic`events",
            engine: "View",
            sorting_key: "",
            comment: "Recorded events",
            columns: [
              { name: "observed`at", type: "DateTime64(9, 'UTC')", comment: "Recorded timestamp" },
            ],
          },
        ],
      }),
    );
    const reads: QueryRequest[] = [];
    server.use(
      getRunQueryMockHandler(async ({ request }) => {
        reads.push(QueryRequest.parse(await request.json()));
        return RESULT;
      }),
    );
    renderAt("/query");
    fireEvent.click(
      await screen.findByRole("button", { name: "Latest 100 rows newest observed`at first" }),
    );
    await screen.findByRole("cell", { name: "9007199254740993" });
    expect(reads[0]?.query).toEqual({
      source: "sql",
      sql: "SELECT * FROM `synthetic``events` ORDER BY `observed``at` DESC LIMIT 100",
      parameters: [],
    });
    fireEvent.click(screen.getByRole("tab", { name: "Library" }));
    fireEvent.click(
      await screen.findByRole("button", { name: "Rows over time per hour, by observed`at" }),
    );
    await waitFor(() => expect(reads).toHaveLength(2));
    expect(reads[1]?.query).toEqual({
      source: "sql",
      sql: "SELECT toStartOfHour(`observed``at`) AS time, count() AS rows FROM `synthetic``events` GROUP BY time ORDER BY time",
      parameters: [],
    });
  },
);

test(
  "the monitor kind menu carries non-parameterized SQL and range to a Match monitor",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    renderAt("/query?range=1h");
    await screen.findByRole("textbox", { name: "Query SQL" });
    fireEvent.click(screen.getByRole("button", { name: "Choose the monitor’s kind" }));
    const match = await screen.findByRole("menuitem", { name: "Match monitor" });
    const url = new URL(match.getAttribute("href") ?? "", "https://example.test");
    expect(url.pathname).toBe("/monitors/new");
    expect(url.searchParams.get("kind")).toBe("match");
    expect(url.searchParams.get("sql")).toBe("SELECT * FROM llm_calls LIMIT 100");
    expect(url.searchParams.get("queryRangeSeconds")).toBe("3600");
    fireEvent.click(match);
    await screen.findByRole("heading", { name: "New monitor" });
    await waitFor(() =>
      expect(screen.getByRole("textbox", { name: "SQL" }).textContent).toContain(
        "SELECT * FROM llm_calls LIMIT 100",
      ),
    );
  },
);

function serveShell() {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getInboxMockHandler({ items: [] }),
    getListAlertsMockHandler({ alerts: [] }),
    getListMonitorsMockHandler({ monitors: [] }),
    getDescribeSchemaMockHandler({
      tables: [
        {
          name: "sessions",
          engine: "View",
          sorting_key: "",
          comment: "One session",
          columns: [{ name: "name", type: "String", comment: "Session name" }],
        },
        {
          name: "physical_table",
          engine: "MergeTree",
          sorting_key: "",
          comment: "Not a records view",
          columns: [],
        },
      ],
    }),
  );
}

function renderAt(path: string) {
  const router = getRouter();
  router.update({
    ...router.options,
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  // TanStack Start's default client uses StrictMode and hydrates the document.
  render(<RouterProvider router={router} />, { container: document, reactStrictMode: true });
  return router;
}

test(
  "shows the Library without running SQL, then runs only on request and carries SQL to Create monitor",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    const reads: QueryRequest[] = [];
    server.use(
      getRunQueryMockHandler(async ({ request }) => {
        reads.push(QueryRequest.parse(await request.json()));
        return RESULT;
      }),
    );
    const router = renderAt("/query?range=1h");
    await screen.findByRole("heading", { name: "Views" });
    expect(screen.queryByText("physical_table")).toBeNull();
    expect(reads).toHaveLength(0);
    fireEvent.click(screen.getByRole("button", { name: "Latest 100 rows" }));
    await screen.findByText("9007199254740993");
    expect(reads).toHaveLength(1);
    expect(reads[0]?.query).toEqual({
      source: "sql",
      sql: "SELECT * FROM `sessions` LIMIT 100",
      parameters: [],
    });
    expect(Date.parse(reads[0]?.range_end ?? "") - Date.parse(reads[0]?.range_start ?? "")).toBe(
      3_600_000,
    );
    expect(await screen.findByText("UInt64")).toBeTruthy();
    const create = screen.getByRole("button", { name: "Create monitor" });
    const url = new URL(create.getAttribute("href") ?? "", "https://example.test");
    expect(url.searchParams.get("sql")).toBe("SELECT * FROM `sessions` LIMIT 100");
    await router.options.context.queryClient.invalidateQueries();
    expect(reads).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    await waitFor(() => expect(reads).toHaveLength(2));
    fireEvent.click(screen.getByRole("button", { name: "Create monitor" }));
    await screen.findByRole("heading", { name: "New monitor" });
    await waitFor(() =>
      expect(document.querySelector(".cm-content")?.textContent).toContain(
        "SELECT * FROM `sessions` LIMIT 100",
      ),
    );
  },
);

test(
  "a linked query runs once and a refusal appears inline and in Results without retry",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    let reads = 0;
    server.use(
      http.post(`*${getRunQueryUrl()}`, () => {
        reads += 1;
        return HttpResponse.json(
          {
            type: "/problems/validation",
            title: "Query refused",
            status: 422,
            detail: null,
            errors: [{ field: "/query", message: "Unknown column synthetic_missing" }],
          },
          { status: 422 },
        );
      }),
    );
    renderAt(
      `/query?sql=${encodeURIComponent(JSON.stringify("SELECT synthetic_missing FROM sessions"))}`,
    );
    await waitFor(() =>
      expect(screen.getAllByText("Unknown column synthetic_missing")).toHaveLength(2),
    );
    expect(reads).toBe(1);
    fireEvent.click(screen.getByRole("tab", { name: "Library" }));
    expect(
      await screen.findByRole("button", { name: "SELECT synthetic_missing FROM sessions" }),
    ).toBeTruthy();
    expect(reads).toBe(1);
  },
);

test(
  "every explicit run reads again after returning to SQL cached over an absolute range",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    const reads: QueryRequest[] = [];
    server.use(
      getRunQueryMockHandler(async ({ request }) => {
        reads.push(QueryRequest.parse(await request.json()));
        return { ...RESULT, rows: [["synthetic-tool", String(reads.length)]] };
      }),
    );
    renderAt(`/query?range=${encodeURIComponent("2026-01-01T00:00:00Z/2026-01-01T01:00:00Z")}`);
    async function runSql(sql: string, readCount: number) {
      const editor = EditorView.findFromDOM(
        await screen.findByRole("textbox", { name: "Query SQL" }),
      );
      if (editor === null) throw new Error("the Query SQL editor has no view");
      await act(async () => {
        editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: sql } });
      });
      fireEvent.click(screen.getByRole("button", { name: "Run" }));
      await waitFor(() => expect(reads).toHaveLength(readCount));
      await screen.findByRole("cell", { name: String(readCount) });
    }
    await runSql("SELECT 1", 1);
    await runSql("SELECT 2", 2);
    await runSql("SELECT 1", 3);
    expect(
      reads.map(({ range_start, range_end, query }) => ({ range_start, range_end, query })),
    ).toEqual(
      ["SELECT 1", "SELECT 2", "SELECT 1"].map((sql) => ({
        range_start: "2026-01-01T00:00:00.000Z",
        range_end: "2026-01-01T01:00:00.000Z",
        query: { source: "sql", sql, parameters: [] },
      })),
    );
  },
);

test(
  "overlong SQL stays in the editor without running or replacing the last valid link",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    const reads: QueryRequest[] = [];
    server.use(
      getRunQueryMockHandler(async ({ request }) => {
        reads.push(QueryRequest.parse(await request.json()));
        return RESULT;
      }),
    );
    const router = renderAt("/query?sql=SELECT%201");
    await screen.findByText("9007199254740993");
    const editor = EditorView.findFromDOM(
      await screen.findByRole("textbox", { name: "Query SQL" }),
    );
    if (editor === null) throw new Error("the Query SQL editor has no view");
    const longSql = "SELECT 2 --".padEnd(100_001, "x");
    await act(async () =>
      editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: longSql } }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    await screen.findByText(/SQL exceeds 100,000 characters/u, {}, { timeout: 2_000 });
    await act(async () => {
      fireEvent.keyDown(editor.contentDOM, { key: "Enter", ctrlKey: true });
      fireEvent.keyDown(editor.contentDOM, { key: "Enter", metaKey: true });
    });
    expect(editor.state.doc.toString()).toBe(longSql);
    expect(router.state.location.search.sql).toBe("SELECT 1");
    expect(reads).toHaveLength(1);

    const acceptedSql = longSql.slice(0, 100_000);
    await act(async () =>
      editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: acceptedSql } }),
    );
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    await waitFor(() => expect(reads).toHaveLength(2));
    expect(reads[1]?.query).toEqual({ source: "sql", sql: acceptedSql, parameters: [] });
  },
);

test("the response contract requires column types rather than guessing types from cell values", () => {
  expect(QueryResult.safeParse(RESULT).success).toBe(true);
  expect(
    QueryResult.safeParse({
      columns: RESULT.columns,
      rows: RESULT.rows,
      read: RESULT.read,
      is_truncated: false,
    }).success,
  ).toBe(false);
});

test(
  "typed links, copies and reload retain exact bindings and the canonical range",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    const reads: QueryRequest[] = [];
    server.use(
      getRunQueryMockHandler(async ({ request }) => {
        reads.push(QueryRequest.parse(await request.json()));
        return RESULT;
      }),
    );
    const parameters = [
      { name: "n", type: "UInt64", value: "9007199254740993", default: "01" },
      { name: "d", type: "Decimal(20, 4)", value: "001.2300", default: "0.0000" },
      { name: "s", type: "String", value: "", default: "雪 🌍 " },
    ];
    const sql = "SELECT {n:UInt64}, {d:Decimal(20, 4)}, {s:String}";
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
    const router = renderAt(
      `/query?sql=${encodeURIComponent(sql)}&parameters=${encodeURIComponent(JSON.stringify(parameters))}&range=1h`,
    );
    await screen.findByText("9007199254740993");
    expect(reads[0]?.query).toEqual({ source: "sql", sql, parameters });
    expect(router.state.location.search.parameters).toEqual(parameters);
    expect(
      screen.getByRole("button", { name: "Create monitor" }).getAttribute("aria-disabled"),
    ).toBe("true");
    fireEvent.click(screen.getByRole("button", { name: "Copy link" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Copy link, relative time" }));
    await screen.findByText("Link copied.");
    fireEvent.click(screen.getByRole("button", { name: "Copy link" }));
    fireEvent.click(await screen.findByRole("menuitem", { name: "Copy absolute time" }));
    await waitFor(() => expect(copies).toHaveLength(2));
    const relative = new URL(copies[0] ?? "");
    const absolute = new URL(copies[1] ?? "");
    expect(JSON.parse(relative.searchParams.get("parameters") ?? "null")).toEqual(parameters);
    expect(JSON.parse(absolute.searchParams.get("parameters") ?? "null")).toEqual(parameters);
    expect(relative.searchParams.get("range")).toBe("1h");
    const expectedRange = `${reads[0]?.range_start}/${reads[0]?.range_end}`;
    expect(absolute.searchParams.get("range")).toBe(expectedRange.replaceAll(".000Z", "Z"));
    const editor = EditorView.findFromDOM(
      await screen.findByRole("textbox", { name: "Query SQL" }),
    );
    if (editor === null) throw new Error("the Query SQL editor has no view");
    const changedSql = sql.replace("{n:UInt64}", "{n:Int64}");
    await act(async () =>
      editor.dispatch({ changes: { from: 0, to: editor.state.doc.length, insert: changedSql } }),
    );
    await screen.findByText("Binding n must match a SQL placeholder and its exact type.");
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    expect(editor.state.doc.toString()).toBe(changedSql);
    expect(reads).toHaveLength(1);
    cleanup();
    renderAt(`${absolute.pathname}${absolute.search}`);
    await waitFor(() => expect(reads).toHaveLength(2));
    expect(reads[1]).toEqual(reads[0]);
  },
);

test("invalid binding links show an error and execute no query", RENDER_TIMEOUT, async () => {
  serveShell();
  let reads = 0;
  server.use(
    getRunQueryMockHandler(() => {
      reads += 1;
      return RESULT;
    }),
  );
  const binding = { name: "n", type: "UInt64", value: "1", default: "9" };
  for (const search of [
    { sql: "SELECT {n:UInt64}" },
    { sql: "SELECT {n:UInt64}", parameters: [{ name: "n", type: "UInt64", default: "9" }] },
    { sql: "SELECT {n:UInt64}", parameters: [binding, binding] },
    { sql: "SELECT {n:UInt64}, {n:Int64}", parameters: [binding] },
    { parameters: [binding] },
  ]) {
    const encoded = new URLSearchParams(
      Object.entries(search).map(([key, value]) => [
        key,
        typeof value === "string" ? value : JSON.stringify(value),
      ]),
    );
    renderAt(`/query?${encoded.toString()}`);
    // oxlint-disable-next-line no-await-in-loop -- Each invalid route owns the document until cleanup.
    await screen.findByRole("alert");
    expect(screen.queryByRole("textbox", { name: "Query SQL" })).toBeNull();
    expect(reads).toBe(0);
    cleanup();
  }
});

test("old invalid history is replaced in place by the next typed run", RENDER_TIMEOUT, async () => {
  serveShell();
  server.use(getRunQueryMockHandler(RESULT));
  globalThis.localStorage.setItem(
    "scry.query.history",
    JSON.stringify([{ sql: "SELECT 7", parameters: [] }]),
  );
  renderAt("/query?range=1h");
  await screen.findByRole("button", {
    name: "Recent queries could not be read. New runs will replace invalid history.",
  });
  fireEvent.click(await screen.findByRole("button", { name: "Latest 100 rows" }));
  await screen.findByText("9007199254740993");
  await waitFor(() => {
    const saved = z
      .array(recentQuery)
      .parse(JSON.parse(globalThis.localStorage.getItem("scry.query.history") ?? "null"));
    expect(saved.map(({ sql, parameters }) => ({ sql, parameters }))).toEqual([
      { sql: "SELECT * FROM `sessions` LIMIT 100", parameters: [] },
    ]);
    expect(saved[0]?.ranAt).toBeDefined();
  });
});

test("a run this browser can't save to history says so", RENDER_TIMEOUT, async () => {
  serveShell();
  server.use(getRunQueryMockHandler(RESULT));
  // Storage that reads but refuses every write, as a full one does.
  vi.stubGlobal("localStorage", {
    getItem: () => null,
    setItem: () => {
      throw new DOMException("storage is full", "QuotaExceededError");
    },
    removeItem: () => undefined,
    clear: () => undefined,
  });
  let historyChanges = 0;
  const countChange = () => {
    historyChanges += 1;
  };
  globalThis.addEventListener("query-history", countChange);
  onTestFinished(() => globalThis.removeEventListener("query-history", countChange));
  renderAt("/query?range=1h");

  fireEvent.click(await screen.findByRole("button", { name: "Latest 100 rows" }));
  await screen.findByText("9007199254740993");
  fireEvent.click(screen.getByRole("tab", { name: "Library" }));
  await screen.findByRole("button", {
    name: "Recent queries could not be saved in this browser.",
  });
  expect(historyChanges).toBe(0);
});

test(
  "binding changes and typed history restore exact queries without automatic execution",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(new Date("2026-01-01T12:00:00Z"));
    const reads: QueryRequest[] = [];
    server.use(
      getRunQueryMockHandler(async ({ request }) => {
        reads.push(QueryRequest.parse(await request.json()));
        return { ...RESULT, rows: [["synthetic-tool", String(reads.length)]] };
      }),
    );
    const sql = "SELECT {n:UInt64}";
    const first = {
      sql,
      parameters: [{ name: "n", type: "UInt64", value: "9007199254740993", default: "1" }],
    };
    const second = {
      sql,
      parameters: [
        {
          ...first.parameters[0],
          name: "n",
          type: "UInt64",
          value: "9007199254740994",
          default: "2",
        },
      ],
    };
    const stringQuery = {
      sql: "SELECT {n:String}",
      parameters: [{ name: "n", type: "String", value: "9007199254740993", default: "" }],
    };
    globalThis.localStorage.setItem(
      "scry.query.history",
      JSON.stringify(
        [first, second, stringQuery].map((query) => ({
          ...query,
          ranAt: "2026-01-01T12:00:00.000Z",
        })),
      ),
    );
    const router = renderAt("/query?range=1h");
    await screen.findByRole("heading", { name: "Recent queries" });
    for (const [query, count] of [
      [first, 1],
      [second, 2],
      [stringQuery, 3],
      [first, 4],
    ] as const) {
      fireEvent.click(
        screen.getByRole("button", {
          name: `${query.sql} ${query.parameters[0]?.name}:${query.parameters[0]?.type} = ${JSON.stringify(query.parameters[0]?.value)}`,
        }),
      );
      expect(reads).toHaveLength(count - 1);
      expect(router.state.location.search.range).toBe("1h");
      fireEvent.click(screen.getByRole("button", { name: "Run" }));
      // oxlint-disable-next-line no-await-in-loop -- Each explicit run must finish before the next history selection.
      await screen.findByRole("cell", { name: String(count) });
      expect(reads.at(-1)?.query).toEqual({ source: "sql", ...query });
      fireEvent.click(screen.getByRole("tab", { name: "Library" }));
    }
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    await waitFor(() => expect(reads).toHaveLength(5));
    await screen.findByRole("cell", { name: "5" });
    expect(reads[4]?.query).toEqual({ source: "sql", ...first });
    await act(async () =>
      router.navigate({
        to: "/query",
        search: (previous) => ({ ...previous, sql: undefined, parameters: [] }),
      }),
    );
    await screen.findByRole("heading", { name: "Views" });
    expect(reads).toHaveLength(5);
    await act(async () =>
      router.navigate({ to: "/query", search: (previous) => ({ ...previous, ...first }) }),
    );
    await screen.findByRole("cell", { name: "6" });
    expect(reads).toHaveLength(6);
    expect(reads[5]?.query).toEqual({ source: "sql", ...first });
    expect(reads.map(({ range_start, range_end }) => [range_start, range_end])).toEqual(
      Array.from({ length: 6 }, () => ["2026-01-01T11:00:00.000Z", "2026-01-01T12:00:00.000Z"]),
    );
    expect(JSON.parse(globalThis.localStorage.getItem("scry.query.history") ?? "null")).toEqual([
      { ...first, ranAt: "2026-01-01T12:00:00.000Z" },
      { ...stringQuery, ranAt: "2026-01-01T12:00:00.000Z" },
      { ...second, ranAt: "2026-01-01T12:00:00.000Z" },
    ]);
  },
);

test(
  "leaving the page before a clicked Run dispatches sends no request",
  RENDER_TIMEOUT,
  async () => {
    serveShell();
    let reads = 0;
    server.use(
      getRunQueryMockHandler(() => {
        reads += 1;
        return RESULT;
      }),
    );
    renderAt("/query?sql=SELECT%201&range=1h");
    // StrictMode sets the page's run up twice; one request answers it.
    await screen.findByRole("cell", { name: "9007199254740993" });
    expect(reads).toBe(1);

    // Leaving the page in the same task as Run, before the run dispatches, cancels it.
    fireEvent.click(screen.getByRole("button", { name: "Run" }));
    cleanup();
    // test-wait: observe a dispatch window after cancellation.
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(reads).toBe(1);
  },
);
