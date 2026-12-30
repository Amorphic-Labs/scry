import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, onTestFinished, test, vi } from "vite-plus/test";
import { createRef, use } from "react";
import { setAppearance } from "#/lib/appearance";
import { RowFocusContext } from "./row-tooltip";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "./table";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

test("a sortable header names its column's order and sorts when pressed", () => {
  const onSort = vi.fn<() => void>();
  render(
    <Table>
      <TableHeader>
        <TableRow>
          <TableHead sort={{ direction: "none", onSort: () => undefined }}>Model</TableHead>
          <TableHead variant="numeric" sort={{ direction: "descending", onSort }}>
            Spend
          </TableHead>
        </TableRow>
      </TableHeader>
    </Table>,
  );

  const spend = screen.getByRole("columnheader", { name: "Spend" });
  expect(spend.getAttribute("aria-sort")).toBe("descending");
  expect(screen.getByRole("columnheader", { name: "Model" }).getAttribute("aria-sort")).toBe(
    "none",
  );
  fireEvent.click(screen.getByRole("button", { name: "Spend" }));
  expect(onSort).toHaveBeenCalledOnce();
});

test("a selected row is marked as the current one", () => {
  render(
    <Table>
      <TableBody>
        <TableRow>
          <TableCell>ses_1</TableCell>
        </TableRow>
        <TableRow isSelected>
          <TableCell>ses_2</TableCell>
        </TableRow>
      </TableBody>
    </Table>,
  );
  const [first, second] = screen.getAllByRole("row");
  expect(first?.getAttribute("aria-current")).toBeNull();
  expect(second?.getAttribute("aria-current")).toBe("true");
  expect(second?.dataset["state"]).toBe("selected");
});

test("a row pinned for a problem takes its status's tint", () => {
  render(
    <Table>
      <TableBody>
        <TableRow level="critical">
          <TableCell>Bash</TableCell>
        </TableRow>
        <TableRow level="warning">
          <TableCell>jq</TableCell>
        </TableRow>
        <TableRow>
          <TableCell>Read</TableCell>
        </TableRow>
      </TableBody>
    </Table>,
  );
  const [critical, warning, healthy] = screen.getAllByRole("row");
  expect(critical?.classList.contains("bg-critical-tint")).toBe(true);
  expect(critical?.classList.contains("bg-warning-tint")).toBe(false);
  expect(warning?.classList.contains("bg-warning-tint")).toBe(true);
  expect(warning?.classList.contains("bg-critical-tint")).toBe(false);
  expect(healthy?.className).not.toMatch(/tint/u);
});

test("j and k move the focus between the rows' links", () => {
  render(
    <Table>
      <TableBody>
        {["ses_1", "ses_2", "ses_3"].map((id) => (
          <TableRow key={id}>
            <TableCell>
              <a href={`/sessions/${id}`}>{id}</a>
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>,
  );
  const link = (name: string) => screen.getByRole("link", { name });

  link("ses_1").focus();
  fireEvent.keyDown(link("ses_1"), { key: "j" });
  expect(document.activeElement).toBe(link("ses_2"));
  fireEvent.keyDown(link("ses_2"), { key: "j" });
  fireEvent.keyDown(link("ses_3"), { key: "j" });
  expect(document.activeElement).toBe(link("ses_3"));
  fireEvent.keyDown(link("ses_3"), { key: "k" });
  expect(document.activeElement).toBe(link("ses_2"));
});

function RowFocusText() {
  return use(RowFocusContext) ? "row focused" : "row not focused";
}

test("only the row's own target opens its row tooltips, not another button in it", () => {
  render(
    <Table>
      <TableBody>
        {["ses_1", "ses_2"].map((id) => (
          <TableRow key={id}>
            <TableCell>
              <a href={`/sessions/${id}`}>{id}</a>
            </TableCell>
            <TableCell>
              <button type="button">Show all of {id}</button>
              <RowFocusText />
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>,
  );
  const [first, second] = screen.getAllByRole("row");
  if (first === undefined || second === undefined) throw new Error("two rows");

  act(() => {
    screen.getByRole("button", { name: "Show all of ses_1" }).focus();
  });
  expect(first.textContent).toContain("row not focused");

  act(() => {
    screen.getByRole("link", { name: "ses_1" }).focus();
  });
  fireEvent.keyDown(screen.getByRole("link", { name: "ses_1" }), { key: "j" });
  expect(second.textContent).toContain("row focused");
});

test("j and k move between rows that take the focus themselves when they have no link", () => {
  render(
    <Table>
      <TableBody>
        {["claude-opus-4-1", "gpt-5"].map((id) => (
          <TableRow key={id} tabIndex={0} aria-label={id}>
            <TableCell>{id}</TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>,
  );
  const row = (name: string) => screen.getByRole("row", { name });

  row("claude-opus-4-1").focus();
  fireEvent.keyDown(row("claude-opus-4-1"), { key: "j" });
  expect(document.activeElement).toBe(row("gpt-5"));
});

test("j on a table's last row moves into the next table, and k moves back", () => {
  render(
    <>
      <Table>
        <TableBody>
          <TableRow tabIndex={0} aria-label="gpt-5">
            <TableCell>gpt-5</TableCell>
          </TableRow>
        </TableBody>
      </Table>
      <Table>
        <TableBody>
          <TableRow>
            <TableCell>
              <a href="/sessions/ses_1">ses_1</a>
            </TableCell>
          </TableRow>
        </TableBody>
      </Table>
    </>,
  );
  const model = screen.getByRole("row", { name: "gpt-5" });
  const session = screen.getByRole("link", { name: "ses_1" });

  model.focus();
  fireEvent.keyDown(model, { key: "j" });
  expect(document.activeElement).toBe(session);
  fireEvent.keyDown(session, { key: "k" });
  expect(document.activeElement).toBe(model);
});

test("Tab stops once per table, on the row focused last", () => {
  render(
    <Table>
      <TableBody>
        {["ses_1", "ses_2", "ses_3"].map((id) => (
          <TableRow key={id}>
            <TableCell>
              <a href={`/sessions/${id}`}>{id}</a>
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>,
  );
  const tabIndexes = () => screen.getAllByRole("link").map((link) => link.tabIndex);

  expect(tabIndexes()).toEqual([0, -1, -1]);
  screen.getByRole("link", { name: "ses_2" }).focus();
  expect(tabIndexes()).toEqual([-1, 0, -1]);
});

test("j steps over a row's disabled, hidden or inert controls to the next one it can focus", () => {
  // happy-dom has no user-agent sheet, so a phone's hidden column is a rule of the page's own.
  const sheet = document.createElement("style");
  sheet.textContent = "[hidden] { display: none; }";
  document.head.append(sheet);
  render(
    <Table>
      <TableBody>
        <TableRow>
          <TableCell>
            <a href="/sessions/ses_1">ses_1</a>
          </TableCell>
        </TableRow>
        <TableRow>
          <TableCell>
            <button type="button" disabled>
              Retry
            </button>
          </TableCell>
          <TableCell>
            <a href="/sessions/ses_2">ses_2</a>
          </TableCell>
        </TableRow>
        <TableRow>
          <TableCell hidden>
            <a href="/sessions/ses_3">ses_3</a>
          </TableCell>
        </TableRow>
        <TableRow inert>
          <TableCell>
            <a href="/sessions/ses_4">ses_4</a>
          </TableCell>
        </TableRow>
        <TableRow>
          <TableCell>
            <a href="/sessions/ses_5">ses_5</a>
          </TableCell>
        </TableRow>
      </TableBody>
    </Table>,
  );
  const link = (name: string) => screen.getByRole("link", { name });

  link("ses_1").focus();
  fireEvent.keyDown(link("ses_1"), { key: "j" });
  expect(document.activeElement).toBe(link("ses_2"));
  fireEvent.keyDown(link("ses_2"), { key: "j" });
  expect(document.activeElement).toBe(link("ses_5"));
  sheet.remove();
});

test("j and k leave a key the page handled, and typing in an editable cell, alone", () => {
  render(
    <Table>
      <TableBody onKeyDown={(event) => event.key === "k" && event.preventDefault()}>
        {["ses_1", "ses_2"].map((id) => (
          <TableRow key={id}>
            <TableCell>
              <a href={`/sessions/${id}`}>{id}</a>
            </TableCell>
            <TableCell>
              <div contentEditable suppressContentEditableWarning>
                {`${id} note`}
              </div>
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>,
  );
  const link = (name: string) => screen.getByRole("link", { name });

  link("ses_2").focus();
  fireEvent.keyDown(link("ses_2"), { key: "k" });
  expect(document.activeElement).toBe(link("ses_2"));

  const note = screen.getByText("ses_1 note");
  note.focus();
  expect(fireEvent.keyDown(note, { key: "j" })).toBe(true);
  expect(document.activeElement).toBe(note);
});

test("a table body passes its element to the caller's ref", () => {
  const ref = createRef<HTMLTableSectionElement>();
  render(
    <Table>
      <TableBody ref={ref} />
    </Table>,
  );
  expect(ref.current?.tagName).toBe("TBODY");
});

test("j with nothing focused enters the first row in view", () => {
  // happy-dom lays nothing out, so every row reads as in view.
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(
    new DOMRect(0, 100, 400, 32),
  );
  render(
    <Table>
      <TableBody>
        <TableRow>
          <TableCell>
            <a href="/sessions/ses_1">ses_1</a>
          </TableCell>
        </TableRow>
      </TableBody>
    </Table>,
  );

  fireEvent.keyDown(document.body, { key: "j" });
  expect(document.activeElement).toBe(screen.getByRole("link", { name: "ses_1" }));
});

test("j with nothing focused does nothing while single-key shortcuts are off", () => {
  setAppearance({ hasSingleKeyShortcuts: false });
  onTestFinished(() => setAppearance({ hasSingleKeyShortcuts: true }));
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue(
    new DOMRect(0, 100, 400, 32),
  );
  render(
    <Table>
      <TableBody>
        <TableRow>
          <TableCell>
            <a href="/sessions/ses_1">ses_1</a>
          </TableCell>
        </TableRow>
      </TableBody>
    </Table>,
  );

  fireEvent.keyDown(document.body, { key: "j" });
  expect(document.activeElement).toBe(document.body);
});

test("j with nothing focused skips a row its table's box has scrolled out of, though the window shows it", () => {
  // The table's box starts 200px down the window; its first row is scrolled 150px above that.
  const tops = new Map([
    ["ses_1", 50],
    ["ses_2", 210],
  ]);
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.dataset["slot"] === "table-container"
      ? new DOMRect(0, 200, 400, 300)
      : new DOMRect(0, tops.get(this.textContent) ?? 0, 400, 32);
  });
  render(
    <Table>
      <TableBody>
        {["ses_1", "ses_2"].map((id) => (
          <TableRow key={id}>
            <TableCell>
              <a href={`/sessions/${id}`}>{id}</a>
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>,
  );

  fireEvent.keyDown(document.body, { key: "j" });
  expect(document.activeElement).toBe(screen.getByRole("link", { name: "ses_2" }));
});

test("a table in the page's flow leaves scrolling to the page, its header under the top bar", () => {
  render(
    <Table scroll="page">
      <TableHeader>
        <TableRow>
          <TableHead>Model</TableHead>
        </TableRow>
      </TableHeader>
    </Table>,
  );

  const header = screen.getByRole("columnheader", { name: "Model" });
  expect(header.closest("[data-slot=table-container]")?.getAttribute("data-scroll")).toBe("page");
  expect(header.className).toContain("group-data-[scroll=page]/table:top-11");
});

test("a click on a row's content outside its controls opens the link in its first cell", () => {
  const opened = vi.fn<(id: string) => void>();
  const onRetry = vi.fn<() => void>();
  render(
    <Table>
      <TableBody>
        {["ses_1", "ses_2"].map((id) => (
          <TableRow key={id}>
            <TableCell>
              <a
                href={`#${id}`}
                onClick={(event) => {
                  event.preventDefault();
                  opened(id);
                }}
              >
                {id}
              </a>
            </TableCell>
            <TableCell>
              <span className="relative z-1">platform/{id}</span>
            </TableCell>
            <TableCell>
              <button type="button" onClick={onRetry}>
                Retry {id}
              </button>
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>,
  );

  fireEvent.click(screen.getByText("platform/ses_2"));
  expect(opened.mock.calls).toEqual([["ses_2"]]);

  fireEvent.click(screen.getByRole("button", { name: "Retry ses_1" }));
  expect(onRetry).toHaveBeenCalledOnce();
  expect(opened.mock.calls).toEqual([["ses_2"]]);
});

/** A row whose first cell's link reports each click it gets, beside a path raised above it. */
function renderLinkedRow(onRowClick?: () => void) {
  const clicks: Array<Pick<MouseEvent, "button" | "ctrlKey" | "metaKey" | "shiftKey">> = [];
  render(
    <Table>
      <TableBody>
        <TableRow {...(onRowClick === undefined ? {} : { onClick: onRowClick })}>
          <TableCell>
            <a
              href="#ses_1"
              onClick={(event) => {
                event.preventDefault();
                const { button, ctrlKey, metaKey, shiftKey } = event;
                clicks.push({ button, ctrlKey, metaKey, shiftKey });
              }}
            >
              ses_1
            </a>
          </TableCell>
          <TableCell>
            <span className="relative z-1">platform/ses_1</span>
          </TableCell>
        </TableRow>
      </TableBody>
    </Table>,
  );
  return { clicks, path: screen.getByText("platform/ses_1") };
}

test("a click on a row's raised content reaches its link with the same button and modifier keys", () => {
  const { clicks, path } = renderLinkedRow();
  const plain = { button: 0, ctrlKey: false, metaKey: false, shiftKey: false };

  fireEvent.click(path, { metaKey: true });
  fireEvent.click(path, { ctrlKey: true });
  fireEvent.click(path, { shiftKey: true });
  fireEvent(path, new MouseEvent("auxclick", { bubbles: true, button: 1 }));
  fireEvent(path, new MouseEvent("auxclick", { bubbles: true, button: 2 }));

  expect(clicks).toEqual([
    { ...plain, metaKey: true },
    { ...plain, ctrlKey: true },
    { ...plain, shiftKey: true },
    { ...plain, button: 1 },
  ]);
});

test("a click that ends a text selection in a row leaves its link alone", () => {
  const { clicks, path } = renderLinkedRow();

  document.getSelection()?.selectAllChildren(path);
  fireEvent.click(path);
  document.getSelection()?.removeAllRanges();
  fireEvent.click(path);

  expect(clicks).toHaveLength(1);
});

test("a row's own click handler runs once for a click passed on to its link", () => {
  const onRowClick = vi.fn<() => void>();
  const { clicks, path } = renderLinkedRow(onRowClick);

  fireEvent.click(path);

  expect(clicks).toHaveLength(1);
  expect(onRowClick).toHaveBeenCalledOnce();
});

test("an inert row leaves the table's tab stop to the first row that can take the focus", () => {
  const { container } = render(
    <Table>
      <TableBody>
        {["ses_1", "ses_2"].map((id) => (
          <TableRow key={id} inert={id === "ses_1"}>
            <TableCell>
              <a href={`/sessions/${id}`}>{id}</a>
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>,
  );
  const link = (id: string) => container.querySelector<HTMLElement>(`a[href="/sessions/${id}"]`);

  expect(link("ses_2")?.tabIndex).toBe(0);
  expect(link("ses_1")?.getAttribute("tabindex")).toBeNull();
});

/** A table with the columns `labels`. */
function headedTable(labels: readonly string[], storageId?: string) {
  return (
    <Table {...(storageId === undefined ? {} : { storageId })}>
      <TableHeader>
        <TableRow>
          {labels.map((label) => (
            <TableHead key={label}>{label}</TableHead>
          ))}
        </TableRow>
      </TableHeader>
    </Table>
  );
}

test("a table's saved widths follow its storage id, not its columns", () => {
  onTestFinished(() => localStorage.clear());
  localStorage.setItem("scry.column-widths::sessions", JSON.stringify({ Model: 321 }));
  const { unmount } = render(headedTable(["Model", "Cost"], "sessions"));
  expect(screen.getByRole("button", { name: "Reset view" })).toBeDefined();
  unmount();

  // A column toggled off changes the headers, and the width stays.
  render(headedTable(["Model"], "sessions"));
  expect(screen.getByRole("button", { name: "Reset view" })).toBeDefined();
});

test("a table applies its saved widths when its columns change", async () => {
  onTestFinished(() => localStorage.clear());
  const { rerender } = render(headedTable(["Model", "Cost"], "sessions"));
  expect(screen.queryByRole("button", { name: "Reset view" })).toBeNull();

  localStorage.setItem("scry.column-widths::sessions", JSON.stringify({ Model: 321 }));
  rerender(headedTable(["Model"], "sessions"));

  expect(await screen.findByRole("button", { name: "Reset view" })).toBeDefined();
});

test("a header outside a table fails rather than resizing nothing", () => {
  vi.spyOn(console, "error").mockImplementation(() => undefined);

  expect(() =>
    render(
      <table>
        <thead>
          <tr>
            <TableHead>Model</TableHead>
          </tr>
        </thead>
      </table>,
    ),
  ).toThrow("useMarkResized must be used inside Table");
});
