import type { ReactNode } from "react";
import { useDescribeSchema } from "@scry/api/endpoints/monitors/monitors";
import type { SqlTableOutput } from "@scry/api/model";
import { cn } from "cn";
import ChartLineIcon from "lucide-react/icons/chart-line";
import ChevronLeftIcon from "lucide-react/icons/chevron-left";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import CodeXmlIcon from "lucide-react/icons/code-xml";
import EllipsisVerticalIcon from "lucide-react/icons/ellipsis-vertical";
import ListIcon from "lucide-react/icons/list";
import PlayIcon from "lucide-react/icons/play";
import PlusIcon from "lucide-react/icons/plus";
import SearchIcon from "lucide-react/icons/search";
import { useState, useSyncExternalStore } from "react";
import { formatClockTime, formatDateTime, formatMonthDay } from "#/components/charts/format";
import { HOUR_MS, MINUTE_MS } from "#/lib/time-range";
import { browserTimeZone } from "#/lib/time-zone";
import { Button } from "#/components/ui/button";
import { PanelError } from "#/components/ui/panel-error";
import { Skeleton, SkeletonRows } from "#/components/ui/skeleton";
import { failedPanel } from "#/lib/refresh-failure";
import { WarningTip } from "#/components/ui/info-tip";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { TruncatedText } from "#/components/ui/truncated-text";
import { copyText } from "#/components/ui/copy-text";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { InputGroup, InputGroupAddon, InputGroupInput } from "#/components/ui/input-group";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { queryIdentity } from "./query-input";
import type { QueryDraft, RecentQuery } from "./query-input";
import { formatQueryTime } from "./query-time";

/** Re-reads the clock every 30 s, so a recent query's "2 min ago" keeps counting. */
function subscribeToClock(onTick: () => void): () => void {
  const timer = setInterval(onTick, 30_000);
  return () => {
    clearInterval(timer);
  };
}

/** The clock, whole seconds only, so every read within a second returns the same snapshot. */
function currentSecondMs(): number {
  return Math.floor(Date.now() / 1000) * 1000;
}

/** When a recent query ran, as the list reads it: "2 min ago", "Today, 21:58" or "Nov 2, 20:41". */
function ranAtText(ranAtMs: number, nowMs: number): string {
  const agoMs = nowMs - ranAtMs;
  if (agoMs < MINUTE_MS) return "Just now";
  if (agoMs < HOUR_MS) return `${String(Math.floor(agoMs / MINUTE_MS))} min ago`;
  const zone = browserTimeZone();
  return formatMonthDay(ranAtMs, zone) === formatMonthDay(nowMs, zone)
    ? `Today, ${formatClockTime(ranAtMs)}`
    : formatDateTime(ranAtMs, zone);
}

interface QueryLibraryProps {
  history: readonly RecentQuery[];
  onChoose: (query: QueryDraft) => void;
  onRun: (query: QueryDraft) => void;
  onRemove: (query: QueryDraft) => void;
  onInsert: (column: string, table: string) => void;
  /** Why the recent queries can't be read or saved in this browser; null while they can. */
  historyWarning: string | null;
}

/** An identifier quoted for SQL, including any embedded backtick. */
export function quotedIdentifier(name: string): string {
  return `\`${name.replaceAll("`", "``")}\``;
}

/** Records views, selected columns and quick queries, and browser-local query history. */
export function QueryLibrary({
  history,
  onChoose,
  onRun,
  onRemove,
  onInsert,
  historyWarning,
}: QueryLibraryProps) {
  const schema = useDescribeSchema();
  const [selected, setSelected] = useState<string | null>(null);
  const [search, setSearch] = useState("");
  const [pane, setPane] = useState<"views" | "view" | "recent">("views");
  const nowMs = useSyncExternalStore(subscribeToClock, currentSecondMs);
  switch (schema.status) {
    case "pending":
      return (
        <output className="contents">
          <span className="sr-only">Loading records views</span>
          <LibrarySkeleton />
        </output>
      );
    case "error":
      return <PanelError {...failedPanel(schema)} />;
    case "success":
      break;
  }
  const tables = schema.data.data.tables.filter((table) => table.engine === "View");
  const searchText = search.trim().toLocaleLowerCase();
  const matching = tables.filter((table) =>
    [
      table.name,
      table.comment,
      ...table.columns.flatMap((column) => [column.name, column.comment]),
    ].some((text) => text !== undefined && text.toLocaleLowerCase().includes(searchText)),
  );
  const chosen = tables.find((table) => table.name === selected) ?? tables[0];
  const back = (
    <Button
      variant="ghost"
      size="icon-sm"
      className="min-[1101px]:hidden"
      aria-label="Back to views"
      onClick={() => setPane("views")}
    >
      <ChevronLeftIcon aria-hidden="true" />
    </Button>
  );
  return (
    <div className="grid min-h-0 flex-1 divide-line min-[641px]:grid-cols-query-library-mid min-[641px]:divide-x min-[1101px]:grid-cols-query-library min-[1680px]:grid-cols-query-library-wide">
      <section
        aria-label="Records views"
        className={cn("flex min-h-0 min-w-0 flex-col", pane !== "views" && "max-sm:hidden")}
      >
        {/* The search sits in the pane's title row; its placeholder holds the count. */}
        <div className="section-head">
          <h2 className="section-title">Views</h2>
          <InputGroup className="min-w-0 flex-1">
            <InputGroupAddon>
              <SearchIcon aria-hidden="true" />
            </InputGroupAddon>
            <InputGroupInput
              aria-label="Find a view or column"
              placeholder={`Find in ${tables.length} views`}
              value={search}
              onChange={(event) => setSearch(event.target.value)}
            />
          </InputGroup>
        </div>
        {/* Wide, the list runs in two columns, in order across each pair of rows. */}
        <div className="min-h-0 overflow-auto pb-2 min-[1680px]:grid min-[1680px]:grid-cols-2 min-[1680px]:content-start">
          <button
            type="button"
            className="flex w-full items-center gap-2 py-1.5 pr-3 pl-5 text-left hover:bg-accent min-[1101px]:hidden"
            onClick={() => setPane("recent")}
          >
            <span className="min-w-0 flex-1">
              <span className="block text-xs/5 font-medium">Recent queries</span>
              <span className="block text-xs text-muted-foreground">
                The last 50 you ran, in this browser
              </span>
            </span>
            <ChevronRightIcon aria-hidden="true" className="size-3.5 text-fg-3" />
          </button>
          {matching.length === 0 && (
            <p className="col-span-full px-5 py-2 text-xs text-muted-foreground">
              {tables.length === 0
                ? "No records views are available."
                : "No view or column matches this search."}
            </p>
          )}
          {matching.map((table) => (
            <button
              key={table.name}
              type="button"
              aria-pressed={chosen?.name === table.name}
              onClick={() => {
                setSelected(table.name);
                setPane("view");
              }}
              className="group/view flex w-full items-center gap-2 py-1.5 pr-3 pl-5 text-left hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring aria-pressed:bg-active aria-pressed:hover:bg-active min-[1680px]:self-start"
            >
              <span className="min-w-0 flex-1">
                <span className="block truncate font-mono text-xs/5 font-medium">{table.name}</span>
                {/* Two lines at most, so eleven views fit a screen; the view's pane has it whole. */}
                <span className="line-clamp-2 text-xs text-muted-foreground">{table.comment}</span>
              </span>
              <ChevronRightIcon
                aria-hidden="true"
                className="size-3.5 text-fg-3 group-aria-pressed/view:text-fg-1"
              />
            </button>
          ))}
        </div>
      </section>
      <section
        aria-label="View details"
        className={cn(
          "flex min-h-0 min-w-0 flex-col",
          pane !== "view" && "max-sm:hidden",
          pane === "recent" && "min-[641px]:max-[1100px]:hidden",
        )}
      >
        <div className="section-head gap-2">
          {back}
          <h2 className="truncate font-mono section-title">{chosen?.name ?? "View details"}</h2>
          {chosen !== undefined && (
            <span className="ml-auto shrink-0 text-xs text-muted-foreground">
              {chosen.columns.length} columns
            </span>
          )}
        </div>
        {chosen !== undefined && (
          <ViewDetails
            table={chosen}
            onRun={(sql) => onRun({ sql, parameters: [] })}
            onInsert={(column) => onInsert(column, chosen.name)}
          />
        )}
      </section>
      <section
        aria-label="Recent queries"
        className={cn("flex min-h-0 min-w-0 flex-col", pane !== "recent" && "max-[1100px]:hidden")}
      >
        <div className="section-head gap-2">
          {back}
          <h2 className="section-title">Recent queries</h2>
          {historyWarning !== null && <WarningTip message={historyWarning} />}
          <span className="ml-auto text-xs text-muted-foreground">
            {history.length} of the last 50
          </span>
        </div>
        <div className="min-h-0 overflow-auto pb-2">
          {history.length === 0 && (
            <p className="px-5 py-2 text-xs text-muted-foreground">
              Queries you run appear here, in this browser.
            </p>
          )}
          {history.map((query) => (
            <div
              key={queryIdentity(query)}
              className="relative pt-2 pr-2 pb-2.5 pl-5 hover:bg-accent"
            >
              <div className="flex min-h-6 items-center gap-2 text-xs text-fg-1">
                <CodeXmlIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />
                <Tooltip>
                  <TooltipTrigger render={<time dateTime={query.ranAt} />}>
                    {ranAtText(Date.parse(query.ranAt), nowMs)}
                  </TooltipTrigger>
                  <TooltipContent>{formatQueryTime(Date.parse(query.ranAt))}</TooltipContent>
                </Tooltip>
                <DropdownMenu>
                  <DropdownMenuTrigger
                    className="ml-auto"
                    render={
                      <Button
                        variant="ghost"
                        size="icon-sm"
                        aria-label={`Actions for ${query.sql}`}
                      />
                    }
                  >
                    <EllipsisVerticalIcon aria-hidden="true" />
                  </DropdownMenuTrigger>
                  <DropdownMenuContent align="end">
                    <DropdownMenuItem onClick={() => onChoose(query)}>Open</DropdownMenuItem>
                    <DropdownMenuItem onClick={() => onRun(query)}>Run</DropdownMenuItem>
                    <DropdownMenuItem
                      onClick={() => {
                        // copyText reports a denied write in a toast.
                        void copyText(query.sql, "SQL");
                      }}
                    >
                      Copy SQL
                    </DropdownMenuItem>
                    <DropdownMenuItem onClick={() => onRemove(query)}>Remove</DropdownMenuItem>
                  </DropdownMenuContent>
                </DropdownMenu>
              </div>
              <button
                type="button"
                onClick={() => onChoose(query)}
                className="mt-0.5 block w-full pl-5.5 text-left focus-visible:outline-2 focus-visible:outline-ring"
              >
                <span className="line-clamp-5 font-mono text-xs/4.5 wrap-break-word whitespace-pre-wrap text-fg-1">
                  {query.sql}
                </span>
                {query.parameters.length > 0 && (
                  <span className="block text-xs break-all text-muted-foreground">
                    {query.parameters
                      .map(({ name, type, value }) => `${name}:${type} = ${JSON.stringify(value)}`)
                      .join(", ")}
                  </span>
                )}
              </button>
            </div>
          ))}
          {/* The empty line already says where they're kept. */}
          {history.length > 0 && (
            <p className="px-5 py-2.5 text-xs text-muted-foreground">Kept in this browser only.</p>
          )}
        </div>
      </section>
    </div>
  );
}

/** The three panes while the views load: each pane's title row, then rows where its list goes. */
function LibrarySkeleton() {
  return (
    <div
      aria-hidden="true"
      className="grid min-h-0 flex-1 divide-line min-[641px]:grid-cols-query-library-mid min-[641px]:divide-x min-[1101px]:grid-cols-query-library min-[1680px]:grid-cols-query-library-wide"
    >
      {/* Each pane hides where the loaded one does: details on a phone, recent below 1101px. */}
      {["", "max-sm:hidden", "max-[1100px]:hidden"].map((hidden) => (
        <div key={hidden} className={cn("flex min-w-0 flex-col", hidden)}>
          <div className="section-head">
            <Skeleton className="h-3 w-24" />
          </div>
          <SkeletonRows rows={6} />
        </div>
      ))}
    </div>
  );
}

function ViewDetails({
  table,
  onRun,
  onInsert,
}: {
  table: SqlTableOutput;
  onRun: (sql: string) => void;
  onInsert: (column: string) => void;
}) {
  const identifier = quotedIdentifier(table.name);
  const time = table.columns.find((column) =>
    /^(?:Nullable\()?Date(?:Time(?:64)?(?:\([^)]*\))?)?\)?$/u.test(column.type),
  );
  const timeIdentifier = time === undefined ? null : quotedIdentifier(time.name);
  return (
    <div className="min-h-0 overflow-auto pb-2">
      <p className="px-5 pt-3 pb-1 text-sm text-fg-1">{table.comment}</p>
      <h3 className="px-5 pt-2.5 pb-1 text-xs text-muted-foreground">Quick queries</h3>
      <button
        type="button"
        className="flex w-full items-center gap-2 px-5 py-1.5 text-left text-sm hover:bg-accent"
        onClick={() =>
          onRun(
            `SELECT * FROM ${identifier}${timeIdentifier === null ? "" : ` ORDER BY ${timeIdentifier} DESC`} LIMIT 100`,
          )
        }
      >
        <ListIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />
        <span>
          Latest 100 rows
          {time !== undefined && (
            <small className="ml-1 text-xs text-muted-foreground">newest {time.name} first</small>
          )}
        </span>
        <PlayIcon aria-hidden="true" className="ml-auto size-3.5 text-muted-foreground" />
      </button>
      {timeIdentifier !== null && (
        <button
          type="button"
          className="flex w-full items-center gap-2 px-5 py-1.5 text-left text-sm hover:bg-accent"
          onClick={() =>
            onRun(
              `SELECT toStartOfHour(${timeIdentifier}) AS time, count() AS rows FROM ${identifier} GROUP BY time ORDER BY time`,
            )
          }
        >
          <ChartLineIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />
          <span>
            Rows over time
            <small className="ml-1 text-xs text-muted-foreground">per hour, by {time?.name}</small>
          </span>
          <PlayIcon aria-hidden="true" className="ml-auto size-3.5 text-muted-foreground" />
        </button>
      )}
      <h3 className="px-5 pt-2.5 pb-1 text-xs text-muted-foreground">Columns</h3>
      <Table variant="ruled" density="tight">
        <TableHeader>
          <TableRow>
            <TableHead>
              <span className="sr-only">Type</span>
            </TableHead>
            <TableHead>Column</TableHead>
            <TableHead isFill>Description</TableHead>
            <TableHead>
              <span className="sr-only">Insert</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {table.columns.map((column) => (
            <TableRow key={column.name} size="xs" className="group">
              {/* oxlint-disable-next-line jsx-a11y/control-has-associated-label -- the cell's text is the type mark, set through the trigger's render prop */}
              <TableCell>
                <Tooltip>
                  <TooltipTrigger
                    render={
                      <span className="grid h-4.5 w-5 place-items-center rounded-sm font-mono text-3xs font-medium text-muted-foreground ring-1 ring-line ring-inset" />
                    }
                  >
                    {columnTypeMark(column.type)}
                  </TooltipTrigger>
                  <TooltipContent>
                    <span className="font-mono">{column.type}</span>
                  </TooltipContent>
                </Tooltip>
              </TableCell>
              <TableCell>
                <TruncatedText className="max-w-56 font-mono">{column.name}</TruncatedText>
              </TableCell>
              <TableCell className="max-w-0">
                <TruncatedText className="text-muted-foreground">
                  {column.comment === undefined ? null : withCode(column.comment)}
                  <span className="sr-only"> {column.type}</span>
                </TruncatedText>
              </TableCell>
              <TableCell>
                {/* Shown on the row's hover or the button's focus, and always where nothing hovers. */}
                <span className="flex opacity-0 group-hover:opacity-100 focus-within:opacity-100 pointer-coarse:opacity-100">
                  <Tooltip>
                    <TooltipTrigger
                      render={
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          className="-mr-1.25"
                          aria-label={`Insert ${column.name} at the cursor`}
                          onClick={() => onInsert(column.name)}
                        />
                      }
                    >
                      <PlusIcon aria-hidden="true" />
                    </TooltipTrigger>
                    <TooltipContent>Insert {column.name} at the cursor</TooltipContent>
                  </Tooltip>
                </span>
              </TableCell>
            </TableRow>
          ))}
        </TableBody>
      </Table>
    </div>
  );
}

/** One letter for a ClickHouse type's family, read through `Nullable` and `LowCardinality`: S, N, T, B, M or []. */
function columnTypeMark(type: string): string {
  const inner = type.replace(/^(?:(?:Nullable|LowCardinality)\()+/u, "");
  if (inner.startsWith("Array")) return "[]";
  if (inner.startsWith("Map")) return "M";
  if (inner.startsWith("Date")) return "T";
  if (inner.startsWith("Bool")) return "B";
  return /^(?:U?Int|Float|Decimal)/u.test(inner) ? "N" : "S";
}

/** A schema comment with its `backticked` names set in the mono face, not shown as raw backticks. */
function withCode(comment: string): ReactNode {
  return comment.split("`").map((part, index) =>
    index % 2 === 1 ? (
      // oxlint-disable-next-line react/no-array-index-key -- the split parts are positional and may repeat
      <code key={index} className="font-mono text-fg-1">
        {part}
      </code>
    ) : (
      part
    ),
  );
}
