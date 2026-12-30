import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import type { ReactElement } from "react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { SidebarSlotContext } from "#/components/shell/sidebar-facets";
import { saveWidths, setReaderWidth } from "#/components/ui/column-widths";
import { ToolFilters } from "./tool-filters";
import { ToolTable } from "./tool-table";
import { toolsSearchSchema } from "./tool-queries";
import type { ToolRow } from "./tool-rows";

/** The table and its page filters share the same rows and URL. */
function TableWithFilters({ rows, isPending }: { rows: readonly ToolRow[]; isPending: boolean }) {
  return (
    <>
      <ToolFilters
        ref={null}
        rows={rows}
        countsStatus={isPending ? "pending" : "success"}
        callsByHarness={new Map()}
      />
      <ToolTable
        rows={rows}
        isPending={isPending}
        pendingTrends={new Set()}
        isDecisionPending={false}
        warning={null}
      />
    </>
  );
}

afterEach(() => {
  cleanup();
  document.body.replaceChildren();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  localStorage.clear();
});

test("a harness with no calls offers a way back to the whole range", async () => {
  const router = await renderTable(
    <TableWithFilters rows={[]} isPending={false} />,
    "/tools?harness=codex",
  );
  expect(screen.getByText("No tools match these filters.")).toBeTruthy();
  await press(screen.getByRole("button", { name: "Clear filters: Codex" }));
  expect(router.state.location.search).not.toHaveProperty("harness");
  expect(screen.getByText("No tool calls in this range")).toBeTruthy();
});

/**
 * Renders `table` in a router that has the Tools route, whose search holds its view, and the tool
 * page's path, which its rows link to. Returns the router, for the URL the view writes.
 */
async function renderTable(table: ReactElement, url = "/tools") {
  const rootRoute = createRootRoute({ component: () => table });
  const toolsRoute = createRoute({
    getParentRoute: () => rootRoute,
    path: "/tools/",
    validateSearch: toolsSearchSchema,
  });
  const toolRoute = createRoute({ getParentRoute: () => rootRoute, path: "/tools/$toolId" });
  const router = createRouter({
    routeTree: rootRoute.addChildren([toolsRoute, toolRoute]),
    history: createMemoryHistory({ initialEntries: [url] }),
  });
  await router.load();
  // The table's filters render in the sidebar, which the shell lends them.
  const sidebar = document.body.appendChild(document.createElement("div"));
  render(
    <SidebarSlotContext value={{ target: sidebar, register: () => undefined }}>
      <RouterProvider router={router} />
    </SidebarSlotContext>,
  );
  return router;
}

/** Clicks `target`, then lets the navigation a view pick makes settle. */
async function press(target: Element) {
  await act(async () => {
    fireEvent.click(target);
  });
}

/** The hover card `trigger` opens, once it has. */
async function hoverCard(trigger: Element | null | undefined): Promise<HTMLElement> {
  if (trigger === null || trigger === undefined) throw new Error("no trigger");
  fireEvent.pointerEnter(trigger, { pointerType: "mouse" });
  fireEvent.mouseEnter(trigger);
  fireEvent.mouseMove(trigger);
  return waitFor(() => {
    const card = document.querySelector<HTMLElement>("[data-slot=tooltip-content]");
    if (card === null) throw new Error("no hover card");
    return card;
  });
}

function row(id: string, overrides: Partial<ToolRow>): ToolRow {
  return {
    id,
    kind: "builtin",
    name: id,
    ref: { kind: overrides.kind ?? "builtin", name: id },
    harness: null,
    calls: 10,
    failures: 0,
    failureRate: 0,
    denied: 0,
    totalMs: 100,
    p50Ms: 10,
    p95Ms: 20,
    p99Ms: null,
    executionP50Ms: null,
    executionP95Ms: null,
    executionP99Ms: null,
    permissionCheckP95Ms: null,
    previousP95Ms: null,
    resultBytesP95: null,
    wait: { count: 0, ms: 0, p95Ms: null },
    decisions: null,
    outcome: null,
    attributed: null,
    contextTokens: null,
    contextCost: null,
    trend: null,
    problems: [],
    ...overrides,
  };
}

const ROWS = [
  row("Bash", { calls: 900 }),
  row("jq", {
    kind: "shell",
    calls: 20,
    failures: 6,
    failureRate: 0.3,
    problems: [{ label: "Failing", level: "critical" }],
  }),
  row("linear", { kind: "mcp", calls: 50 }),
];

/** The names of the table's body rows, top to bottom. */
function rowNames(): string[] {
  return screen
    .getAllByRole("row")
    .slice(1)
    .map((tableRow) => within(tableRow).getAllByRole("cell")[0]?.textContent ?? "");
}

/** The header of the column named `header`. */
function columnHeader(header: string): HTMLElement {
  const found = screen.getAllByRole("columnheader").find((column) => column.textContent === header);
  if (found === undefined) throw new Error(`no ${header} column`);
  return found;
}

/** The cell of the row named `name` in the column named `header`. */
function cellOf(name: string, header: string): HTMLElement | undefined {
  const at = screen.getAllByRole("columnheader").indexOf(columnHeader(header));
  return screen
    .getAllByRole("row")
    .map((tableRow) => within(tableRow).queryAllByRole("cell"))
    .find((cells) => cells[0]?.textContent === name)?.[at];
}

/** The text of the cell under `header` in the body row named `name`. */
function cellText(name: string, header: string): string | null | undefined {
  return cellOf(name, header)?.textContent;
}

test("a row with a problem is pinned first with its label and its status's tint, whatever the order", async () => {
  const slower = row("Grep", { calls: 30, problems: [{ label: "Slower", level: "warning" }] });
  await renderTable(<TableWithFilters rows={[...ROWS, slower]} isPending={false} />);
  expect(rowNames()).toEqual(["jq· Failing", "Grep· Slower", "Bash", "linear"]);

  // Sorting by name keeps the problem rows on top.
  await press(screen.getByRole("button", { name: "Name" }));
  expect(rowNames()).toEqual(["jq· Failing", "Grep· Slower", "Bash", "linear"]);

  const [failingRow, slowerRow, healthyRow] = screen.getAllByRole("row").slice(1);
  expect(failingRow?.className).toContain("bg-critical-tint");
  expect(slowerRow?.className).toContain("bg-warning-tint");
  expect(healthyRow?.className).not.toMatch(/-tint/u);
});

test("the Kind filter shows one kind, and With a problem only its rows with a problem", async () => {
  await renderTable(<TableWithFilters rows={ROWS} isPending={false} />);
  await press(screen.getByRole("checkbox", { name: "MCP servers" }));
  expect(rowNames()).toEqual(["linear"]);
  const problems = screen.getByRole("checkbox", { name: "With a problem" });
  await press(problems);
  expect(problems).toHaveProperty("checked", true);
  expect(rowNames()).toEqual([]);
  await press(screen.getByRole("button", { name: "Clear Kind" }));
  expect(rowNames()).toEqual(["jq· Failing"]);
  await press(problems);
  expect(rowNames()).toContain("linear");
});

/** `count` rows with a problem, called `prefix-0` onwards, the first called most. */
function problemRows(prefix: string, count: number): ToolRow[] {
  return Array.from({ length: count }, (_, i) =>
    row(`${prefix}-${String(i)}`, {
      calls: 100 - i,
      failures: 30,
      failureRate: 0.3,
      problems: [{ label: "Failing", level: "critical" }],
    }),
  );
}

test("past five problem rows, one row names the rest and filters to them; past ten rows, the rest fold", async () => {
  const failing = problemRows("failing", 7);
  const healthy = Array.from({ length: 20 }, (_, i) =>
    row(`healthy-${String(i)}`, { calls: 50 - i }),
  );
  await renderTable(<TableWithFilters rows={[...healthy, ...failing]} isPending={false} />);

  expect(rowNames().slice(0, 6)).toEqual([
    "failing-0· Failing",
    "failing-1· Failing",
    "failing-2· Failing",
    "failing-3· Failing",
    "failing-4· Failing",
    "2 more tools have problems: show only the tools with problems",
  ]);
  // Ten rows of the 25 listed, then the row that shows the rest.
  expect(rowNames()).toHaveLength(12);
  await press(screen.getByRole("button", { name: "Show all 25 rows" }));
  expect(rowNames()).toHaveLength(27);

  await press(screen.getByRole("button", { name: /2 more tools have problems/ }));
  expect(rowNames().filter((name) => name.startsWith("failing-"))).toHaveLength(7);
  expect(rowNames().some((name) => name.startsWith("healthy-"))).toBe(false);
});

test("the Problems filter lists every row with a problem, past ten, with no Show all", async () => {
  await renderTable(
    <TableWithFilters
      rows={[row("Bash", { calls: 900 }), ...problemRows("failing", 12)]}
      isPending={false}
    />,
  );
  await press(screen.getByRole("checkbox", { name: "With a problem" }));

  expect(rowNames()).toHaveLength(12);
  expect(rowNames().every((name) => name.startsWith("failing-"))).toBe(true);
  expect(screen.queryByRole("button", { name: /Show all/u })).toBeNull();
});

test("showing all rows holds for one filter; another filter starts folded", async () => {
  const builtins = Array.from({ length: 12 }, (_, i) =>
    row(`builtin-${String(i)}`, { calls: 50 - i }),
  );
  const shells = Array.from({ length: 12 }, (_, i) =>
    row(`shell-${String(i)}`, { kind: "shell", calls: 50 - i }),
  );
  await renderTable(<TableWithFilters rows={[...builtins, ...shells]} isPending={false} />);
  await press(screen.getByRole("button", { name: "Show all 24 rows" }));
  expect(rowNames()).toHaveLength(25);

  await press(screen.getByRole("checkbox", { name: "Shell programs" }));
  expect(rowNames()).toHaveLength(11);
  expect(screen.getByRole("button", { name: "Show all 12 rows" })).toBeTruthy();
});

test("j past the last row shown focuses Show all, which unfolds the rest", async () => {
  const healthy = Array.from({ length: 12 }, (_, i) =>
    row(`healthy-${String(i)}`, { calls: 50 - i }),
  );
  await renderTable(<TableWithFilters rows={healthy} isPending={false} />);
  const lastShown = screen.getAllByRole("row")[10];
  if (lastShown === undefined) throw new Error("no tenth row");
  lastShown.focus();
  fireEvent.keyDown(lastShown, { key: "j" });

  const showAll = screen.getByRole("button", { name: "Show all 12 rows" });
  expect(document.activeElement).toBe(showAll);
  await press(showAll);
  expect(rowNames()).toHaveLength(13);
  expect(document.activeElement).toBe(screen.getByRole("button", { name: "Show fewer" }));
});

test("while the table loads, it shows its skeleton and no Show all row", async () => {
  const healthy = Array.from({ length: 20 }, (_, i) =>
    row(`healthy-${String(i)}`, { calls: 50 - i }),
  );
  await renderTable(<TableWithFilters rows={healthy} isPending />);

  expect(screen.queryByRole("button", { name: /^Show all/ })).toBeNull();
});

test("a row links to its tool's page, and a row that names no tool opens nothing", async () => {
  await renderTable(
    <TableWithFilters
      rows={[row("Read", {}), row("Unknown tool", { ref: null })]}
      isPending={false}
    />,
  );
  expect(screen.getByRole("link", { name: "Read" }).getAttribute("href")).toMatch(
    /^\/tools\/builtin(:|%3A)Read$/u,
  );
  expect(screen.queryByRole("link", { name: "Unknown tool" })).toBeNull();
});

test("a row names its harness for screen readers and by its logo's hover card", async () => {
  await renderTable(
    <TableWithFilters rows={[row("Read", { harness: "claude-code" })]} isPending={false} />,
  );
  const mark = screen.getByText("Claude Code:").parentElement;
  expect((await hoverCard(mark)).textContent).toBe("Claude Code");
});

test("p95 shows the share that is waiting only where the row's waits tell it", async () => {
  await renderTable(
    <TableWithFilters
      rows={[
        row("Bash", { p95Ms: 10_000, wait: { count: 3, ms: 9000, p95Ms: 2500 } }),
        row("Read", { p95Ms: 10_000 }),
      ]}
      isPending={false}
    />,
  );
  const card = await hoverCard(cellOf("Bash", "p95")?.querySelector("[data-slot=tooltip-trigger]"));
  expect(card.textContent).toBe(
    "p95, including permission waitsExecution7.50 sPermission wait2.50 sThe wait is the p95 of the waits.",
  );
  expect(cellOf("Read", "p95")?.querySelector("[data-slot=tooltip-trigger]")).toBeNull();
  expect(cellText("Read", "p95")).toBe("10.0 s");
});

test.each([
  { name: "with a p95 of its calls", p95Ms: 400, reads: "400 ms" },
  { name: "whose calls have no p95", p95Ms: null, reads: "–" },
])("p95's hover names the permission check's p95 on a row $name", async ({ p95Ms, reads }) => {
  await renderTable(
    <TableWithFilters
      rows={[row("Grep", { p95Ms, permissionCheckP95Ms: 25 })]}
      isPending={false}
    />,
  );
  expect(cellText("Grep", "p95")).toBe(reads);
  const card = await hoverCard(cellOf("Grep", "p95")?.querySelector("[data-slot=tooltip-trigger]"));
  expect(card.textContent).toBe(
    "p95, including permission waitsPermission check p9525 msThe check is how long Claude Code took to decide a call.",
  );
});

test("Decisions shows the denied count, how the calls were decided in a hover card, or not asked when none were asked", async () => {
  await renderTable(
    <TableWithFilters
      rows={[
        row("Bash", {
          calls: 100,
          denied: 10,
          decisions: { unasked: 70, asked: 20, denied: 10 },
        }),
        row("Read", { decisions: { unasked: 10, asked: 0, denied: 0 } }),
        row("Explore", { kind: "subagent", denied: 2 }),
      ]}
      isPending={false}
    />,
  );
  expect(cellText("Bash", "Decisions")).toBe("10 denied");
  const card = await hoverCard(
    cellOf("Bash", "Decisions")?.querySelector("[data-slot=tooltip-trigger]"),
  );
  expect(card.textContent).toBe("Not asked70Asked and allowed20Denied10");
  expect(cellText("Read", "Decisions")).toBe("not asked");
  // A kind whose waits aren't told apart keeps the denied count alone.
  expect(cellText("Explore", "Decisions")).toBe("2");
});

test("a phone keeps the Calls width across sorting by p95 and back", async () => {
  const matchMedia = globalThis.matchMedia.bind(globalThis);
  vi.stubGlobal("matchMedia", (query: string) =>
    matchMedia(query.startsWith("(width <") ? "all" : query),
  );
  const router = await renderTable(<TableWithFilters rows={ROWS} isPending={false} />);
  const calls = columnHeader("Calls");
  const table = calls.closest("table");
  if (!(calls instanceof HTMLTableCellElement) || table === null)
    throw new Error("missing Calls column");
  expect(screen.getAllByRole("columnheader")).toHaveLength(3);
  setReaderWidth(calls, 126);
  saveWidths(table);
  const checkWidth = async (sort: "p95" | undefined) => {
    await act(async () => {
      await router.navigate({ to: "/tools", search: { sort } });
    });
    await waitFor(() => {
      expect(columnHeader(sort ?? "Unsuccessful")).toBeDefined();
      expect(table.hasAttribute("data-resized")).toBe(true);
      expect(columnHeader("Calls").style.width).toBe("126px");
    });
  };
  await checkWidth("p95");
  const p95 = columnHeader("p95");
  if (!(p95 instanceof HTMLTableCellElement)) throw new Error("missing p95 column");
  setReaderWidth(p95, 118);
  saveWidths(table);
  await checkWidth(undefined);
  saveWidths(table);
  await checkWidth("p95");
  expect(columnHeader("p95").style.width).toBe("118px");
});

test("an empty trend sorts as zero before measured calls, with unavailable readings last", async () => {
  const rows = [
    row("Missing", { trend: null }),
    row("Read", { trend: [4, 5] }),
    row("Quiet", { trend: [] }),
  ];
  await renderTable(
    <TableWithFilters rows={rows} isPending={false} />,
    "/tools?sort=trend&direction=ascending",
  );
  expect(rowNames()).toEqual(["Quiet", "Read", "Missing"]);
  expect(cellText("Quiet", "7 days")).toBe("0");
});

test("when all trends fail, the table still ranks by calls and labels that order", async () => {
  await renderTable(
    <TableWithFilters
      rows={[row("Bash", { calls: 3 }), row("Read", { calls: 40 })]}
      isPending={false}
    />,
    "/tools?sort=trend",
  );
  expect(rowNames()).toEqual(["Read", "Bash"]);
  expect(screen.getByText("2 tools by calls")).toBeTruthy();
  const calls = screen.getByRole("columnheader", { name: "Calls" });
  expect(calls.getAttribute("aria-sort")).toBe("descending");
});

test("sorting by Decisions follows the denied count the cell shows, aborted calls included", async () => {
  await renderTable(
    <TableWithFilters
      rows={[
        row("rule", { denied: 1, decisions: { unasked: 9, asked: 0, denied: 1 } }),
        // Its call was aborted, which `denied_count` doesn't count, but the cell does.
        row("abort", { denied: 0, decisions: { unasked: 7, asked: 0, denied: 3 } }),
        row("none", { denied: 0, decisions: { unasked: 10, asked: 0, denied: 0 } }),
      ]}
      isPending={false}
    />,
  );
  await press(screen.getByRole("button", { name: "Decisions" }));
  expect(rowNames()).toEqual(["abort", "rule", "none"]);
});

test("sorting by Waits ranks the tools by the time their calls waited for permission", async () => {
  await renderTable(
    <TableWithFilters
      rows={[
        row("few", { wait: { count: 1, ms: 500, p95Ms: 500 } }),
        row("none", { wait: { count: 0, ms: 0, p95Ms: null } }),
        // More waits, but shorter ones, than "long".
        row("many", { wait: { count: 9, ms: 4500, p95Ms: 600 } }),
        row("long", { wait: { count: 2, ms: 9000, p95Ms: 5000 } }),
      ]}
      isPending={false}
    />,
  );
  await press(screen.getByRole("button", { name: "Waits" }));
  expect(rowNames()).toEqual(["long", "many", "few", "none"]);
});

test("the sort, the kinds and the Problems filter are in the URL, and a link to it restores them", async () => {
  const router = await renderTable(<TableWithFilters rows={ROWS} isPending={false} />);
  await press(screen.getByRole("button", { name: "Name" }));
  await press(screen.getByRole("checkbox", { name: "Shell programs" }));
  await waitFor(() => {
    expect(router.state.location.search).toEqual({
      sort: "name",
      direction: "ascending",
      kind: ["shell"],
    });
  });
  cleanup();

  // Opening the URL again, as Back from a tool's page does.
  await renderTable(
    <TableWithFilters rows={ROWS} isPending={false} />,
    "/tools?sort=name&kind=%5B%22shell%22%5D",
  );
  expect(rowNames()).toEqual(["jq· Failing"]);
  await press(screen.getByRole("button", { name: "Reset view" }));
  await waitFor(() => {
    expect(rowNames()).toEqual(["jq· Failing", "Bash", "linear"]);
  });
});

test("a sort or filter the URL can't hold is dropped", async () => {
  await renderTable(
    <TableWithFilters rows={ROWS} isPending={false} />,
    "/tools?sort=nonsense&direction=up&kind=%5B%22nope%22%5D&problems=maybe",
  );
  expect(rowNames()).toEqual(["jq· Failing", "Bash", "linear"]);
});
