import { TruncatedText } from "#/components/ui/truncated-text";
import PlugIcon from "lucide-react/icons/plug";
import { NO_VALUE, formatBytes, formatValue } from "#/components/charts/format";
import { Spark } from "#/components/charts/spark";
import {
  ColumnCell,
  NARROW_HIDDEN,
  PHONE_HIDDEN,
  ShowAllRow,
  SkeletonRows,
  SortableHeader,
  sortedRows,
  useColumnSort,
  useRowLimit,
} from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import { Table, TableBody, TableCell, TableEmpty, TableRow } from "#/components/ui/table";
import { kitValue } from "#/lib/metric-units";
import { countOrDash, durationOrDash, waitOrDash } from "./tool-format";
import type { ServerToolRow } from "./tool-page-rows";
import { BillingKindsTip } from "#/components/billing-kinds-tip";
import { basisAmount, useSpendBasis } from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { ContextCostText, CONTEXT_COST_NOTE } from "./context-cost-text";
import { AttributedCostText } from "./attributed-cost-text";

type ServerToolColumnKey =
  | "name"
  | "calls"
  | "failed"
  | "p50"
  | "p95"
  | "result"
  | "context"
  | "contextCost"
  | "attributed"
  | "waits"
  | "trend";

const SERVER_TOOL_COLUMNS = [
  { key: "name", label: "Tool", isNumeric: false, className: "" },
  { key: "calls", label: "Calls", isNumeric: true, className: "w-20" },
  { key: "failed", label: "Failed", isNumeric: true, className: "w-20" },
  { key: "p50", label: "p50", isNumeric: true, className: `w-20 ${NARROW_HIDDEN}` },
  { key: "p95", label: "p95", isNumeric: true, className: `w-24 ${PHONE_HIDDEN}` },
  { key: "result", label: "Result p95", isNumeric: true, className: `w-28 ${PHONE_HIDDEN}` },
  { key: "context", label: "Context tokens", isNumeric: true, className: `w-32 ${PHONE_HIDDEN}` },
  {
    key: "contextCost",
    label: "Est. cost",
    isNumeric: true,
    className: `w-32 ${PHONE_HIDDEN}`,
    info: <BillingKindsTip />,
  },
  {
    key: "attributed",
    label: "Attributed",
    isNumeric: true,
    className: `w-32 ${PHONE_HIDDEN}`,
    info: <BillingKindsTip />,
  },
  { key: "waits", label: "Permission waits", isNumeric: true, className: `w-36 ${NARROW_HIDDEN}` },
  { key: "trend", label: "7 days", isNumeric: true, className: `w-24 ${NARROW_HIDDEN}` },
] as const satisfies ReadonlyArray<Column<ServerToolColumnKey>>;

/** `row`'s value in column `key`, its money toward `basis`, which its cells show. */
function sortValue(
  row: ServerToolRow,
  key: ServerToolColumnKey,
  basis: SpendBasis,
): number | string | null {
  switch (key) {
    case "name":
      return row.name;
    case "calls":
      return row.calls;
    case "failed":
      return row.failureRate;
    case "p50":
      return row.p50Ms;
    case "p95":
      return row.p95Ms;
    case "result":
      return row.resultBytesP95;
    case "context":
      return row.contextTokens;
    case "contextCost":
      return row.contextCost?.amounts == null ? null : basisAmount(row.contextCost.amounts, basis);
    case "attributed":
      return row.attributed?.amounts == null ? null : basisAmount(row.attributed.amounts, basis);
    case "waits":
      return row.wait?.ms ?? null;
    case "trend":
      return row.trend.reduce<number>((sum, calls) => sum + (calls ?? 0), 0);
    default: {
      const unknown: never = key;
      throw new Error(`cannot sort a server's tools by ${String(unknown)}`);
    }
  }
}

interface ServerToolTableProps {
  rows: readonly ServerToolRow[];
  isPending: boolean;
}

/**
 * The tools an MCP server's calls named, one row each by calls: failures, durations, the size of
 * a result and the context the results added. A tool has no page of its own.
 */
export function ServerToolTable({ rows, isPending }: ServerToolTableProps) {
  const { sort, headerSort } = useColumnSort<ServerToolColumnKey>({
    initial: { key: "calls", direction: "descending" },
    columns: SERVER_TOOL_COLUMNS,
  });
  const basis = useSpendBasis();
  const ordered = sortedRows(rows, (row) => sortValue(row, sort.key, basis), sort.direction);
  const { visible, showAllState } = useRowLimit(ordered);
  return (
    <>
      <Table scroll="container" aria-busy={isPending || undefined}>
        <SortableHeader columns={SERVER_TOOL_COLUMNS} headerSort={headerSort} />
        <TableBody>
          {isPending ? (
            <SkeletonRows columns={SERVER_TOOL_COLUMNS} count={6} />
          ) : (
            visible.map((row) => (
              <TableRow key={row.id} tabIndex={0}>
                <TableCell>
                  <span className="flex min-w-0 items-center gap-2">
                    <PlugIcon
                      aria-hidden="true"
                      className="size-3.5 shrink-0 text-muted-foreground"
                    />
                    <TruncatedText className="font-mono text-xs">{row.name}</TruncatedText>
                  </span>
                </TableCell>
                <ColumnCell columns={SERVER_TOOL_COLUMNS} column="calls" variant="numeric">
                  {countOrDash(row.calls)}
                </ColumnCell>
                <ColumnCell columns={SERVER_TOOL_COLUMNS} column="failed" variant="numeric">
                  <TruncatedText
                    {...(row.failures === null
                      ? {}
                      : { tip: `${countOrDash(row.failures)} failed` })}
                  >
                    {row.failureRate === null
                      ? NO_VALUE
                      : formatValue(kitValue(row.failureRate, "ratio"), "percent")}
                  </TruncatedText>
                </ColumnCell>
                <ColumnCell columns={SERVER_TOOL_COLUMNS} column="p50" variant="numeric">
                  {durationOrDash(row.p50Ms)}
                </ColumnCell>
                <ColumnCell columns={SERVER_TOOL_COLUMNS} column="p95" variant="numeric">
                  {durationOrDash(row.p95Ms)}
                </ColumnCell>
                <ColumnCell columns={SERVER_TOOL_COLUMNS} column="result" variant="numeric">
                  {row.resultBytesP95 === null ? NO_VALUE : formatBytes(row.resultBytesP95)}
                </ColumnCell>
                <ColumnCell columns={SERVER_TOOL_COLUMNS} column="context" variant="numeric">
                  {countOrDash(row.contextTokens)}
                </ColumnCell>
                <ColumnCell columns={SERVER_TOOL_COLUMNS} column="contextCost" variant="numeric">
                  {row.contextCost === null ? (
                    NO_VALUE
                  ) : (
                    <ContextCostText
                      cost={row.contextCost}
                      attributed={row.attributed}
                      note={CONTEXT_COST_NOTE}
                    />
                  )}
                </ColumnCell>
                <ColumnCell columns={SERVER_TOOL_COLUMNS} column="attributed" variant="numeric">
                  {row.attributed === null ? (
                    NO_VALUE
                  ) : (
                    <AttributedCostText
                      cost={row.attributed}
                      rowFocus={row.contextCost === null ? "opens" : "defers"}
                    />
                  )}
                </ColumnCell>
                <ColumnCell columns={SERVER_TOOL_COLUMNS} column="waits" variant="numeric">
                  {waitOrDash(row.wait)}
                </ColumnCell>
                <ColumnCell columns={SERVER_TOOL_COLUMNS} column="trend" variant="numeric">
                  {row.trend.length === 0 ? (
                    NO_VALUE
                  ) : (
                    <Spark
                      series={[{ id: row.id, values: row.trend }]}
                      colorBy="neutral"
                      neutralInk="fg-1"
                      shape="bars"
                      className="ml-auto h-5 w-20"
                    />
                  )}
                </ColumnCell>
              </TableRow>
            ))
          )}
          {!isPending && showAllState !== null && (
            <ShowAllRow columnCount={SERVER_TOOL_COLUMNS.length} noun="tools" {...showAllState} />
          )}
        </TableBody>
      </Table>
      {!isPending && rows.length === 0 && <TableEmpty>No tool was called in this range</TableEmpty>}
    </>
  );
}
