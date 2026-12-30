import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test } from "vite-plus/test";
import { SkeletonRows, SortableHeader, sortedRows, useColumnSort } from "./sortable-table";
import type { Column } from "./sortable-table";
import { Table, TableBody } from "./table";

afterEach(cleanup);

type Key = "model" | "spend" | "change";

const COLUMNS = [
  { key: "model", label: "Model", isNumeric: false, className: "" },
  { key: "spend", label: "Spend", isNumeric: true, className: "" },
  { key: "change", label: "Change", isNumeric: true, className: "" },
] as const satisfies ReadonlyArray<Column<Key>>;

/** A sortable header over `columns`, reporting its sort in a caption. */
function SortedTable({ columns }: { columns: ReadonlyArray<Column<Key>> }) {
  const { sort, headerSort } = useColumnSort<Key>({
    initial: { key: "spend", direction: "descending" },
    columns,
  });
  return (
    <Table>
      <caption>{`${sort.key} ${sort.direction}`}</caption>
      <SortableHeader columns={columns} headerSort={headerSort} />
    </Table>
  );
}

const press = (name: string) => {
  fireEvent.click(screen.getByRole("button", { name }));
};
const sortText = () => screen.getByRole("table").querySelector("caption")?.textContent;

test("a header sorts numbers largest first and text from A, then flips on each press", () => {
  render(<SortedTable columns={COLUMNS} />);

  press("Change");
  expect(sortText()).toBe("change descending");
  press("Change");
  expect(sortText()).toBe("change ascending");
  press("Model");
  expect(sortText()).toBe("model ascending");
  press("Model");
  expect(sortText()).toBe("model descending");
  expect(screen.getByRole("columnheader", { name: "Model" }).getAttribute("aria-sort")).toBe(
    "descending",
  );
  expect(screen.getByRole("columnheader", { name: "Spend" }).getAttribute("aria-sort")).toBe(
    "none",
  );
});

test("a column with its own heading draws it in its sort button, its label read only by screen readers", () => {
  const columns = [
    COLUMNS[0],
    COLUMNS[1],
    {
      key: "change",
      label: "Spread",
      isNumeric: false,
      className: "",
      heading: <span data-testid="ticks">1 s 10 s</span>,
    },
  ] as const satisfies ReadonlyArray<Column<Key>>;
  render(<SortedTable columns={columns} />);

  const header = screen.getAllByRole("columnheader").at(-1);
  expect(header?.textContent).toBe("Spread1 s 10 s");
  expect(screen.getByText("Spread").className).toContain("sr-only");
  fireEvent.click(screen.getByRole("button", { name: /^Spread/u }));
  expect(sortText()).toBe("change ascending");
});

test("a sort by a column that goes falls back to the initial sort", () => {
  const { rerender } = render(<SortedTable columns={COLUMNS} />);
  press("Change");

  rerender(<SortedTable columns={COLUMNS.filter((column) => column.key !== "change")} />);

  expect(sortText()).toBe("spend descending");
});

test.each([
  { direction: "descending", ids: ["b", "c", "a", "d"] },
  { direction: "ascending", ids: ["a", "c", "b", "d"] },
] as const)(
  "rows sort $direction with a missing value last and ties by id",
  ({ direction, ids }) => {
    const rows = [
      { id: "d", spend: null },
      { id: "c", spend: 2 },
      { id: "b", spend: 3 },
      { id: "a", spend: 1 },
    ];

    expect(sortedRows(rows, (row) => row.spend, direction).map((row) => row.id)).toEqual(ids);
  },
);

test("rows tie by id whichever way they sort", () => {
  const rows = [
    { id: "b", spend: 2 },
    { id: "a", spend: 2 },
  ];

  expect(sortedRows(rows, (row) => row.spend, "descending").map((row) => row.id)).toEqual([
    "a",
    "b",
  ]);
});

test("skeleton rows fill each column for as many rows as the table will show", () => {
  render(
    <Table>
      <TableBody>
        <SkeletonRows columns={COLUMNS} count={2} />
      </TableBody>
    </Table>,
  );

  expect(screen.getAllByRole("row")).toHaveLength(2);
  expect(screen.getAllByRole("cell")).toHaveLength(2 * COLUMNS.length);
});
