import { cn } from "cn";
import { CardRow } from "#/components/ui/hover-card";
import { TruncatedText } from "#/components/ui/truncated-text";
import TerminalIcon from "lucide-react/icons/terminal";
import { NO_VALUE, formatValue } from "#/components/charts/format";
import { Spark } from "#/components/charts/spark";
import {
  ColumnCell,
  ShowAllRow,
  SkeletonRows,
  SortableHeader,
  sortedRows,
  useColumnSort,
  useRowLimit,
} from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import { Table, TableBody, TableEmpty, TableRow, TableCell } from "#/components/ui/table";
import { kitValue } from "#/lib/metric-units";
import { SPLIT_FILL, SplitBar } from "./split-bar";
import { countOrDash, durationOrDash } from "./tool-format";
import { ToolNameLink, rowTabStop } from "./tool-name-link";
import { NO_EXIT_CODE } from "./tool-page-rows";
import type { ExitCodeRuns } from "./tool-page-rows";
import type { ToolRow } from "./tool-rows";
import { BillingKindsTip } from "#/components/billing-kinds-tip";
import { basisAmount, useSpendBasis } from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { ContextCostText, SHARED_CONTEXT_COST_NOTE } from "./context-cost-text";

type ProgramColumnKey =
  | "name"
  | "runs"
  | "failed"
  | "exitCodes"
  | "p50"
  | "p95"
  | "context"
  | "contextCost"
  | "trend";

const PROGRAM_COLUMNS = [
  { key: "name", label: "Program", isNumeric: false, className: "min-w-40" },
  { key: "runs", label: "Runs", isNumeric: true, className: "w-20" },
  { key: "failed", label: "Failed", isNumeric: true, className: "w-20" },
  { key: "exitCodes", label: "Exit codes", isNumeric: true, className: "w-40" },
  { key: "p50", label: "p50", isNumeric: true, className: "w-20" },
  { key: "p95", label: "p95", isNumeric: true, className: "w-24" },
  // The same names as the Tools page's programs inside shell calls.
  { key: "context", label: "Shared context", isNumeric: true, className: "w-32" },
  {
    key: "contextCost",
    label: "Shared est. cost",
    isNumeric: true,
    className: "w-36",
    info: <BillingKindsTip />,
  },
  { key: "trend", label: "7 days", isNumeric: true, className: "w-24" },
] as const satisfies ReadonlyArray<Column<ProgramColumnKey>>;

/** Whether a run with `exitCode` succeeded: it exited 0, or reported no code, as a success does. */
function isSuccess(exitCode: string): boolean {
  return exitCode === "0" || exitCode === NO_EXIT_CODE;
}

/** The runs of a program that ended with a code other than 0. */
function nonZeroRuns(exitCodes: readonly ExitCodeRuns[]): number {
  let total = 0;
  for (const { exitCode, runCount } of exitCodes) {
    if (!isSuccess(exitCode)) total += runCount;
  }
  return total;
}

/** `row`'s value in column `key`, its money toward `basis`, which its cells show. */
function sortValue(
  row: ToolRow,
  exitCodes: ReadonlyMap<string, readonly ExitCodeRuns[]>,
  key: ProgramColumnKey,
  basis: SpendBasis,
): number | string | null {
  switch (key) {
    case "name":
      return row.name;
    case "runs":
      return row.calls;
    case "failed":
      return row.failureRate;
    case "exitCodes":
      return nonZeroRuns(exitCodes.get(row.name) ?? []);
    case "p50":
      return row.p50Ms;
    case "p95":
      return row.p95Ms;
    case "context":
      return row.contextTokens;
    case "contextCost":
      return row.contextCost?.amounts == null ? null : basisAmount(row.contextCost.amounts, basis);
    case "trend":
      return row.trend?.reduce<number>((sum, runs) => sum + (runs ?? 0), 0) ?? null;
    default: {
      const unknown: never = key;
      throw new Error(`cannot sort programs by ${String(unknown)}`);
    }
  }
}

/** A program's runs as a bar of its exit codes, success lightest, with how many ended non-zero. */
function ExitCodes({ exitCodes }: { exitCodes: readonly ExitCodeRuns[] | undefined }) {
  if (exitCodes === undefined) return NO_VALUE;
  const failing = exitCodes.filter(({ exitCode }) => !isSuccess(exitCode));
  const parts = exitCodes.map(({ exitCode, runCount }) => ({
    key: exitCode,
    size: runCount,
    // The three most common failing codes each get a shade; the rest share the last.
    fill: isSuccess(exitCode)
      ? SPLIT_FILL.exitSuccess
      : (SPLIT_FILL.exit[
          Math.min(
            failing.findIndex((code) => code.exitCode === exitCode),
            2,
          )
        ] ?? SPLIT_FILL.exit[2]),
  }));
  const nonZero = nonZeroRuns(exitCodes);
  return (
    // Raised over the row's link, so its card of runs per exit code opens on hover.
    <TruncatedText
      className="relative z-1 overflow-visible"
      tip={exitCodes.map(({ exitCode, runCount }) => (
        <CardRow
          key={exitCode}
          name={exitCode === NO_EXIT_CODE ? "No exit code" : `Exit ${exitCode}`}
        >
          {countOrDash(runCount)}
        </CardRow>
      ))}
    >
      <SplitBar parts={parts} className="w-12" />
      <span className={cn(nonZero === 0 && "text-muted-foreground")}>
        {/* A fixed box, so every row's bar starts at the same x. */}
        <span className="inline-block w-8">{countOrDash(nonZero)}</span> non-zero
      </span>
    </TruncatedText>
  );
}

interface ProgramTableProps {
  rows: readonly ToolRow[];
  exitCodes: ReadonlyMap<string, readonly ExitCodeRuns[]>;
  isPending: boolean;
}

/**
 * The programs a shell tool ran, one row each by runs: how many failed, the exit codes of their
 * runs as a bar, durations and the last 7 days. A row opens the program's own page.
 */
export function ProgramTable({ rows, exitCodes, isPending }: ProgramTableProps) {
  const { sort, headerSort } = useColumnSort<ProgramColumnKey>({
    initial: { key: "runs", direction: "descending" },
    columns: PROGRAM_COLUMNS,
  });
  const basis = useSpendBasis();
  const ordered = sortedRows(
    rows,
    (row) => sortValue(row, exitCodes, sort.key, basis),
    sort.direction,
  );
  const { visible, showAllState } = useRowLimit(ordered);
  return (
    <>
      <Table scroll="container" density="responsive" aria-busy={isPending || undefined}>
        <SortableHeader columns={PROGRAM_COLUMNS} headerSort={headerSort} />
        <TableBody>
          {isPending ? (
            <SkeletonRows columns={PROGRAM_COLUMNS} count={6} />
          ) : (
            visible.map((row) => (
              <TableRow key={row.id} {...rowTabStop(row)}>
                <TableCell>
                  <span className="flex min-w-0 items-center gap-2">
                    <TerminalIcon
                      aria-hidden="true"
                      className="size-3.5 shrink-0 text-muted-foreground"
                    />
                    <ToolNameLink row={row} />
                  </span>
                </TableCell>
                <ColumnCell columns={PROGRAM_COLUMNS} column="runs" variant="numeric">
                  {row.calls === null ? NO_VALUE : row.calls.toLocaleString()}
                </ColumnCell>
                <ColumnCell columns={PROGRAM_COLUMNS} column="failed" variant="numeric">
                  {row.failureRate === null
                    ? NO_VALUE
                    : formatValue(kitValue(row.failureRate, "ratio"), "percent")}
                </ColumnCell>
                <ColumnCell columns={PROGRAM_COLUMNS} column="exitCodes" variant="numeric">
                  <ExitCodes exitCodes={exitCodes.get(row.name)} />
                </ColumnCell>
                <ColumnCell columns={PROGRAM_COLUMNS} column="p50" variant="numeric">
                  {durationOrDash(row.p50Ms)}
                </ColumnCell>
                <ColumnCell columns={PROGRAM_COLUMNS} column="p95" variant="numeric">
                  {durationOrDash(row.p95Ms)}
                </ColumnCell>
                <ColumnCell columns={PROGRAM_COLUMNS} column="context" variant="numeric">
                  {row.contextTokens === null
                    ? NO_VALUE
                    : formatValue(kitValue(row.contextTokens, "tokens"), "count")}
                </ColumnCell>
                <ColumnCell columns={PROGRAM_COLUMNS} column="contextCost" variant="numeric">
                  {row.contextCost === null ? (
                    NO_VALUE
                  ) : (
                    <ContextCostText
                      cost={row.contextCost}
                      attributed={null}
                      note={SHARED_CONTEXT_COST_NOTE}
                    />
                  )}
                </ColumnCell>
                <ColumnCell columns={PROGRAM_COLUMNS} column="trend" variant="numeric">
                  {row.trend === null || row.trend.length === 0 ? (
                    NO_VALUE
                  ) : (
                    <Spark
                      series={[{ id: row.id, values: row.trend }]}
                      colorBy="neutral"
                      neutralInk="fg-1"
                      shape="bars"
                      className="ml-auto h-5 w-16"
                    />
                  )}
                </ColumnCell>
              </TableRow>
            ))
          )}
          {!isPending && showAllState !== null && (
            <ShowAllRow columnCount={PROGRAM_COLUMNS.length} noun="programs" {...showAllState} />
          )}
        </TableBody>
      </Table>
      {!isPending && rows.length === 0 && <TableEmpty>No programs ran in this range</TableEmpty>}
    </>
  );
}
