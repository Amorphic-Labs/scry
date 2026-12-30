import type { ReactNode } from "react";
import { Delta } from "#/components/charts/delta";
import { NO_VALUE } from "#/components/charts/format";
import type { ChartUnit } from "#/components/charts/format";
import { Button } from "#/components/ui/button";
import { HarnessBadge } from "#/components/ui/harness-badge";
import { WarningTip } from "#/components/ui/info-tip";
import { InlineSkeleton } from "#/components/ui/skeleton";
import {
  ColumnCell,
  ShowAllRow,
  SkeletonRows,
  SortableHeader,
  sortedRows,
  useColumnSort,
  useRowLimit,
} from "#/components/ui/sortable-table";
import type { Column, Sort } from "#/components/ui/sortable-table";
import { Table, TableBody, TableEmpty, TableRow, magnitudeColor } from "#/components/ui/table";
import { TruncatedText } from "#/components/ui/truncated-text";
import { isHarness } from "#/lib/harness";
import type { MetricQuery } from "#/lib/metric-reads";
import { failureOf } from "#/lib/refresh-failure";
import { formattedValue } from "./latency-data";

/** A table column: its header and width, its cell, and what it sorts by. */
export interface RowColumn<TRow> extends Column<string> {
  readonly cell: (row: TRow) => ReactNode;
  readonly sortValue: (row: TRow) => number | string | null;
  /**
   * Tints each cell by its value within the column, where comparing size is the point
   * (web/DESIGN.md "Colour"): cobalt, or red for a failure count.
   */
  readonly tint?: "accent" | "critical";
  /** Marks a column whose cells draw, such as a spread, which no tint paints. */
  readonly isChart?: boolean;
}

function cellVariant(
  column: Pick<RowColumn<never>, "isChart" | "isNumeric">,
): "chart" | "numeric" | "default" {
  if (column.isChart === true) return "chart";
  return column.isNumeric ? "numeric" : "default";
}

/** `value` as a number a tint scales, or null for text or no value. */
function tintValue(value: number | string | null): number | null {
  return typeof value === "number" ? value : null;
}

/** A numeric column of `value` in `unit`, sorted by it. */
export function valueColumn<TRow>(
  key: string,
  label: string,
  { unit, className }: { unit: ChartUnit; className: string },
  value: (row: TRow) => number | null,
): RowColumn<TRow> {
  return {
    key,
    label,
    isNumeric: true,
    className,
    cell: (row) => formattedValue(value(row), unit),
    sortValue: value,
  };
}

/** A harness's badge, or the API's text for one scry doesn't know. */
export function harnessCell(harness: string | null): ReactNode {
  if (harness === null) return NO_VALUE;
  return isHarness(harness) ? <HarnessBadge harness={harness} /> : harness;
}

/** A name in mono, cut with an ellipsis and whole on hover. */
export function nameCell(name: string | null): ReactNode {
  return <TruncatedText className="font-mono text-xs">{name ?? NO_VALUE}</TruncatedText>;
}

/**
 * `value`'s change from `previous`, its amount and then its percent; none when either is unknown,
 * and "new" from a previous 0.
 */
export function changeCell(
  value: number | null,
  previous: number | null,
  { unit, worse }: { unit: ChartUnit; worse: "up" | "down" },
): ReactNode {
  if (value === null || previous === null) return NO_VALUE;
  return (
    <Delta
      value={value}
      previous={previous}
      unit={unit}
      worse={worse}
      form="change"
      className="text-xs font-normal"
    />
  );
}

/**
 * Show the change in p95 milliseconds while keeping current rows visible during a comparison.
 * Pair each reading with the same measure in the previous period. Set `previousP95Ms` to null
 * when no baseline matches, including when only one period has finished loading.
 */
export function p95ChangeColumn<T extends { readonly previousP95Ms: number | null }>(
  previous: MetricQuery,
  {
    label,
    className,
    isUpdating = false,
  }: { label: string; className: string; isUpdating?: boolean },
  p95Ms: (row: T) => number | null,
): RowColumn<T> {
  const failure = failureOf([previous]);
  const isPending = (isUpdating || previous.isPending) && failure === null;
  return {
    key: "change",
    label,
    isNumeric: true,
    className,
    info:
      failure === null ? null : (
        <WarningTip
          message={
            failure.lastGoodTime === null
              ? `Couldn’t load the p95 change. ${failure.message}`
              : `Couldn’t refresh the p95 change. Using the baseline from ${failure.lastGoodTime}.`
          }
          action={
            <Button size="xs" onClick={failure.onRetry}>
              Retry
            </Button>
          }
        />
      ),
    cell: (row) =>
      isPending ? (
        <InlineSkeleton aria-hidden="true" className="h-3 w-16" />
      ) : (
        changeCell(p95Ms(row), row.previousP95Ms, { unit: "ms", worse: "up" })
      ),
    sortValue: (row) => {
      const current = p95Ms(row);
      return current === null || row.previousP95Ms === null ? null : current - row.previousP95Ms;
    },
  };
}

interface RowTableProps<TRow> {
  /** The table's name for screen readers, such as "Models". */
  label: string;
  /** What a row is, plural, for the "Show all" row of a long table, such as "models". */
  noun: string;
  columns: ReadonlyArray<RowColumn<TRow>>;
  /** Null while the rows load. */
  rows: readonly TRow[] | null;
  initialSort: Sort<string>;
  /** As many skeleton rows as the loaded table usually shows, so nothing jumps. */
  skeletonCount: number;
  /** Why no row shows; null leaves an empty table out, where a chart above already says why. */
  emptyMessage: string | null;
  /** `ruled` opens with a hairline, for a table under a chart; `default` sits under its title. */
  variant: "default" | "ruled";
}

/**
 * A panel's sortable table of rows, a skeleton of its own shape while they load; past the row
 * limit, the rest fold behind a "Show all" row.
 */
export function RowTable<TRow extends { id: string }>({
  label,
  noun,
  columns,
  rows,
  initialSort,
  skeletonCount,
  emptyMessage,
  variant,
}: RowTableProps<TRow>) {
  const { sort, headerSort } = useColumnSort({ initial: initialSort, columns });
  const sortColumn = columns.find((column) => column.key === sort.key);
  const sorted =
    rows === null || sortColumn === undefined
      ? []
      : sortedRows(rows, sortColumn.sortValue, sort.direction);
  const { visible, showAllState } = useRowLimit(sorted);
  const columnMax = (column: RowColumn<TRow>) =>
    Math.max(0, ...(rows ?? []).map((row) => tintValue(column.sortValue(row)) ?? 0));
  if (rows !== null && rows.length === 0) {
    return emptyMessage === null ? null : <TableEmpty>{emptyMessage}</TableEmpty>;
  }
  return (
    <Table
      variant={variant}
      density="responsive"
      scroll="page"
      aria-label={label}
      aria-busy={rows === null || undefined}
    >
      <SortableHeader columns={columns} headerSort={headerSort} />
      <TableBody>
        {rows === null ? (
          <SkeletonRows columns={columns} count={skeletonCount} />
        ) : (
          visible.map((row) => (
            <TableRow key={row.id} tabIndex={-1}>
              {columns.map((column) => (
                <ColumnCell
                  key={column.key}
                  columns={columns}
                  column={column.key}
                  variant={cellVariant(column)}
                  tint={
                    column.tint === undefined
                      ? undefined
                      : magnitudeColor(
                          tintValue(column.sortValue(row)),
                          columnMax(column),
                          column.tint,
                        )
                  }
                >
                  {column.cell(row)}
                </ColumnCell>
              ))}
            </TableRow>
          ))
        )}
        {showAllState !== null && (
          <ShowAllRow columnCount={columns.length} noun={noun} {...showAllState} />
        )}
      </TableBody>
    </Table>
  );
}
