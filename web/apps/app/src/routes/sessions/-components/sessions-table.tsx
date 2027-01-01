import { SessionName } from "#/components/session-name";
import { parallelSessionNames, sessionName } from "#/lib/session-name";
import { cn } from "cn";
import { useGetSession } from "@scry/api/endpoints/sessions/sessions";
import type { SessionListItemOutput, TreeRollupOutput } from "@scry/api/model";
import { Link } from "@tanstack/react-router";
import BotIcon from "lucide-react/icons/bot";
import { Fragment, memo, useDeferredValue, useMemo, useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import { BillingKindsTip } from "#/components/billing-kinds-tip";
import { NO_VALUE, formatCompactDuration, formatValue } from "#/components/charts/format";
import { basisAmount, dollarAmounts, useSpendBasis } from "#/lib/billing";
import { Badge } from "#/components/ui/badge";
import { Button } from "#/components/ui/button";
import { Empty, EmptyTitle } from "#/components/ui/empty";
import { HarnessLogo } from "#/components/ui/harness-logo";
import { CardRow } from "#/components/ui/hover-card";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { InlineTip } from "#/components/ui/inline-tip";
import { useRowTooltip } from "#/components/ui/row-tooltip";
import { TruncatedText } from "#/components/ui/truncated-text";
import { timeShare } from "#/lib/time-cursor";
import { HEADER_PARAMS, rootTree } from "#/routes/sessions/$sessionId/-components/session-queries";
import { QuarterGrid } from "./quarter-grid";
import { ColumnCell } from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import {
  ROW_LINK_SELECTOR,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
  magnitudeColor,
} from "#/components/ui/table";
import { HARNESS_NAMES, isHarness } from "#/lib/harness";
import { useImportingMessage } from "#/lib/history-import";
import { modelName } from "#/lib/model-name";
import { NO_PROJECT_LABEL, projectName } from "#/lib/project-name";
import { hasOnlyRunTree, sessionStateWithRunningFlag, tokenTotal } from "./session-list";
import type { SessionState } from "./session-list";
import { ModelList } from "./model-list";
import { PullRequestLinks } from "./pull-request-links";
import { SessionStatus } from "./session-status";
import { momentText, startedText, treeDurationText } from "./session-time";
import { SpendAmount } from "#/components/spend-amount";
import type { SessionSort } from "./session-queries";
import type { SpanStyle } from "#/lib/css-var-style";

/** A column of the sessions table, which the Columns menu and the sort headers name. */
export type SessionColumnKey =
  | "status"
  | "session"
  | "span"
  | "model"
  | "project"
  | "branch"
  | "started"
  | "duration"
  | "turns"
  | "tools"
  | "tokens"
  | "context"
  | "cost"
  | "errors";

/**
 * Every column of the sessions table, in display order. Each is as wide as its content (the shared
 * table's rule), When its fixed 192px for its bar, and Session, the fill column, takes the rest of
 * the row (web/DESIGN.md "Interactions").
 */
export const SESSION_COLUMNS = [
  { key: "status", label: "Status", isNumeric: false, className: "text-xs" },
  // On a phone leave 11rem for Status and Started together, so a start with its year ("Dec 30,
  // 2026", as every January shows) fits before the fade.
  {
    key: "session",
    label: "Session",
    isNumeric: false,
    className: "min-w-40 max-sm:min-w-[clamp(9rem,100vw-11rem,18rem)]",
  },
  // When each session ran, on the listed sessions' span, at a fixed width that grows past 2400px to
  // take the width the capped title leaves.
  { key: "span", label: "When", isNumeric: false, className: "w-48 min-[2400px]:w-144" },
  // A phone leaves the model and project to the session page, so the title has the room.
  {
    key: "model",
    label: "Model",
    isNumeric: false,
    className: "text-muted-foreground max-sm:hidden",
  },
  { key: "project", label: "Project", isNumeric: false, className: "max-sm:hidden" },
  { key: "branch", label: "Branch", isNumeric: false, className: "text-muted-foreground" },
  { key: "started", label: "Started", isNumeric: true, className: "" },
  { key: "duration", label: "Duration", isNumeric: true, className: "" },
  { key: "turns", label: "Turns", isNumeric: true, className: "" },
  { key: "tools", label: "Tool calls", isNumeric: true, className: "" },
  { key: "tokens", label: "Tokens", isNumeric: true, className: "" },
  { key: "context", label: "Context peak", isNumeric: true, className: "" },
  {
    key: "cost",
    label: "Cost",
    isNumeric: true,
    className: "",
    info: <BillingKindsTip />,
  },
  { key: "errors", label: "Request errors", isNumeric: true, className: "" },
] as const satisfies ReadonlyArray<Column<SessionColumnKey>>;

/** The columns every default shows. */
const BASE_COLUMNS: ReadonlySet<SessionColumnKey> = new Set([
  "status",
  "session",
  "model",
  "project",
  "started",
  "duration",
  "tools",
  "cost",
  "errors",
]);

// The row's room for its base columns at their content (about 700px) and the title near its 56ch
// cap (about 520px), then each other column's content width, in the order the defaults add them.
const BASE_ROW_PX = 1220;
const ADDED_COLUMNS: ReadonlyArray<readonly [SessionColumnKey, number]> = [
  ["branch", 168],
  ["turns", 54],
  ["span", 192],
  ["tokens", 66],
  ["context", 98],
];

// The row that holds every base column and a title of about 240px, then the base columns a
// narrower table drops first, each with its content width.
const FIT_ROW_PX = 930;
const SHED_COLUMNS: ReadonlyArray<readonly [SessionColumnKey, number]> = [
  ["model", 104],
  ["project", 106],
  ["errors", 65],
  ["duration", 78],
  ["started", 84],
];

/**
 * The columns the table shows until the reader picks their own, for the table's width in px (0
 * before it is measured) and whether the screen is a phone, whose CSS already hides Model and
 * Project: the base columns less those a table under about 930px has no room for, then each other
 * one that fits beside a title near its cap. A phone keeps the other columns a swipe away.
 */
export function defaultSessionColumns(
  tableWidthPx: number,
  isPhone: boolean,
): ReadonlySet<SessionColumnKey> {
  const columns = new Set(BASE_COLUMNS);
  if (tableWidthPx > 0 && !isPhone) {
    let short = FIT_ROW_PX - tableWidthPx;
    for (const [key, widthPx] of SHED_COLUMNS) {
      if (short <= 0) break;
      columns.delete(key);
      short -= widthPx;
    }
  }
  let room = tableWidthPx - BASE_ROW_PX;
  for (const [key, widthPx] of ADDED_COLUMNS) {
    if (widthPx > room) continue;
    columns.add(key);
    room -= widthPx;
  }
  return columns;
}

/** The server's sort key for each column it can order the list by; Branch and Context peak have none. */
export const COLUMN_SORTS: Partial<Record<SessionColumnKey, SessionSort>> = {
  status: "status",
  session: "title",
  model: "model",
  project: "project",
  started: "started",
  duration: "duration",
  turns: "turns",
  tools: "tools",
  tokens: "tokens",
  cost: "cost",
  errors: "errors",
};

/** What the loaded rows can be grouped by, client-side. */
export type SessionGroup = "none" | "project" | "harness" | "model" | "status";

/** The label the Group by menu gives each grouping. */
export const SESSION_GROUPS = {
  none: "None",
  project: "Project",
  harness: "Harness",
  model: "Model",
  status: "Status",
} as const satisfies Record<SessionGroup, string>;

interface SessionsTableProps {
  /** The globally ordered page returned by the server. */
  rows: readonly SessionListItemOutput[];
  /** The columns the reader picked, in any order; they show in `SESSION_COLUMNS`' order. */
  visible: ReadonlySet<SessionColumnKey>;
  group: SessionGroup;
  /** When the list was fetched, which decides whether a session with no end still runs. */
  nowMs: number;
  sort: SessionSort;
  direction: "asc" | "desc";
  onSort: (sort: SessionSort) => void;
  /** Whether a search or filter is set, which an empty list offers to clear. */
  hasFilters: boolean;
  onReset: () => void;
  /** Whether the sort, filters, grouping or columns differ from the defaults, for Reset view. */
  isViewChanged: boolean;
  /** Restores the default sort, filters, grouping and columns. */
  onResetView: () => void;
  /** The session last opened from the list, marked when the reader comes back; null for none. */
  openedId: string | null;
  onOpen: (sessionId: string) => void;
  /**
   * How many rows paint with the table; the rest follow in a background render that input can
   * interrupt, so opening the list paints at once. Enough to fill the screen at the scroll the list
   * comes back to.
   */
  firstRowCount: number;
}

/**
 * Root sessions with tree rollups and expandable children, in the server's selected order.
 */
export function SessionsTable({
  rows,
  visible,
  group,
  nowMs,
  sort,
  direction,
  onSort,
  hasFilters,
  onReset,
  isViewChanged,
  onResetView,
  openedId,
  onOpen,
  firstRowCount,
}: SessionsTableProps) {
  const importing = useImportingMessage();
  // Grouped rows draw whole, as each group's count heads its rows.
  const deferredRows = useDeferredValue(rows, rows.slice(0, firstRowCount));
  const shownRows = group === "none" ? deferredRows : rows;
  // Let the browser size Status from the whole page on the first paint. A wider state in
  // the deferred rows would otherwise push every visible session title to the right.
  const statusLabels =
    shownRows.length < rows.length
      ? new Set(rows.map(({ session }) => rowState(session).label))
      : null;
  const sortDirection = direction === "asc" ? "ascending" : "descending";
  const columns: ReadonlyArray<Column<SessionColumnKey>> = SESSION_COLUMNS.filter((column) =>
    visible.has(column.key),
  );
  // What every row shares, kept stable while its inputs hold, so a click elsewhere on the page
  // (a filter, the sort menu) re-renders no row (`RootRows` is memoised).
  const basis = useSpendBasis();
  const row: RowShared = useMemo(() => {
    const tintOf = (item: (typeof rows)[number]) =>
      basisAmount(dollarAmounts(item.tree.cost_estimated_nano_usd), basis);
    const spans = rows.map((item) => rowSpan(item, nowMs));
    return {
      columns,
      nowMs,
      tintOf,
      parallel: parallelSessionNames(rows),
      costMax: Math.max(0, ...rows.map(tintOf)),
      openedId,
      onOpen,
      extent: {
        startMs: Math.min(...spans.map((span) => span.fromMs)),
        endMs: Math.max(...spans.map((span) => span.toMs)),
      },
    };
  }, [columns, nowMs, rows, openedId, onOpen, basis]);
  const rowsOf = (items: readonly SessionListItemOutput[]) =>
    items.map((item) => <RootRows key={item.session.id} item={item} row={row} depth={0} />);
  return (
    <>
      <Table storageId="sessions" view={{ isChanged: isViewChanged, onReset: onResetView }}>
        <TableHeader>
          <TableRow>
            {columns.map((column) => {
              const sortKey = COLUMN_SORTS[column.key];
              return (
                <TableHead
                  key={column.key}
                  variant={column.isNumeric ? "numeric" : "default"}
                  className={column.className}
                  info={column.info}
                  isFill={column.key === "session"}
                  {...(sortKey === undefined
                    ? {}
                    : {
                        sort: {
                          reserveSpace: false,
                          direction: sortKey === sort ? sortDirection : "none",
                          onSort: () => onSort(sortKey),
                        },
                      })}
                >
                  {column.label}
                </TableHead>
              );
            })}
          </TableRow>
        </TableHeader>
        <TableBody>
          {group === "none"
            ? rowsOf(shownRows)
            : groupRows(rows, group).map(({ key, label, items }) => (
                <Fragment key={key}>
                  <TableRow>
                    <TableCell size="xs" colSpan={columns.length}>
                      <span className="flex items-center gap-2 font-medium">
                        {label}
                        <span className="font-normal text-muted-foreground tabular-nums">
                          {formatValue(items.length, "count")}
                        </span>
                      </span>
                    </TableCell>
                  </TableRow>
                  {rowsOf(items)}
                </Fragment>
              ))}
        </TableBody>
        {/* A zero-height cell measures the states without changing the column name used for
            saved widths or counting the sort arrow. Status is first whenever it is visible. */}
        {statusLabels !== null && visible.has("status") && (
          <tfoot aria-hidden="true" className="invisible max-sm:hidden">
            <tr>
              <td className="pr-(--cell-pad) pl-5 text-xs whitespace-nowrap">
                {Array.from(statusLabels, (label) => (
                  <span key={label} className="block h-0 overflow-clip pl-5">
                    {label}
                  </span>
                ))}
              </td>
            </tr>
          </tfoot>
        )}
      </Table>
      {rows.length === 0 && (
        <Empty>
          <EmptyTitle>
            {importing ?? (hasFilters ? "No sessions match" : "No sessions in this range")}
          </EmptyTitle>
          {hasFilters && <Button onClick={onReset}>Clear search and filters</Button>}
        </Empty>
      )}
    </>
  );
}

/** What every row of the table shares: its columns, clock, Cost tint scale and the opened row. */
interface RowShared {
  readonly parallel: ReadonlyMap<string, string>;
  readonly columns: ReadonlyArray<Column<SessionColumnKey>>;
  readonly nowMs: number;
  readonly tintOf: (item: SessionListItemOutput) => number;
  readonly costMax: number;
  readonly openedId: string | null;
  readonly onOpen: (sessionId: string) => void;
  /** The listed sessions' span, from the earliest start to the latest end, which When draws on. */
  readonly extent: { readonly startMs: number; readonly endMs: number };
}

/** A listed session's own span: its start to its tree's end, or now while it runs. */
function rowSpan(item: SessionListItemOutput, nowMs: number): { fromMs: number; toMs: number } {
  const fromMs = Date.parse(item.session.start);
  const toMs = item.session.is_running ? nowMs : fromMs + item.tree.duration_ms;
  return { fromMs, toMs: Math.max(fromMs, toMs) };
}

/** A root session's row, `depth` below its list row, and its child sessions once opened. */
const RootRows = memo(function RootRows({
  item,
  row,
  depth,
}: {
  item: SessionListItemOutput;
  row: RowShared;
  depth: number;
}) {
  const [isOpen, setIsOpen] = useState(false);
  return (
    <>
      <SessionRow
        item={item}
        row={row}
        depth={depth}
        childToggle={{
          isOpen,
          onToggle: () => {
            setIsOpen((wasOpen) => !wasOpen);
          },
        }}
      />
      {isOpen && <ChildRows sessionId={item.session.id} row={row} rootDepth={depth} />}
    </>
  );
});

/** The sessions below `sessionId` in its tree, each indented under its parent. */
function ChildRows({
  sessionId,
  row,
  rootDepth,
}: {
  sessionId: string;
  row: RowShared;
  /** How far below its list row the root sits. */
  rootDepth: number;
}) {
  // The root's header, read as its session page reads it, holds its tree.
  const detail = useGetSession(sessionId, HEADER_PARAMS);
  if (detail.status !== "success") {
    return (
      <LabelRow columns={row.columns}>
        {detail.status === "pending" ? (
          <output className="block pl-6 text-muted-foreground">Loading child sessions…</output>
        ) : (
          <span role="alert" className="flex items-center gap-2 pl-6 text-critical">
            Child sessions failed to load
            <Button
              size="xs"
              loading={detail.isFetching}
              onClick={() => {
                // A failed retry leaves this row in place.
                void detail.refetch();
              }}
            >
              Retry
            </Button>
          </span>
        )}
      </LabelRow>
    );
  }
  const { nodes } = rootTree(detail.data.data);
  const childRow = { ...row, parallel: parallelSessionNames(nodes) };
  const depths = new Map<string, number>([[sessionId, rootDepth]]);
  return nodes
    .filter((node) => node.session.id !== sessionId)
    .map((node) => {
      const parentDepth =
        node.tree_parent_session_id === null ? undefined : depths.get(node.tree_parent_session_id);
      const depth = (parentDepth ?? rootDepth) + 1;
      depths.set(node.session.id, depth);
      return (
        <SessionRow
          key={node.session.id}
          item={{ session: node.session, tree: node.tree }}
          row={childRow}
          depth={depth}
          childToggle={null}
        />
      );
    });
}

/**
 * A row that names no session, with `children` in the Session column and every other cell empty.
 * One cell per column keeps the row on the header's grid: a cell spanning every column would
 * count the columns a phone hides, and squeeze the Session column under the fixed layout.
 */
function LabelRow({
  columns,
  children,
}: {
  columns: ReadonlyArray<Column<SessionColumnKey>>;
  children: ReactNode;
}) {
  return (
    <TableRow>
      {columns.map((column) => (
        <ColumnCell key={column.key} columns={columns} column={column.key}>
          {column.key === "session" ? children : null}
        </ColumnCell>
      ))}
    </TableRow>
  );
}

interface IndentStyle extends CSSProperties {
  "--indent": string;
}

interface SessionRowProps {
  item: SessionListItemOutput;
  row: RowShared;
  /** How far below its list row it sits: 0 for a root. */
  depth: number;
  /** The control that shows its child sessions; null below the root. */
  childToggle: { isOpen: boolean; onToggle: () => void } | null;
}

/** A list row's state: the list's own `is_running` decides a session with no end. */
function rowState(session: SessionListItemOutput["session"]): SessionState {
  return sessionStateWithRunningFlag(session.status, { isRunning: session.is_running });
}

/** One group of the loaded rows: its key, what its row shows, and its rows in the server's order. */
interface RowGroup {
  readonly key: string;
  readonly label: ReactNode;
  readonly items: SessionListItemOutput[];
}

/**
 * The loaded `rows` grouped by `group`, groups in the order their first row comes in, so the
 * server's sort still orders them. A session groups under its most-used model.
 */
function groupRows(
  rows: readonly SessionListItemOutput[],
  group: Exclude<SessionGroup, "none">,
): RowGroup[] {
  const groups = new Map<string, RowGroup>();
  for (const item of rows) {
    const { session } = item;
    let key: string;
    let label: ReactNode;
    switch (group) {
      case "project":
        key = session.project ?? "";
        label = session.project === null ? NO_PROJECT_LABEL : projectName(session.project);
        break;
      case "harness":
        key = session.harness;
        label = isHarness(session.harness) ? (
          <>
            <HarnessLogo harness={session.harness} />
            {HARNESS_NAMES[session.harness]}
          </>
        ) : (
          session.harness
        );
        break;
      case "model": {
        const model = session.models[0];
        key = model ?? "";
        label = model === undefined ? "No calls" : modelName(model);
        break;
      }
      case "status": {
        const state = rowState(session);
        key = state.label;
        label = <SessionStatus state={state} />;
        break;
      }
      default: {
        const unknown: never = group;
        throw new Error(`cannot group sessions by ${String(unknown)}`);
      }
    }
    const found = groups.get(key);
    if (found === undefined) groups.set(key, { key, label, items: [item] });
    else found.items.push(item);
  }
  return [...groups.values()];
}

function SessionRow({ item, row, depth, childToggle }: SessionRowProps) {
  const { session, tree } = item;
  const { columns, nowMs } = row;
  const isRunOnly = hasOnlyRunTree(session, tree);
  const state = rowState(session);
  // Each level below its list row indents 24px.
  const indentStyle: IndentStyle = { "--indent": `${String(depth * 1.5)}rem` };
  const cell = (key: SessionColumnKey): ReactNode => {
    switch (key) {
      case "status":
        // A phone gives the title the room: the state shows as its mark, its word for screen readers.
        return <SessionStatus state={state} labelClassName="max-sm:sr-only" />;
      case "session":
        return (
          // The pull request chip drops its repository but keeps its number, and the title gives
          // way first; what follows the title takes at most two thirds of the cell, so the title
          // keeps the rest. The child count, the chip and "+N" never shrink; past that the row
          // clips, its replay badge first, and never leaves the cell. A short title takes only its
          // own width, its chips right after it.
          <div
            className="flex items-center gap-3 overflow-hidden ps-(--indent) max-sm:gap-2"
            style={indentStyle}
          >
            {/* The harness leads the title as its logo, its name for screen readers. */}
            {isHarness(session.harness) ? (
              <>
                <HarnessLogo harness={session.harness} />
                <span className="sr-only">{HARNESS_NAMES[session.harness]}</span>
              </>
            ) : (
              <span className="shrink-0 text-xs text-muted-foreground">{session.harness}</span>
            )}
            {/* A cut title shows whole in the shared tooltip (web/DESIGN.md "Hover cards"). */}
            <TruncatedText
              render={<Link to="/sessions/$sessionId" params={{ sessionId: session.id }} />}
              variant="row-link"
              className="shrink"
            >
              <SessionName isPrompt={session.first_prompt !== null}>
                {row.parallel.get(session.id) ?? sessionName(session)}
              </SessionName>
            </TruncatedText>
            <div className="flex max-w-2/3 shrink-0 items-center gap-3 overflow-hidden empty:hidden">
              {childToggle !== null && tree.child_session_count > 0 && (
                <ChildToggle rollup={tree} {...childToggle} />
              )}
              {/* A phone keeps the title in sight: the pull requests and badges show on the session. */}
              <span className="contents max-sm:hidden">
                <PullRequestLinks artifacts={session.artifacts} variant="row" />
                {session.is_background && <Badge>Background</Badge>}
                {session.replay !== null && (
                  <Badge>
                    {session.replay.state === "replaying" ? "Replaying" : "Replay pending"}
                  </Badge>
                )}
              </span>
            </div>
          </div>
        );
      case "span": {
        const { fromMs, toMs } = rowSpan(item, nowMs);
        const left = timeShare(fromMs, row.extent.startMs, row.extent.endMs);
        const spanStyle: SpanStyle = {
          "--x": `${String(left * 100)}%`,
          "--w": `${String((timeShare(toMs, row.extent.startMs, row.extent.endMs) - left) * 100)}%`,
        };
        return (
          // A plain bar, not a time track: the list carries no hover moment, so no cursor line
          // breaks between its rows.
          <span aria-hidden="true" className="relative block h-4">
            <QuarterGrid />
            <span className="absolute inset-x-0 top-1/2 h-px bg-line" />
            <span
              className={cn(
                "absolute top-1/2 left-(--x) h-2 w-(--w) min-w-0.75 -translate-y-1/2",
                session.status === "error" ? "bg-critical" : "bg-span-llm",
                state.level === "running" && "bg-running",
              )}
              style={spanStyle}
            />
          </span>
        );
      }
      case "model":
        return (
          <div className="flex max-w-40 min-w-0 items-center gap-1.5">
            {session.models.length === 0 ? NO_VALUE : <ModelList models={session.models} />}
          </div>
        );
      case "project":
        return (
          // Above the row's link, so the pointer reaches its tooltip of the full project.
          session.project === null ? (
            NO_VALUE
          ) : (
            <TruncatedText tip={session.project} className="relative z-1 max-w-32">
              <span aria-hidden="true">{projectName(session.project)}</span>
              <span className="sr-only">{session.project}</span>
            </TruncatedText>
          )
        );
      case "branch":
        return (
          <TruncatedText className="relative z-1 max-w-36 font-mono text-xs">
            {session.git_branch ?? NO_VALUE}
          </TruncatedText>
        );
      case "started":
        return (
          // The age reads at a glance; the day and time show on hover.
          <TruncatedText
            render={<time dateTime={session.start} />}
            tip={momentText(Date.parse(session.start), nowMs)}
            className="relative z-1"
          >
            {startedText(Date.parse(session.start), nowMs)}
          </TruncatedText>
        );
      case "duration":
        return treeDurationText(tree.duration_ms, {
          end: session.end,
          isRunning: state.level === "running",
          format: formatCompactDuration,
        });
      case "turns":
        return formatValue(session.turn_count, "count");
      case "tools":
        return isRunOnly ? NO_VALUE : formatValue(tree.tool_call_count, "count");
      case "tokens":
        return isRunOnly ? NO_VALUE : formatValue(tokenTotal(tree.tokens), "count");
      case "context":
        return <ContextPeak session={session} hasCost={columns.some((c) => c.key === "cost")} />;
      case "cost":
        if (isRunOnly) return NO_VALUE;
        return (
          <SpendAmount
            cost={tree.cost_estimated_nano_usd}
            unpricedLineCount={tree.unpriced_line_count}
            focusDetail={
              columns.some((c) => c.key === "context") && <PeakDetail session={session} />
            }
          />
        );
      case "errors":
        if (isRunOnly) return NO_VALUE;
        return (
          <span className={tree.error_count > 0 ? "text-critical" : "text-fg-3"}>
            {formatValue(tree.error_count, "count")}
          </span>
        );
      default: {
        const unknown: never = key;
        throw new Error(`cannot show the session column ${String(unknown)}`);
      }
    }
  };
  // A failed session is an attention row (web/DESIGN.md "Colour"); the one last opened stays
  // marked when the reader comes back to the list.
  return (
    <TableRow
      className="relative"
      isSelected={session.id === row.openedId}
      {...(session.status === "error" ? { level: "critical" as const } : {})}
      onClick={(event) => {
        // The child toggle and the pull request chips act in place; only the row's own link, or
        // a click on the row outside any control, opens the session.
        const { target, currentTarget } = event;
        if (!(target instanceof Element) || !currentTarget.contains(target)) return;
        const control = target.closest("a, button, input, select, textarea, label");
        if (control === null || control.matches(ROW_LINK_SELECTOR)) row.onOpen(session.id);
      }}
    >
      {columns.map((column) => (
        <ColumnCell
          key={column.key}
          columns={columns}
          column={column.key}
          {...(column.isNumeric ? { variant: "numeric" as const } : {})}
          {...(column.key === "span" ? { variant: "chart" as const } : {})}
          // Cost's background scales with the money it shows, so the costly sessions stand out.
          {...(column.key === "cost"
            ? { tint: magnitudeColor(row.tintOf(item), row.costMax) }
            : {})}
        >
          {cell(column.key)}
        </ColumnCell>
      ))}
    </TableRow>
  );
}

const exactCount = new Intl.NumberFormat();

type Session = SessionListItemOutput["session"];

function PeakDetail({ session }: { session: Session }) {
  const { context_peak_tokens: peak, context_window_tokens: windowTokens } = session;
  if (peak === null || windowTokens === null) return null;
  return (
    <>
      <CardRow name="Context peak">{exactCount.format(peak)}</CardRow>
      <CardRow name="Window">{exactCount.format(windowTokens)}</CardRow>
    </>
  );
}

/**
 * The root agent's largest context, as tokens and, where the window is known, its share of the
 * window: "189.6K 47%". A child's context is its own, so the tree's rollup has none.
 */
function ContextPeak({ session, hasCost }: { session: Session; hasCost: boolean }) {
  const row = useRowTooltip();
  const peak = session.context_peak_tokens;
  const windowTokens = session.context_window_tokens;
  if (peak === null) return NO_VALUE;
  const reading = (
    <>
      {formatValue(peak, "count")}
      {windowTokens !== null && windowTokens > 0 && (
        <span className="ml-1.5 inline-block w-7 text-muted-foreground">
          {Math.round((peak / windowTokens) * 100)}%
        </span>
      )}
    </>
  );
  return windowTokens === null ? (
    reading
  ) : (
    <InlineTip row={hasCost ? undefined : row} tip={<PeakDetail session={session} />}>
      <span className="relative z-1 cursor-default">{reading}</span>
    </InlineTip>
  );
}

function ChildToggle({
  rollup,
  isOpen,
  onToggle,
}: {
  rollup: TreeRollupOutput;
  isOpen: boolean;
  onToggle: () => void;
}) {
  const count = formatValue(rollup.child_session_count, "count");
  const noun = rollup.child_session_count === 1 ? "child session" : "child sessions";
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            aria-expanded={isOpen}
            aria-label={`${isOpen ? "Hide" : "Show"} ${count} ${noun}`}
            onClick={onToggle}
            className="relative z-1 inline-flex shrink-0 items-center gap-1 rounded-sm px-1 text-xs text-muted-foreground tabular-nums hover:bg-accent hover:text-foreground"
          />
        }
      >
        <BotIcon aria-hidden="true" className="size-3.5" />
        {count}
      </TooltipTrigger>
      <TooltipContent>
        {count} {noun}, rolled up into this row
      </TooltipContent>
    </Tooltip>
  );
}
