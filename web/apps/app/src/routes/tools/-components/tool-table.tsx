import { cn } from "cn";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import CircleXIcon from "lucide-react/icons/circle-x";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import { getRouteApi } from "@tanstack/react-router";
import { Fragment, createContext, use, useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import { NO_VALUE, formatValue } from "#/components/charts/format";
import { Spark } from "#/components/charts/spark";
import { Button } from "#/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { HarnessMark } from "#/components/ui/harness-mark";
import { InlineSkeleton } from "#/components/ui/skeleton";
import {
  ShowAllRow,
  SkeletonRows,
  SortableHeader,
  sortedRows,
  useColumnSort,
  useRowLimit,
} from "#/components/ui/sortable-table";
import type { Column, Sort } from "#/components/ui/sortable-table";
import { Table, TableBody, TableCell, TableEmpty, TableRow } from "#/components/ui/table";
import { CardDivider, CardNote, CardRow, CardTitle } from "#/components/ui/hover-card";
import { InfoTip } from "#/components/ui/info-tip";
import { TruncatedText } from "#/components/ui/truncated-text";
import { ResetSlot, ResetSlotProvider } from "#/components/ui/reset-view";
import { useIsBelow, useIsPhone } from "#/lib/breakpoints";
import { harnessName, isHarness } from "#/lib/harness";
import { kitValue } from "#/lib/metric-units";
import type { RowKind, TOOL_COLUMN_KEYS, ToolsSearch } from "./tool-queries";
import { countOrDash, durationOrDash, waitOrDash } from "./tool-format";
import { KINDS } from "./tool-kinds";
import { ToolNameLink, rowTabStop } from "./tool-name-link";
import { SPLIT_FILL } from "./split-bar";
import { ToolTableKey } from "./tool-table-key";
import {
  OUTCOME_KEYS,
  OUTCOME_NAMES,
  UNSUCCESSFUL_KEYS,
  problemsFirst,
  unsuccessful,
  waitShare,
} from "./tool-rows";
import type { Problem, ToolRow } from "./tool-rows";

/** Problem rows pinned over the rest; past it, one row offers the Problems filter. */
const PINNED_PROBLEM_LIMIT = 5;

type ToolColumnKey = (typeof TOOL_COLUMN_KEYS)[number];

const toolsRoute = getRouteApi("/tools/");

const DEFAULT_SORT: Sort<ToolColumnKey> = { key: "calls", direction: "descending" };

// p99, the run time and the attributed spend are on each tool's own page.
const TOOL_COLUMNS = [
  { key: "name", label: "Name", isNumeric: false, className: "" },
  { key: "calls", label: "Calls", isNumeric: true, className: "" },
  // Sorted by the failure rate, which the cell prints beside its bar.
  {
    key: "outcome",
    label: "Unsuccessful",
    isNumeric: true,
    // The bars take the width the others leave.
    isFill: true,
    className: "",
    info: (
      <InfoTip label="About unsuccessful calls">
        The bar counts the calls that failed, were refused or were cancelled, on one scale for every
        tool. The percent is the failure rate: failed calls of the calls with a known outcome. A
        tool with refused calls and no failures draws a bar at 0.0%.
      </InfoTip>
    ),
  },
  {
    key: "total",
    label: "Total time",
    isNumeric: true,
    className: "",
    info: (
      <InfoTip label="About total time">
        The durations of the calls added up, permission waits included. Calls that ran side by side
        each count in full. A program has none, since one shell call can run several.
      </InfoTip>
    ),
  },
  { key: "p50", label: "p50", isNumeric: true, className: "" },
  // A call's duration runs to its end, so it includes the wait for a permission decision.
  { key: "p95", label: "p95", isNumeric: true, className: "" },
  // Sorted by the time spent waiting.
  { key: "waits", label: "Waits", isNumeric: true, className: "" },
  { key: "denied", label: "Decisions", isNumeric: true, className: "" },
  { key: "trend", label: "7 days", isNumeric: true, className: "w-24" },
] as const satisfies ReadonlyArray<Column<ToolColumnKey>>;

// Keep the full table's saved widths when sorting changes which columns fit on a phone.
const WIDTHS_ID = TOOL_COLUMNS.map(({ label }) => label).join("|");

/**
 * On a phone the third column follows the sort, with unsuccessful calls beside Name and Calls
 * by default. A tablet keeps the failure bars and both durations alongside a requested measure.
 * The same list controls which reads the page needs.
 */
export function useToolColumns(): ReadonlyArray<Column<ToolColumnKey>> {
  const { sort } = toolsRoute.useSearch();
  const isPhone = useIsPhone();
  const isNarrow = useIsBelow("lg");
  if (!isNarrow) return TOOL_COLUMNS;
  const measure = sort === undefined || sort === "name" || sort === "calls" ? "outcome" : sort;
  return TOOL_COLUMNS.filter(
    ({ key }) =>
      key === "name" ||
      key === "calls" ||
      key === measure ||
      (!isPhone && (key === "outcome" || key === "p50" || key === "p95")),
  );
}

/** A row's value in `key`'s column, which the column sorts by. */
function sortValue(row: ToolRow, key: ToolColumnKey): number | string | null {
  switch (key) {
    case "name":
      return row.name;
    case "calls":
      return row.calls;
    case "outcome":
      return row.failureRate;
    case "total":
      return row.totalMs;
    case "p50":
      return row.p50Ms;
    case "p95":
      return row.p95Ms;
    case "waits":
      return row.wait?.ms ?? null;
    case "denied":
      // The cell's denied count, which adds the calls a person aborted.
      return row.decisions?.denied ?? row.denied;
    case "trend":
      return row.trend?.reduce<number>((sum, calls) => sum + (calls ?? 0), 0) ?? null;
    default: {
      const unknown: never = key;
      throw new Error(`cannot sort tools by ${String(unknown)}`);
    }
  }
}

/**
 * A row's p95, with the share of it waiting for a permission decision and its permission check's
 * p95 on hover where known.
 */
function P95Cell({ row }: { row: ToolRow }) {
  const share = waitShare(row);
  const checkMs = row.permissionCheckP95Ms;
  if (share === null && checkMs === null) return durationOrDash(row.p95Ms);
  // A p95 splits into execution and wait only where the waits tell the share; a check is its own.
  const split =
    share === null || row.p95Ms === null
      ? null
      : { executionMs: row.p95Ms - row.p95Ms * share, waitMs: row.p95Ms * share };
  return (
    // Raised over the row's link, so its card opens on hover.
    <TruncatedText
      className="relative z-1"
      tip={
        <>
          <CardTitle>p95, including permission waits</CardTitle>
          {split !== null && (
            <>
              <CardRow name="Execution">{durationOrDash(split.executionMs)}</CardRow>
              <CardRow name="Permission wait">{durationOrDash(split.waitMs)}</CardRow>
            </>
          )}
          {checkMs !== null && (
            <CardRow name="Permission check p95">{durationOrDash(checkMs)}</CardRow>
          )}
          <CardNote>
            {[
              split === null ? null : "The wait is the p95 of the waits.",
              checkMs === null ? null : "The check is how long Claude Code took to decide a call.",
            ]
              .filter((note) => note !== null)
              .join(" ")}
          </CardNote>
        </>
      }
    >
      {durationOrDash(row.p95Ms)}
    </TruncatedText>
  );
}

// The table's most calls that didn't succeed, which every row's failure bar is scaled to.
const FailureScale = createContext<number | null>(null);

function useFailureScale(): number {
  const scale = use(FailureScale);
  if (scale === null) throw new Error("useFailureScale must be used inside FailureScale");
  return scale;
}

/** The failure bar's width, which its `w-(--w)` class reads. */
interface BarStyle extends CSSProperties {
  "--w": string;
}

/** An outcome part's share of the bar, which its `grow-(--grow)` class reads. */
interface PartStyle extends CSSProperties {
  "--grow": number;
}

/**
 * A row's unsuccessful calls: one bar of its failed, refused and cancelled calls on the table's
 * shared scale, split by outcome, then its failure rate; the rate alone until the outcomes load.
 * Its card lists every outcome and the failure rate, so a bar at 0.0% reads as refusals.
 */
function OutcomeCell({ row }: { row: ToolRow }) {
  const scale = useFailureScale();
  const isFailing = row.problems.some((problem) => problem.label === "Failing");
  const rate = (
    <span className={cn(isFailing && "text-critical")}>
      {row.failureRate === null ? (
        NO_VALUE
      ) : (
        <>
          {formatValue(kitValue(row.failureRate, "ratio"), "percent")}
          <span className="sr-only"> failed</span>
        </>
      )}
    </span>
  );
  const { outcome } = row;
  if (outcome === null) return rate;
  const barStyle: BarStyle = { "--w": `${String((unsuccessful(outcome) / scale) * 100)}%` };
  const present = OUTCOME_KEYS.filter((key) => outcome[key] > 0);
  const words = present
    .map((key) => `${OUTCOME_NAMES[key]} ${countOrDash(outcome[key])}`)
    .join(", ");
  return (
    <TruncatedText
      className="relative z-1 flex items-center gap-3"
      tip={
        <>
          <CardTitle>Outcomes</CardTitle>
          {present.map((key) => (
            <CardRow key={key} name={OUTCOME_NAMES[key]}>
              {countOrDash(outcome[key])}
            </CardRow>
          ))}
          <CardDivider>
            <CardRow name="Failure rate">
              {row.failureRate === null
                ? NO_VALUE
                : formatValue(kitValue(row.failureRate, "ratio"), "percent")}
            </CardRow>
          </CardDivider>
        </>
      }
    >
      <span aria-hidden="true" className="flex h-2.5 flex-1">
        <span className="flex h-full w-(--w) gap-px" style={barStyle}>
          {UNSUCCESSFUL_KEYS.map((key) => {
            if (outcome[key] === 0) return null;
            const style: PartStyle = { "--grow": outcome[key] };
            return (
              <i
                key={key}
                className={cn("block h-full min-w-px grow-(--grow)", SPLIT_FILL[key])}
                style={style}
              />
            );
          })}
        </span>
      </span>
      <span className="sr-only">{words}. </span>
      <span className="w-10 shrink-0 text-right">{rate}</span>
    </TruncatedText>
  );
}

/**
 * A row's decisions: the denied count, with the calls not asked about and asked and allowed on
 * hover; "not asked" when no call was asked or denied; the denied count alone for a row whose waits
 * aren't told apart.
 */
function DecisionsCell({ row }: { row: ToolRow }) {
  const { decisions } = row;
  if (decisions === null) return countOrDash(row.denied);
  const tip = (
    <>
      <CardRow name="Not asked">{countOrDash(decisions.unasked)}</CardRow>
      <CardRow name="Asked and allowed">{countOrDash(decisions.asked)}</CardRow>
      <CardRow name="Denied">{countOrDash(decisions.denied)}</CardRow>
    </>
  );
  // No prompt says why a call went unasked: a configured rule, a mode or a classifier.
  if (decisions.asked === 0 && decisions.denied === 0) {
    return (
      <TruncatedText className="relative z-1 text-muted-foreground" tip={tip}>
        not asked
      </TruncatedText>
    );
  }
  return (
    <TruncatedText
      className={cn("relative z-1", decisions.denied === 0 && "text-muted-foreground")}
      tip={tip}
    >
      {countOrDash(decisions.denied)} denied
    </TruncatedText>
  );
}

/** A row's kind icon, or its worst problem's status icon in the kind icon's place. */
function RowIcon({ row }: { row: ToolRow }) {
  const [worst] = row.problems;
  if (worst === undefined) {
    const { Icon, label } = KINDS[row.kind];
    return (
      <Icon
        aria-label={label}
        className="size-3.5 shrink-0 text-muted-foreground @max-[23rem]/table:sr-only"
      />
    );
  }
  return <ProblemIcon level={worst.level} />;
}

/** A problem's status icon, in the 13px slot a kind's icon takes. */
function ProblemIcon({ level }: { level: Problem["level"] }) {
  return level === "critical" ? (
    <CircleXIcon aria-hidden="true" className="size-3.5 shrink-0 text-critical" />
  ) : (
    <TriangleAlertIcon aria-hidden="true" className="size-3.5 shrink-0 text-warning" />
  );
}

/** The row's name with its icon, its harness and, for a row with a problem, its labels. */
function NameCell({ row }: { row: ToolRow }) {
  const [worst] = row.problems;
  return (
    <TableCell className="@max-5xl/table:max-w-68 @max-4xl/table:max-w-50 @max-[40rem]/table:max-w-44 @max-[23rem]/table:max-w-29">
      <span className="flex min-w-0 items-center gap-2 @max-[23rem]/table:gap-1">
        <RowIcon row={row} />
        <ToolNameLink row={row} />
        {row.harness !== null && isHarness(row.harness) && (
          <TruncatedText
            className="relative z-1 inline-flex shrink-0"
            tip={harnessName(row.harness)}
          >
            <HarnessMark harness={row.harness} />
          </TruncatedText>
        )}
        {worst !== undefined && (
          // The worst problem names the row; the rest count after it, every label on hover.
          <TruncatedText
            tip={row.problems.map((problem) => (
              <CardRow key={problem.label} name={problem.label}>
                {problem.level === "critical" ? "Critical" : "Warning"}
              </CardRow>
            ))}
            className={cn(
              "relative z-1 ml-0.5 shrink-0 overflow-visible text-xs font-medium @max-4xl/table:hidden",
              worst.level === "critical" ? "text-critical" : "text-warning",
            )}
          >
            · {worst.label}
            {row.problems.length > 1 && (
              <span className="text-2xs font-normal text-muted-foreground tabular-nums">
                {" "}
                +{row.problems.length - 1}
              </span>
            )}
          </TruncatedText>
        )}
      </span>
    </TableCell>
  );
}

/** The row after the pinned problems that names how many more there are and filters to them. */
function MoreProblemsRow({
  columnCount,
  hiddenCount,
  level,
  onShow,
}: {
  columnCount: number;
  hiddenCount: number;
  level: Problem["level"];
  onShow: () => void;
}) {
  return (
    <TableRow>
      <TableCell colSpan={columnCount}>
        <button
          type="button"
          onClick={onShow}
          className="flex items-center gap-2 py-1 text-left whitespace-normal text-fg-1 hover:text-foreground hover:underline"
        >
          <ProblemIcon level={level} />
          {formatValue(hiddenCount, "count")} more {hiddenCount === 1 ? "tool has" : "tools have"}{" "}
          problems: show only the tools with problems
        </button>
      </TableCell>
    </TableRow>
  );
}

/** Seven daily counts on one scale, with the busiest day in the tip. */
function ToolTrend({ row }: { row: ToolRow }) {
  if (row.trend === null) return NO_VALUE;
  if (row.trend.length === 0) return "0";
  return (
    <TruncatedText
      className="relative z-1 ml-auto block w-16 overflow-visible"
      tip={
        <>
          <CardTitle>{row.name}, the last 7 days</CardTitle>
          <CardRow name="Calls">
            {formatValue(
              row.trend.reduce<number>((sum, calls) => sum + (calls ?? 0), 0),
              "count",
            )}
          </CardRow>
          <CardRow name="Busiest day">
            {formatValue(Math.max(0, ...row.trend.map((calls) => calls ?? 0)), "count")}
          </CardRow>
        </>
      }
    >
      <Spark
        series={[{ id: row.id, values: row.trend }]}
        colorBy="neutral"
        neutralInk="fg-1"
        shape="bars"
        className="block h-5 w-16"
      />
    </TruncatedText>
  );
}

function toolCell(
  row: ToolRow,
  column: ToolColumnKey,
  { isTrendPending }: { isTrendPending: boolean },
): ReactNode {
  switch (column) {
    case "name":
      return <NameCell row={row} />;
    case "calls":
      return (
        <TableCell variant="numeric">
          {row.calls === null ? NO_VALUE : row.calls.toLocaleString()}
        </TableCell>
      );
    case "outcome":
      return (
        <TableCell variant="chart">
          <OutcomeCell row={row} />
        </TableCell>
      );
    case "total":
      return <TableCell variant="numeric">{durationOrDash(row.totalMs)}</TableCell>;
    case "p50":
      return <TableCell variant="numeric">{durationOrDash(row.p50Ms)}</TableCell>;
    case "p95":
      return (
        <TableCell variant="numeric">
          <P95Cell row={row} />
        </TableCell>
      );
    case "waits":
      return <TableCell variant="numeric">{waitOrDash(row.wait)}</TableCell>;
    case "denied":
      return (
        <TableCell variant="numeric">
          <DecisionsCell row={row} />
        </TableCell>
      );
    case "trend":
      return (
        <TableCell variant="chart" className="text-right">
          {isTrendPending ? (
            <InlineSkeleton aria-hidden="true" className="h-3 w-16" />
          ) : (
            <ToolTrend row={row} />
          )}
        </TableCell>
      );
    default: {
      const unknown: never = column;
      throw new Error(`cannot show tool column ${String(unknown)}`);
    }
  }
}

interface ToolRowViewProps {
  row: ToolRow;
  isTrendPending: boolean;
  columns: ReadonlyArray<Column<ToolColumnKey>>;
}

function ToolRowView({ row, columns, isTrendPending }: ToolRowViewProps) {
  const [worst] = row.problems;
  return (
    <TableRow {...rowTabStop(row)} {...(worst === undefined ? {} : { level: worst.level })}>
      {columns.map(({ key }) => (
        <Fragment key={key}>{toolCell(row, key, { isTrendPending })}</Fragment>
      ))}
    </TableRow>
  );
}

interface ToolView {
  readonly search: ToolsSearch;
  readonly setView: (view: Partial<ToolsSearch>) => void;
  readonly pickedKinds: ReadonlySet<RowKind>;
  readonly isProblemsOnly: boolean;
}

/** The table and filters read and update a single view in the current URL. */
export function useToolView(): ToolView {
  // Harness changes scope the whole page. Back undoes them, skipping table-only picks.
  const search = toolsRoute.useSearch();
  const navigate = toolsRoute.useNavigate();
  // A failed navigation renders in the route's error component.
  const setView = (view: Partial<ToolsSearch>) =>
    void navigate({
      search: (previous) => ({ ...previous, ...view }),
      replace: !("harness" in view) || view.harness === search.harness,
    });
  // The kinds picked in the sidebar; none picked lists every kind.
  const pickedKinds: ReadonlySet<RowKind> = new Set(search.kind);
  const isProblemsOnly = search.problems === true;
  return { search, setView, pickedKinds, isProblemsOnly };
}

interface ToolTableProps {
  rows: readonly ToolRow[];
  isPending: boolean;
  pendingTrends: ReadonlySet<RowKind>;
  isDecisionPending: boolean;
  /** A caveat about some columns, such as a read that failed, as a warning icon after the title; null for none. */
  warning: ReactNode;
}

/**
 * Every tool, program, MCP server, skill, subagent type and hook in one ranked table, filtered by
 * kind or to the rows with a problem. The first rows with a problem, up to `PINNED_PROBLEM_LIMIT`,
 * stay pinned first in any order; a row past them offers the Problems filter, which lists them all.
 */
export function ToolTable({
  rows,
  isPending,
  pendingTrends,
  isDecisionPending,
  warning,
}: ToolTableProps) {
  const [resetSlot, setResetSlot] = useState<HTMLElement | null>(null);
  const columns = useToolColumns();
  const failureScale = Math.max(
    1,
    ...rows.map((row) => (row.outcome === null ? 0 : unsuccessful(row.outcome))),
  );
  const { search, setView, pickedKinds, isProblemsOnly } = useToolView();
  const { sort, headerSort } = useColumnSort<ToolColumnKey>({
    initial: DEFAULT_SORT,
    columns: TOOL_COLUMNS,
    control: {
      sort: {
        key: search.sort ?? DEFAULT_SORT.key,
        direction: search.direction ?? DEFAULT_SORT.direction,
      },
      onChange: (next) => {
        const isDefault =
          next.key === DEFAULT_SORT.key && next.direction === DEFAULT_SORT.direction;
        setView({
          sort: isDefault ? undefined : next.key,
          direction: isDefault ? undefined : next.direction,
        });
      },
    },
  });
  const problemRowsOfAll = rows.filter((row) => row.problems.length > 0);
  const shown = rows.filter(
    (row) =>
      (pickedKinds.size === 0 || pickedKinds.has(row.kind)) &&
      (!isProblemsOnly || row.problems.length > 0),
  );
  // A kind arriving early mustn't jump to the top. If no trend arrived, keep
  // ranking by calls through the retry instead of sorting missing values by name.
  const isWaitingForTrends =
    sort.key === "trend" && shown.some((row) => pendingTrends.has(row.kind));
  const isSorting = isWaitingForTrends || (sort.key === "denied" && isDecisionPending);
  const order =
    isWaitingForTrends || (sort.key === "trend" && shown.every((row) => row.trend === null))
      ? DEFAULT_SORT
      : sort;
  const ordered = problemsFirst(
    sortedRows(shown, (row) => sortValue(row, order.key), order.direction),
  );
  // The Problems filter lists every problem; elsewhere the worst few stay pinned over the rest.
  const problemRows = ordered.filter((row) => row.problems.length > 0);
  const unpinnedProblemCount = isProblemsOnly
    ? 0
    : Math.max(problemRows.length - PINNED_PROBLEM_LIMIT, 0);
  const unpinnedLevel = problemRows
    .slice(PINNED_PROBLEM_LIMIT)
    .some((row) => row.problems.some((problem) => problem.level === "critical"))
    ? "critical"
    : "warning";
  const listed =
    unpinnedProblemCount === 0
      ? ordered
      : [
          ...problemRows.slice(0, PINNED_PROBLEM_LIMIT),
          ...ordered.filter((row) => row.problems.length === 0),
        ];
  const { visible, showAllState } = useRowLimit(listed, {
    view: `${[...pickedKinds].join("+") || "all"}${isProblemsOnly ? "-problems" : ""}`,
    isCapped: !isProblemsOnly,
  });
  const isCritical = problemRowsOfAll.some((row) =>
    row.problems.some((problem) => problem.level === "critical"),
  );
  const sortLabel = TOOL_COLUMNS.find((column) => column.key === order.key)?.label ?? "";
  function renderRow(row: ToolRow) {
    return (
      <ToolRowView
        key={row.id}
        row={row}
        columns={columns}
        isTrendPending={pendingTrends.has(row.kind)}
      />
    );
  }
  const emptyMessage =
    search.harness !== undefined || pickedKinds.size > 0
      ? "No tools match these filters."
      : "No tool calls in this range";

  return (
    // From 90rem the page scrolls the table, its header under the top bar; once a reader widens
    // its columns it scrolls sideways in its own box, so no column is cut off.
    <div className="min-[90rem]:[&_th]:top-top-bar min-[90rem]:[&>[data-slot=table-container]]:overflow-visible min-[90rem]:[&>[data-slot=table-container]:has(>table[data-resized])]:overflow-x-auto">
      <div className="section-head">
        <h2 className="section-title">Tools</h2>
        {warning}
        {!isPending && (
          <span className="truncate text-xs text-muted-foreground">
            {formatValue(shown.length, "count")} {shown.length === 1 ? "tool" : "tools"}
            {isSorting ? " · Sorting…" : ` by ${sortLabel.toLowerCase()}`}
            {isCritical && problemRowsOfAll.length > 0 && (
              <span className="text-critical">, {problemRowsOfAll.length} with a problem</span>
            )}
          </span>
        )}
        {/* The key to the Unsuccessful column's bars, in the title row so no footer row holds it. */}
        <span className="ml-auto shrink-0 text-xs text-muted-foreground max-sm:hidden">
          <ToolTableKey />
        </span>
        <div className="flex shrink-0 items-center gap-2 max-sm:ml-auto">
          <ResetSlot ref={setResetSlot} />
          {columns.length < TOOL_COLUMNS.length && (
            <DropdownMenu>
              <DropdownMenuTrigger
                render={
                  <Button variant="menu" className="-mr-2.5" aria-label="Sort tools by">
                    Sort <ChevronDownIcon aria-hidden="true" data-icon="inline-end" />
                  </Button>
                }
              />
              <DropdownMenuContent align="end">
                <DropdownMenuRadioGroup
                  value={sort.key}
                  onValueChange={(key) => {
                    const column = TOOL_COLUMNS.find((candidate) => candidate.key === key);
                    if (column !== undefined && column.key !== sort.key)
                      headerSort(column).onSort();
                  }}
                >
                  {TOOL_COLUMNS.map(({ key, label }) => (
                    <DropdownMenuRadioItem key={key} value={key} closeOnClick>
                      {label}
                    </DropdownMenuRadioItem>
                  ))}
                </DropdownMenuRadioGroup>
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>
      </div>
      <ResetSlotProvider slot={resetSlot}>
        <FailureScale value={failureScale}>
          <Table
            storageId={WIDTHS_ID}
            density="responsive"
            aria-busy={isPending || isSorting || undefined}
            view={{
              isChanged:
                sort.key !== DEFAULT_SORT.key ||
                sort.direction !== DEFAULT_SORT.direction ||
                pickedKinds.size > 0 ||
                isProblemsOnly,
              onReset: () =>
                setView({
                  sort: undefined,
                  direction: undefined,
                  kind: undefined,
                  problems: undefined,
                }),
            }}
          >
            <SortableHeader
              columns={columns}
              headerSort={(column) => ({
                ...headerSort(column),
                direction: column.key === order.key ? order.direction : "none",
                reserveSpace: columns.length > 3,
              })}
            />
            <TableBody>
              {isPending ? (
                <SkeletonRows columns={columns} count={11} />
              ) : (
                <>
                  {visible.slice(0, PINNED_PROBLEM_LIMIT).map(renderRow)}
                  {unpinnedProblemCount > 0 && (
                    <MoreProblemsRow
                      columnCount={columns.length}
                      hiddenCount={unpinnedProblemCount}
                      level={unpinnedLevel}
                      onShow={() => {
                        setView({ problems: true });
                      }}
                    />
                  )}
                  {visible.slice(PINNED_PROBLEM_LIMIT).map(renderRow)}
                </>
              )}
              {!isPending && showAllState !== null && (
                <ShowAllRow columnCount={columns.length} noun="rows" {...showAllState} />
              )}
            </TableBody>
          </Table>
        </FailureScale>
      </ResetSlotProvider>
      {!isPending && ordered.length === 0 && (
        <TableEmpty>{isProblemsOnly ? "No tool has a problem" : emptyMessage}</TableEmpty>
      )}
    </div>
  );
}
