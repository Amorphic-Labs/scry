import type { QueryResultOutput } from "@scry/api/model";
import { TruncatedText } from "#/components/ui/truncated-text";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import CheckIcon from "lucide-react/icons/check";
import ChevronLeftIcon from "lucide-react/icons/chevron-left";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import CopyIcon from "lucide-react/icons/copy";
import { cn } from "cn";
import { memo, useState } from "react";
import { Button } from "#/components/ui/button";
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "#/components/ui/sheet";
import { sortedRows, useColumnSort } from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import {
  ROW_LINK,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { cellText, instantMs, isInstantType, isNumericType } from "./query-result";

/** Rows per page of the grid, so a 1,000-row answer renders a page at a time. */
const PAGE_ROWS = 100;

// Built once per zone the page names.
const instantFormatsByZone = new Map<string, Intl.DateTimeFormat>();

function instantFormat(timeZone: string): Intl.DateTimeFormat {
  const cached = instantFormatsByZone.get(timeZone);
  if (cached !== undefined) return cached;
  const format = new Intl.DateTimeFormat("en-US", {
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    fractionalSecondDigits: 3,
    hourCycle: "h23",
    timeZone,
  });
  instantFormatsByZone.set(timeZone, format);
  return format;
}

/**
 * A moment as `2026-11-06 06:57:44.679` in `timeZone`, sortable and as wide in every row; a
 * `DateTime`, which keeps whole seconds, drops the milliseconds.
 */
function formatInstant(timeMs: number, type: string, timeZone: string): string {
  const parts = new Map(
    instantFormat(timeZone)
      .formatToParts(timeMs)
      .map(({ type: part, value }) => [part, value]),
  );
  const part = (name: Intl.DateTimeFormatPartTypes) => parts.get(name) ?? "";
  const seconds = `${part("year")}-${part("month")}-${part("day")} ${part("hour")}:${part("minute")}:${part("second")}`;
  return type.includes("DateTime64") ? `${seconds}.${part("fractionalSecond")}` : seconds;
}

/** A cell as the grid shows it: a moment in the page's zone, a JSON value compact, text as written. */
function shownText(cell: unknown, type: string, timeZone: string): string {
  const timeMs = isInstantType(type) ? instantMs(cell, type) : null;
  return timeMs === null ? cellText(cell) : formatInstant(timeMs, type, timeZone);
}

/** A cell's full value for the detail panel: JSON objects and arrays, also inside text, pretty-printed. */
function detailText(cell: unknown): string {
  if (typeof cell === "object" && cell !== null) return JSON.stringify(cell, null, 2);
  if (typeof cell !== "string" || !/^\s*[[{]/u.test(cell)) return cellText(cell);
  try {
    return JSON.stringify(JSON.parse(cell), null, 2);
  } catch {
    // Text that only starts like JSON shows as written.
    return cell;
  }
}

/** A cell's sort value: a number or a moment as a number, other values by their text. */
function sortValue(cell: unknown, type: string): number | string | null {
  if (cell === null || cell === undefined) return null;
  if (isInstantType(type)) return instantMs(cell, type);
  if (isNumericType(type)) {
    const value = Number(cell);
    return Number.isNaN(value) ? null : value;
  }
  return cellText(cell);
}

/** The row's place in the answer, as a sortable column. */
const ROW_COLUMN: Column<string> = { key: "row", label: "Row", isNumeric: true, className: "" };

/** Result column `index` as a sortable column, keyed by its place, since names may repeat. */
function gridColumn(answer: QueryResultOutput, index: number): Column<string> {
  return {
    key: String(index),
    label: answer.columns[index] ?? "",
    isNumeric: isNumericType(answer.column_types[index] ?? ""),
    className: "",
  };
}

/** The grid's default order: the rows as the query returned them. */
const RETURNED_ORDER = { key: "row", direction: "ascending" } as const;

interface QueryGridProps {
  answer: QueryResultOutput;
  /** The zone the page shows times in. */
  timeZone: string;
  /** The result columns, by index, the reader hid from the grid. */
  hiddenColumns: ReadonlySet<number>;
  /** Restores the grid's default view, its sort and every column shown; none for a faded copy. */
  onResetView?: () => void;
}

/**
 * A query's rows as a grid, a page at a time: each column named with its ClickHouse type, numbers
 * right-aligned, times in the page's zone with the value as returned on hover, and long values cut
 * short. Its headers sort the whole answer; the row column restores the returned order. A row opens
 * a panel with every field in full.
 */
export function QueryGrid({ answer, timeZone, hiddenColumns, onResetView }: QueryGridProps) {
  const [pageStart, setPageStart] = useState(0);
  const [openRow, setOpenRow] = useState<number | null>(null);
  const columns = [ROW_COLUMN, ...answer.columns.map((_, index) => gridColumn(answer, index))];
  const { sort, headerSort } = useColumnSort<string>({ initial: RETURNED_ORDER, columns });
  const typeOf = (index: number) => answer.column_types[index] ?? "";
  const order = sortedRows(
    answer.rows.map((row, index) => ({ id: String(index).padStart(9, "0"), index, row })),
    ({ index, row }) =>
      sort.key === "row"
        ? index
        : sortValue(row[Number(sort.key)], answer.column_types[Number(sort.key)] ?? ""),
    sort.direction,
  );
  const pageRows = order.slice(pageStart, pageStart + PAGE_ROWS);
  const shownIndexes = answer.columns.flatMap((_, index) =>
    hiddenColumns.has(index) ? [] : [index],
  );
  const open = openRow === null ? undefined : answer.rows[openRow];
  const isSorted = sort.key !== RETURNED_ORDER.key || sort.direction !== RETURNED_ORDER.direction;
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <Table
        className="w-max min-w-full"
        {...(onResetView === undefined
          ? {}
          : {
              view: {
                isChanged: isSorted || hiddenColumns.size > 0,
                onReset: () => {
                  setPageStart(0);
                  onResetView();
                },
              },
            })}
      >
        <TableHeader>
          <TableRow>
            <TableHead variant="numeric" className="h-10 w-0" sort={headerSort(ROW_COLUMN)}>
              <span className="sr-only">Row</span>
            </TableHead>
            {shownIndexes.map((index) => {
              const column = answer.columns[index] ?? "";
              return (
                <TableHead
                  key={`${index}:${column}`}
                  variant={isNumericType(typeOf(index)) ? "numeric" : "default"}
                  className="h-10 align-bottom"
                  sort={headerSort(gridColumn(answer, index))}
                  // The last column fills the width the grid's content leaves.
                  isFill={index === shownIndexes.at(-1)}
                >
                  {/* One block inside the sort button, so the name sits over its type. */}
                  <span
                    className={cn(
                      "flex flex-col",
                      isNumericType(typeOf(index)) ? "items-end" : "items-start",
                    )}
                  >
                    <span className="text-foreground">{column}</span>
                    <span className="font-mono text-2xs font-normal text-fg-3">
                      {typeOf(index)}
                    </span>
                  </span>
                </TableHead>
              );
            })}
          </TableRow>
        </TableHeader>
        <TableBody>
          {pageRows.map(({ index: rowIndex, row }) => (
            <GridRow
              key={rowIndex}
              rowIndex={rowIndex}
              row={row}
              types={answer.column_types}
              shownIndexes={shownIndexes}
              timeZone={timeZone}
              isSelected={rowIndex === openRow}
              onOpen={setOpenRow}
            />
          ))}
        </TableBody>
      </Table>
      {answer.rows.length === 0 && (
        <p className="px-5 py-4 text-sm text-muted-foreground">The query returned no rows.</p>
      )}
      {answer.rows.length > PAGE_ROWS && (
        <nav
          aria-label="Result pages"
          className="flex items-center justify-end gap-2 border-t border-line px-5 py-1.5 text-xs text-muted-foreground"
        >
          <span className="tabular-nums">
            {(pageStart + 1).toLocaleString()}–{(pageStart + pageRows.length).toLocaleString()} of{" "}
            {answer.rows.length.toLocaleString()}
          </span>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="Previous rows"
            disabled={pageStart === 0}
            onClick={() => setPageStart((previous) => previous - PAGE_ROWS)}
          >
            <ChevronLeftIcon aria-hidden="true" />
          </Button>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label="Next rows"
            disabled={pageStart + PAGE_ROWS >= answer.rows.length}
            onClick={() => setPageStart((previous) => previous + PAGE_ROWS)}
          >
            <ChevronRightIcon aria-hidden="true" />
          </Button>
        </nav>
      )}
      {openRow !== null && open !== undefined && (
        <RowSheet
          answer={answer}
          row={open}
          rowNumber={openRow + 1}
          timeZone={timeZone}
          onClose={() => setOpenRow(null)}
        />
      )}
    </div>
  );
}

interface GridRowProps {
  /** The row's place in the answer, which it opens by. */
  rowIndex: number;
  row: readonly unknown[];
  /** The answer's column types, by index. */
  types: readonly string[];
  /** The result columns shown, by index. */
  shownIndexes: readonly number[];
  timeZone: string;
  isSelected: boolean;
  onOpen: (rowIndex: number) => void;
}

/**
 * One answer row; memoised, so opening a row re-renders only the rows whose selection changed: the
 * React Compiler caches the mapped rows as one list, never one row of it.
 */
const GridRow = memo(function GridRow({
  rowIndex,
  row,
  types,
  shownIndexes,
  timeZone,
  isSelected,
  onOpen,
}: GridRowProps) {
  return (
    <TableRow isSelected={isSelected}>
      <TableCell variant="numeric">
        {/* Covers the row, so a click anywhere in it opens the row's fields. */}
        <button
          type="button"
          className={cn(ROW_LINK, "text-fg-3")}
          aria-label={`Open row ${String(rowIndex + 1)}`}
          onClick={() => onOpen(rowIndex)}
        >
          {/* The label names the row, so the number alone can't pass for a value cell. */}
          <span aria-hidden="true">{rowIndex + 1}</span>
        </button>
      </TableCell>
      {shownIndexes.map((index) => {
        const cell = row[index];
        const type = types[index] ?? "";
        const text = shownText(cell, type, timeZone);
        const isNumeric = isNumericType(type);
        return (
          <TableCell key={index} variant={isNumeric ? "numeric" : "default"}>
            {/* A moment shows as returned on hover; a cut value shows whole. */}
            <TruncatedText
              // A null is faint; text is mono and cut short; a number takes its column's style.
              className={cn(
                cell === null && "text-fg-3",
                cell !== null &&
                  !isNumeric &&
                  "block max-w-80 truncate font-mono text-xs text-fg-1",
              )}
              {...(cellText(cell) === text ? {} : { tip: cellText(cell) })}
            >
              {text}
            </TruncatedText>
          </TableCell>
        );
      })}
    </TableRow>
  );
});

/** Every field of one row in full, each with its type and a copy button. */
function RowSheet({
  answer,
  row,
  rowNumber,
  timeZone,
  onClose,
}: {
  answer: QueryResultOutput;
  row: readonly unknown[];
  rowNumber: number;
  timeZone: string;
  onClose: () => void;
}) {
  const [copied, setCopied] = useState<{ index: number; status: "copied" | "failed" } | null>(null);
  return (
    <Sheet
      open
      modal={false}
      onOpenChange={(isOpen) => {
        if (!isOpen) onClose();
      }}
    >
      <SheetContent
        frame="panel"
        className="data-[side=right]:top-11 data-[side=right]:h-auto data-[side=right]:max-h-none min-[1101px]:data-[side=right]:top-15 min-[1101px]:data-[side=right]:right-6 min-[1101px]:data-[side=right]:bottom-auto min-[1101px]:data-[side=right]:w-115 min-[1361px]:data-[side=right]:w-130"
      >
        <div className="flex min-h-12 shrink-0 flex-col justify-center border-b border-line py-2 pr-11 pl-5">
          <SheetTitle weight="medium">Row {rowNumber.toLocaleString()}</SheetTitle>
          <SheetDescription>
            {answer.columns.length.toLocaleString()} fields; times in {timeZone}
          </SheetDescription>
        </div>
        <dl className="min-h-0 flex-1 overflow-y-auto">
          {answer.columns.map((column, index) => {
            const cell = row[index];
            const type = answer.column_types[index] ?? "";
            const shown = shownText(cell, type, timeZone);
            const full = detailText(cell);
            const state = copied?.index === index ? copied.status : null;
            return (
              // oxlint-disable-next-line react/no-array-index-key -- result columns are positional, immutable and may share names
              <div key={`${index}:${column}`} className="border-b border-line px-5 py-2.5">
                <dt className="flex items-center gap-2">
                  <span className="min-w-0 truncate text-xs font-medium">{column}</span>
                  <span className="min-w-0 truncate font-mono text-2xs text-fg-3">{type}</span>
                  <Tooltip>
                    <TooltipTrigger
                      render={
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          className="ml-auto shrink-0"
                          aria-label={`Copy ${column}`}
                          onClick={() => {
                            void navigator.clipboard.writeText(cellText(cell)).then(
                              () => setCopied({ index, status: "copied" }),
                              () => setCopied({ index, status: "failed" }),
                            );
                          }}
                        />
                      }
                    >
                      {state === "copied" ? (
                        <CheckIcon aria-hidden="true" />
                      ) : (
                        <CopyIcon aria-hidden="true" />
                      )}
                    </TooltipTrigger>
                    <TooltipContent>
                      {state === "failed" ? "The browser could not copy" : `Copy ${column}`}
                    </TooltipContent>
                  </Tooltip>
                </dt>
                <dd className="mt-1">
                  {shown !== cellText(cell) && (
                    <p className="font-mono text-xs text-foreground">{shown}</p>
                  )}
                  <pre
                    className={
                      cell === null
                        ? "font-mono text-xs text-fg-3"
                        : "font-mono text-xs/[18px] wrap-break-word whitespace-pre-wrap text-fg-1"
                    }
                  >
                    {full}
                  </pre>
                </dd>
              </div>
            );
          })}
        </dl>
        <output className="sr-only">
          {copied === null
            ? ""
            : `${answer.columns[copied.index] ?? ""} ${copied.status === "copied" ? "copied" : "could not be copied"}`}
        </output>
      </SheetContent>
    </Sheet>
  );
}
