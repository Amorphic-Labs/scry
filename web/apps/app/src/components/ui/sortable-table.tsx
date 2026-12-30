import { cn } from "cn";
import { useState } from "react";
import type { ComponentProps, ReactNode } from "react";
import { formatValue } from "#/components/charts/format";
import { Button } from "./button";
import { Skeleton } from "./skeleton";
import { TableCell, TableHead, TableHeader, TableRow } from "./table";
import type { ColumnSort } from "./table";

/** The order a sorted column runs in. */
export type SortDirection = "ascending" | "descending";

/** A table's sort: the column it follows and that column's order. */
export interface Sort<TKey> {
  readonly key: TKey;
  readonly direction: SortDirection;
}

/** A column's class that hides it on a phone, so a row's name and money fit. */
export const PHONE_HIDDEN = "max-sm:hidden";

/** A column's class that hides it below a laptop's width, where every fixed column overflows a tablet. */
export const NARROW_HIDDEN = "max-lg:hidden";

/** One table column: its header, whether it holds numbers, and its width and phone visibility. */
export interface Column<TKey> {
  readonly key: TKey;
  readonly label: string;
  readonly isNumeric: boolean;
  readonly className: string;
  /** An `InfoTip` in the header that defines the column, such as a spend column's billing kinds. */
  readonly info?: ReactNode;
  /**
   * What the header draws in place of the label, inside its sort button, such as a scale's ticks
   * over a column of marks on it; screen readers still read the label.
   */
  readonly heading?: ReactNode;
  /** The column that takes the width the others leave (`TableHead isFill`); the first when none. */
  readonly isFill?: boolean;
  /**
   * Its fixed width lines it up with a column of another table, such as the columns before
   * Latency's spreads, so both plots share an x; marked `data-aligned` for the layout checks.
   */
  readonly isAligned?: boolean;
}

/**
 * A table's sort, and the `sort` prop of each header. A header first sorts numbers largest first
 * and text from A, then flips on each press. A sort by a column `columns` no longer shows, such as
 * Change once comparison is off, falls back to `initial`, so rows never follow a hidden value.
 * The sort lives in the hook unless `control` holds it elsewhere, such as in the URL.
 */
export function useColumnSort<TKey extends string>({
  initial,
  columns,
  control,
}: {
  initial: Sort<TKey>;
  columns: ReadonlyArray<Column<TKey>>;
  control?: { sort: Sort<TKey>; onChange: (next: Sort<TKey>) => void };
}): {
  sort: Sort<TKey>;
  headerSort: (column: Column<TKey>) => ColumnSort;
  /** Whether the sort differs from `initial`, for the table's Reset view. */
  isChanged: boolean;
  reset: () => void;
} {
  const [local, setLocal] = useState(initial);
  const picked = control?.sort ?? local;
  const setPicked = control?.onChange ?? setLocal;
  const shown = (candidate: Sort<TKey>) =>
    columns.some((column) => column.key === candidate.key) ? candidate : initial;
  const sort = shown(picked);
  const headerSort = (column: Column<TKey>): ColumnSort => ({
    direction: sort.key === column.key ? sort.direction : "none",
    onSort: () =>
      setPicked(
        sort.key !== column.key
          ? { key: column.key, direction: column.isNumeric ? "descending" : "ascending" }
          : {
              key: column.key,
              direction: sort.direction === "ascending" ? "descending" : "ascending",
            },
      ),
  });
  return {
    sort,
    headerSort,
    isChanged: sort.key !== initial.key || sort.direction !== initial.direction,
    reset: () => setPicked(initial),
  };
}

/** `rows` in `direction` by `value`, a missing value last, ties broken by id. */
export function sortedRows<TRow extends { id: string }>(
  rows: readonly TRow[],
  value: (row: TRow) => number | string | null,
  direction: SortDirection,
): TRow[] {
  const sign = direction === "ascending" ? 1 : -1;
  const sorted = [...rows];
  sorted.sort((a, b) => {
    const [left, right] = [value(a), value(b)];
    if (left === right) return a.id.localeCompare(b.id);
    if (left === null) return 1;
    if (right === null) return -1;
    return left < right ? -sign : sign;
  });
  return sorted;
}

/** The class of `key`'s column, for its cells. */
function columnClass<TKey>(columns: ReadonlyArray<Column<TKey>>, key: TKey): string {
  return columns.find((column) => column.key === key)?.className ?? "";
}

interface ColumnCellProps<TKey> extends Omit<ComponentProps<typeof TableCell>, "className"> {
  columns: ReadonlyArray<Column<TKey>>;
  column: TKey;
}

/** A body cell of the column `column` of `columns`, which takes that column's width and visibility. */
export function ColumnCell<TKey>({ columns, column, ...props }: ColumnCellProps<TKey>) {
  // oxlint-disable-next-line shadcn/require-static-classes -- each column's class is a static string in the page's column list
  return <TableCell {...props} className={columnClass(columns, column)} />;
}

/** A header row of sortable columns, each header's label or `heading` its sort button. */
export function SortableHeader<TKey extends string>({
  columns,
  headerSort,
}: {
  columns: ReadonlyArray<Column<TKey>>;
  headerSort: (column: Column<TKey>) => ColumnSort;
}) {
  return (
    <TableHeader>
      <TableRow>
        {columns.map((column) => (
          <TableHead
            key={column.key}
            variant={column.isNumeric ? "numeric" : "default"}
            // oxlint-disable-next-line shadcn/require-static-classes -- each column's class is a static string in the page's column list
            className={column.className}
            sort={headerSort(column)}
            info={column.info}
            isFill={column.isFill === true}
            {...(column.isAligned === true ? { "data-aligned": "" } : {})}
          >
            {column.heading === undefined ? (
              column.label
            ) : (
              <>
                <span className="sr-only">{column.label}</span>
                {column.heading}
              </>
            )}
          </TableHead>
        ))}
      </TableRow>
    </TableHeader>
  );
}

/**
 * `count` rows of skeleton cells in a table's own shape, each on its column's side, while data
 * loads; as many as the loaded table shows, so the page doesn't jump when data lands.
 */
export function SkeletonRows<TKey extends string>({
  columns,
  count,
}: {
  columns: ReadonlyArray<Column<TKey>>;
  count: number;
}) {
  return (
    <>
      {Array.from({ length: count }, (_, row) => (
        <TableRow key={row}>
          {columns.map((column, index) => (
            <TableCell key={column.key} className={column.className}>
              <Skeleton
                className={cn(
                  "h-3",
                  column.isNumeric ? "ml-auto w-12" : "w-16",
                  index === 0 && "w-40 max-w-full",
                )}
              />
            </TableCell>
          ))}
        </TableRow>
      ))}
    </>
  );
}

/** How many rows a long table shows before the rest fold behind its "Show all" row. */
const TABLE_ROW_LIMIT = 10;

/** The state of a long table's "Show all" row. */
interface ShowAllState {
  /** Rows in the table, shown or folded. */
  readonly rowCount: number;
  readonly isShowingAll: boolean;
  readonly onToggle: () => void;
}

/** The rows a long table draws, and its "Show all" row. */
interface RowLimit<TRow> {
  /** The first `TABLE_ROW_LIMIT` rows, or every row once the reader shows all. */
  readonly visible: readonly TRow[];
  /** The props of the table's `ShowAllRow`; null when every row shows, so the table draws none. */
  readonly showAllState: ShowAllState | null;
}

interface RowLimitOptions {
  /** What the rows show, such as a filter; showing all holds only in the view it was pressed in. */
  readonly view?: string;
  /** False lists every row, for a view that is itself the full list, such as a filter to problems. */
  readonly isCapped?: boolean;
  /** How many rows show folded, `TABLE_ROW_LIMIT` by default. */
  readonly limit?: number;
}

/** `rows` cut to the first `limit`, with the "Show all" row that unfolds the rest. */
export function useRowLimit<TRow>(
  rows: readonly TRow[],
  { view = "", isCapped = true, limit = TABLE_ROW_LIMIT }: RowLimitOptions = {},
): RowLimit<TRow> {
  // The view the reader showed all rows in, so a new view starts folded again.
  const [unfoldedView, setUnfoldedView] = useState<string | null>(null);
  if (!isCapped || rows.length <= limit) return { visible: rows, showAllState: null };
  const isShowingAll = unfoldedView === view;
  return {
    visible: isShowingAll ? rows : rows.slice(0, limit),
    showAllState: {
      rowCount: rows.length,
      isShowingAll,
      onToggle: () => {
        setUnfoldedView((previous) => (previous === view ? null : view));
      },
    },
  };
}

interface ShowAllRowProps extends ShowAllState {
  /** How many columns the row spans: the table's own. */
  columnCount: number;
  /** What the rows are, plural, as in "Show all 90 tools". */
  noun: string;
}

/**
 * A long table's last row, from `useRowLimit`: it shows the rows past the row limit, then folds
 * them again. Its button is the row's target, so `j` and `k` reach it as they reach a row, and Tab
 * passes it with the table's rows in one stop.
 */
export function ShowAllRow({
  columnCount,
  rowCount,
  noun,
  isShowingAll,
  onToggle,
}: ShowAllRowProps) {
  return (
    <TableRow>
      <TableCell colSpan={columnCount}>
        <Button
          variant="ghost"
          size="xs"
          // Borderless, so its glyphs, not its hover box, start on the content edge: 6px padding.
          className="-ml-1.5 border-0"
          aria-expanded={isShowingAll}
          onClick={onToggle}
        >
          {isShowingAll ? "Show fewer" : `Show all ${formatValue(rowCount, "count")} ${noun}`}
        </Button>
      </TableCell>
    </TableRow>
  );
}
