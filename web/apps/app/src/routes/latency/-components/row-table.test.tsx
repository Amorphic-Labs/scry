import { act, cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { ModelSessions } from "#/components/model-sessions";
import { renderInRouter } from "#/test-router";
import { RowTable, valueColumn } from "./row-table";
import type { RowColumn } from "./row-table";

afterEach(() => {
  cleanup();
});

interface ToolCalls {
  readonly id: string;
  readonly calls: number;
}

const COLUMNS: ReadonlyArray<RowColumn<ToolCalls>> = [
  {
    key: "tool",
    label: "Tool",
    isNumeric: false,
    className: "",
    cell: (row) => row.id,
    sortValue: (row) => row.id,
  },
  valueColumn("calls", "Calls", { unit: "count", className: "" }, (row) => row.calls),
];

/** Twelve tools, `tool-1` called once up to `tool-12` called twelve times. */
const TOOLS: readonly ToolCalls[] = Array.from({ length: 12 }, (_, i) => ({
  id: `tool-${String(i + 1)}`,
  calls: i + 1,
}));

/** The first cell of each body row, top to bottom. */
function rowNames(): string[] {
  return screen
    .getAllByRole("row")
    .slice(1)
    .map((tableRow) => within(tableRow).getAllByRole("cell")[0]?.textContent ?? "");
}

test("Tab enters a named model on its link and j and k reach the unnamed row and back", async () => {
  await renderInRouter(
    <RowTable
      label="Models"
      noun="models"
      columns={[
        {
          key: "model",
          label: "Model",
          isNumeric: false,
          className: "",
          cell: (row) => <ModelSessions model={row.model} harness="codex" opensOnRowFocus />,
          sortValue: (row) => row.id,
        },
      ]}
      rows={[
        { id: "a", model: "gpt-6" },
        { id: "b", model: null },
      ]}
      initialSort={{ key: "model", direction: "ascending" }}
      skeletonCount={2}
      emptyMessage={null}
      variant="default"
    />,
    "/",
  );
  const link = screen.getByRole("link", { name: /gpt-6/u });
  const unnamed = screen.getByRole("row", { name: /Unknown model/u });
  fireEvent.keyDown(document, { key: "Tab" });
  expect(link.tabIndex).toBe(0);
  act(() => link.focus());
  fireEvent.keyDown(link, { key: "j" });
  expect(document.activeElement).toBe(unnamed);
  fireEvent.keyDown(unnamed, { key: "k" });
  expect(document.activeElement).toBe(link);
});

test("a long table shows its top ten by the sort, then folds the rest behind Show all", () => {
  render(
    <RowTable
      label="Tools"
      noun="tools"
      columns={COLUMNS}
      rows={TOOLS}
      initialSort={{ key: "calls", direction: "descending" }}
      skeletonCount={3}
      emptyMessage={null}
      variant="ruled"
    />,
  );

  expect(rowNames()).toEqual([
    "tool-12",
    "tool-11",
    "tool-10",
    "tool-9",
    "tool-8",
    "tool-7",
    "tool-6",
    "tool-5",
    "tool-4",
    "tool-3",
    "Show all 12 tools",
  ]);

  fireEvent.click(screen.getByRole("button", { name: "Calls" }));
  expect(rowNames().slice(0, 2)).toEqual(["tool-1", "tool-2"]);
  expect(rowNames()).toHaveLength(11);

  fireEvent.click(screen.getByRole("button", { name: "Show all 12 tools" }));
  expect(rowNames()).toHaveLength(13);
  fireEvent.click(screen.getByRole("button", { name: "Show fewer" }));
  expect(rowNames()).toHaveLength(11);
});
