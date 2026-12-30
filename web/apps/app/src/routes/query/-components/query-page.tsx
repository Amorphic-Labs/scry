import { useRunQuery } from "@scry/api/endpoints/monitors/monitors";
import { CardDivider, CardRow, CardTitle } from "#/components/ui/hover-card";
import { WarningTip } from "#/components/ui/info-tip";
import { copyText } from "#/components/ui/copy-text";
import { toast } from "#/components/ui/toast";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import type {
  RunQueryQueryResult,
  RunQueryQueryError,
} from "@scry/api/endpoints/monitors/monitors";
import type { QueryRequest, QueryResultOutput } from "@scry/api/model";
import { getRouteApi, useRouter } from "@tanstack/react-router";
import { useQueryClient } from "@tanstack/react-query";
import type { UseQueryResult } from "@tanstack/react-query";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { ReactNode } from "react";
import { flushSync } from "react-dom";
import { z } from "zod";
import { cn } from "cn";
import CircleXIcon from "lucide-react/icons/circle-x";
import Maximize2Icon from "lucide-react/icons/maximize-2";
import Minimize2Icon from "lucide-react/icons/minimize-2";
import { formatBytes, formatCount } from "#/components/charts/format";
import { HeaderActions } from "#/components/shell/header-slots";
import { SqlEditor } from "#/components/sql-editor/sql-editor";
import type { SqlEditorHandle } from "#/components/sql-editor/sql-editor";
import { Button } from "#/components/ui/button";
import { SkeletonRows } from "#/components/ui/skeleton";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "#/components/ui/tabs";
import { Problem } from "@scry/api/model";
import { problemText } from "#/lib/problem";
import { readStored, writeStored } from "#/lib/stored";
import { rangeSearchValue, rangeSpan, searchRange } from "#/lib/time-range";
import { browserTimeZone, useMetricTimeZone } from "#/lib/time-zone";
import { QueryLibrary, quotedIdentifier } from "./query-library";
import { QueryToolbar } from "./query-toolbar";
import { resultCsv } from "./query-result";
import { QueryResults } from "./query-results";
import { ResultColumnsMenu } from "./result-columns-menu";
import { ResultViewToggle } from "./result-view-toggle";
import { ResetSlot, ResetSlotProvider } from "#/components/ui/reset-view";
import type { ResultView } from "./result-view-toggle";
import { queryDraft, queryIdentity, recentQueries, recentQuery } from "./query-input";
import type { QueryDraft, RecentQuery } from "./query-input";
import { formatQueryTime } from "./query-time";

const route = getRouteApi("/query/");
const HISTORY_KEY = "scry.query.history";
const historySchema = z.array(recentQuery).max(50);
const DEFAULT_SQL = "SELECT * FROM llm_calls LIMIT 100";

interface SuccessfulQuery {
  request: QueryRequest;
  answer: QueryResultOutput;
  receivedAt: string;
}

// The history list's snapshot reads storage itself, not through lib/stored: a subscribed snapshot
// must stay the same string between changes, and the page tells a blocked or invalid history apart
// from none, which readStored folds into one fallback.
function historyText(): string {
  try {
    return globalThis.localStorage.getItem(HISTORY_KEY) ?? "[]";
  } catch {
    return "unavailable";
  }
}

function subscribeHistory(onChange: () => void): () => void {
  globalThis.addEventListener("storage", onChange);
  globalThis.addEventListener("query-history", onChange);
  return () => {
    globalThis.removeEventListener("storage", onChange);
    globalThis.removeEventListener("query-history", onChange);
  };
}

function storedHistory(text: string): RecentQuery[] | null {
  try {
    const parsed = historySchema.safeParse(JSON.parse(text));
    return parsed.success ? parsed.data : null;
  } catch {
    return null;
  }
}

function queryRequest(
  query: QueryDraft,
  range: ReturnType<typeof searchRange>,
  nowMs: number,
): QueryRequest {
  // The range URL records seconds, so the run and its absolute link share exact bounds.
  const span = rangeSpan(range, nowMs - (nowMs % 1000));
  return {
    query: { source: "sql", ...query },
    range_start: new Date(span.startMs).toISOString(),
    range_end: new Date(span.startMs + span.durationMs).toISOString(),
  };
}

interface QueryPageProps {
  initialQuery: QueryDraft | null;
  nowMs: number;
}

function useQueryExecution(
  request: QueryRequest | null,
  refetch: UseQueryResult<RunQueryQueryResult, RunQueryQueryError>["refetch"],
  onSuccess: (success: SuccessfulQuery) => void,
): string | null {
  const [storageMessage, setStorageMessage] = useState<string | null>(null);
  useEffect(() => {
    if (request === null || request.query.source !== "sql") return undefined;
    const executedRequest = request;
    const query = { sql: request.query.sql, parameters: request.query.parameters };
    async function execute() {
      const startedAt = Date.now();
      const response = await refetch();
      if (isActive && response.status === "success" && response.dataUpdatedAt >= startedAt) {
        onSuccess({
          request: executedRequest,
          answer: response.data.data,
          receivedAt: new Date(response.dataUpdatedAt).toISOString(),
        });
      }
      const run = {
        ...query,
        ranAt: new Date(startedAt).toISOString(),
      };
      const next = recentQueries(readStored(HISTORY_KEY, historySchema, []), run);
      if (writeStored(HISTORY_KEY, next)) globalThis.dispatchEvent(new Event("query-history"));
      else setStorageMessage("Recent queries could not be saved in this browser.");
    }
    let isActive = true;
    // StrictMode replays setup/cleanup before microtasks; only the surviving setup dispatches.
    queueMicrotask(() => {
      // Query captures read failures in the editor and Results; storage failures become a message.
      if (isActive) void execute();
    });
    return () => {
      isActive = false;
    };
  }, [request, refetch, onSuccess]);
  return storageMessage;
}

/** The grid's hidden result columns, by index, and the answer they were picked on. */
interface ColumnView {
  readonly answer: QueryResultOutput | null;
  readonly hidden: ReadonlySet<number>;
}

const NO_COLUMN_VIEW: ColumnView = { answer: null, hidden: new Set() };

/** The columns hidden on `answer`: none on any answer but the one they were picked on. */
function hiddenColumnsOn(columnView: ColumnView, answer: QueryResultOutput): ReadonlySet<number> {
  return columnView.answer === answer ? columnView.hidden : NO_COLUMN_VIEW.hidden;
}

/** A single explicit SELECT, with a Library and the unchanged answer of its last run. */
export function QueryPage({ initialQuery, nowMs }: QueryPageProps) {
  const search = route.useSearch();
  const navigate = route.useNavigate();
  const router = useRouter();
  const queryClient = useQueryClient();
  const editorRef = useRef<SqlEditorHandle>(null);
  const [isMaximized, setIsMaximized] = useState(false);
  const [cancelledRequest, setCancelledRequest] = useState<QueryRequest | null>(null);
  const range = searchRange(search);
  const timeZone = useMetricTimeZone();
  // Until the install's zones load, the browser's own, which the install usually lists.
  const resultTimeZone = timeZone ?? browserTimeZone();
  const [draft, setDraft] = useState<QueryDraft>(
    initialQuery ?? { sql: DEFAULT_SQL, parameters: [] },
  );
  const { sql, parameters } = draft;
  const parsedDraft = queryDraft.safeParse(draft);
  const draftError = parsedDraft.success
    ? null
    : (parsedDraft.error.issues[0]?.message ?? "Invalid query bindings.");
  const [request, setRequest] = useState<QueryRequest | null>(() =>
    initialQuery === null ? null : queryRequest(initialQuery, range, nowMs),
  );
  const history = storedHistory(useSyncExternalStore(subscribeHistory, historyText, () => "[]"));
  const [tab, setTab] = useState<string>(initialQuery === null ? "library" : "results");
  const [resultView, setResultView] = useState<ResultView>("table");
  // The grid's hidden columns, which hold only for the answer they were picked on.
  const [columnView, setColumnView] = useState<ColumnView>(NO_COLUMN_VIEW);
  // Bumped by the grid's Reset view, which remounts it at its default sort.
  const [gridKey, setGridKey] = useState(0);
  // A link or Back that changes the URL's query replaces the draft and run; the view stays.
  const identity = initialQuery === null ? "" : queryIdentity(initialQuery);
  const [shownIdentity, setShownIdentity] = useState(identity);
  if (shownIdentity !== identity) {
    setShownIdentity(identity);
    setDraft(initialQuery ?? { sql: DEFAULT_SQL, parameters: [] });
    setRequest(initialQuery === null ? null : queryRequest(initialQuery, range, nowMs));
    setTab(initialQuery === null ? "library" : "results");
  }
  const [resetSlot, setResetSlot] = useState<HTMLElement | null>(null);
  // Only an explicit run or SQL-link entry may execute this observer, never shell invalidation.
  const result = useRunQuery(request ?? queryRequest({ sql: "", parameters: [] }, range, nowMs), {
    query: { enabled: false, staleTime: "static", retry: false },
  });
  // The last run that worked, kept in the page, which a run no longer remounts.
  const [lastSuccess, setLastSuccess] = useState<SuccessfulQuery | null>(null);
  const storageMessage = useQueryExecution(request, result.refetch, setLastSuccess);
  const isCancelled = request !== null && request === cancelledRequest;

  function runDraft(next: QueryDraft) {
    const parsed = queryDraft.safeParse(next);
    if (next.sql.trim() === "" || !parsed.success || result.isFetching) return;
    if (initialQuery === null || queryIdentity(initialQuery) !== queryIdentity(parsed.data)) {
      // Event-handler failures do not reach a route boundary, so show navigation failures here.
      void navigate({
        search: (previous) => ({ ...previous, ...parsed.data }),
        replace: true,
      }).catch(() => {
        toast.add({ title: "The browser could not open the query. Run it again.", type: "error" });
      });
      return;
    }
    setRequest(queryRequest(parsed.data, range, Date.now()));
    setTab("results");
  }
  function handleRun() {
    runDraft(draft);
  }

  let answer: QueryResultOutput | null = null;
  let failure: string | null = null;
  let content: ReactNode;
  switch (result.status) {
    case "pending":
      // The grid's header and rows, so the answer lands where they stand.
      content = (
        <output className="block">
          <span className="sr-only">Running query</span>
          <div aria-hidden="true" className="head-rule h-8" />
          <SkeletonRows rows={10} />
        </output>
      );
      break;
    case "error":
      failure = refusal(result.error.info);
      content = (
        // The error row, then the database's own words in full: they are how the SQL gets fixed.
        <div role="alert" className="bg-critical-tint">
          <div className="flex min-h-11 items-center gap-2 px-5 py-2 text-sm">
            <CircleXIcon aria-hidden="true" className="size-3.5 shrink-0 text-critical" />
            <p className="min-w-0 flex-1 font-medium">Query failed</p>
            <Button
              onClick={() => {
                // copyText reports a denied write in a toast.
                void copyText(failure ?? "Query failed", "Error");
              }}
            >
              Copy error
            </Button>
          </div>
          <p className="px-5 pb-3 font-mono text-xs/5 wrap-break-word whitespace-pre-wrap text-fg-1">
            {failure}
          </p>
        </div>
      );
      break;
    case "success":
      answer = result.data.data;
      // A new answer opens on its table's first page.
      content = (
        <QueryResults
          key={`${String(result.dataUpdatedAt)}:${String(gridKey)}`}
          answer={answer}
          view={resultView}
          timeZone={resultTimeZone}
          hiddenColumns={hiddenColumnsOn(columnView, answer)}
          onResetView={() => {
            setColumnView(NO_COLUMN_VIEW);
            setGridKey((previous) => previous + 1);
          }}
        />
      );
      break;
    default: {
      const unknown: never = result;
      throw new Error(`unknown query read ${JSON.stringify(unknown)}`);
    }
  }
  if (isCancelled || result.isFetching) answer = null;
  const lastGood = result.status === "error" ? lastSuccess : null;
  // The answer the results tab shows: this run's, or under a failure the last that worked.
  const shownAnswer = answer ?? lastGood?.answer ?? null;
  const removeRecent = (query: QueryDraft) => {
    const next = readStored(HISTORY_KEY, historySchema, []).filter(
      (entry) => queryIdentity(entry) !== queryIdentity(query),
    );
    if (writeStored(HISTORY_KEY, next)) globalThis.dispatchEvent(new Event("query-history"));
    else toast.add({ title: "Recent queries could not be saved in this browser.", type: "error" });
  };
  const handleCopyLink = ({ range: linkRange }: { range: "current" | "absolute" }) => {
    if (request === null && !parsedDraft.success) return;
    const copied = request?.query.source === "sql" ? request.query : draft;
    const copiedRange =
      linkRange === "absolute" && request !== null
        ? rangeSearchValue({
            kind: "absolute",
            startMs: Date.parse(request.range_start),
            durationMs: Date.parse(request.range_end) - Date.parse(request.range_start),
          })
        : rangeSearchValue(range);
    const location = router.buildLocation({
      from: "/query/",
      to: "/query",
      search: (previous) => ({
        ...previous,
        sql: copied.sql,
        parameters: copied.parameters,
        range: copiedRange,
      }),
    });
    const url = new URL(location.href, globalThis.location.href);
    // copyText reports a denied write in a toast.
    void copyText(url.href, "Link");
  };
  return (
    <main className="flex min-w-0 flex-col section-gap page-grid">
      <h1 className="sr-only">Query</h1>
      {/* A card as the shared Panel draws one, filling the window under the header bar less the
          page's closing rule, so the page itself never scrolls. */}
      <div className="flex min-w-0 flex-col overflow-hidden bg-card sm:h-page-fill-ruled sm:min-h-150">
        <HeaderActions>
          <QueryToolbar
            isRunning={result.isFetching}
            canRun={sql.trim() !== "" && draftError === null}
            canMonitor={draftError === null && parameters.length === 0 && sql.trim() !== ""}
            canCopy={request !== null || draftError === null}
            hasRequest={request !== null}
            sql={sql}
            rangeSeconds={
              range.kind === "relative" ? Math.round(range.durationMs / 1000) : undefined
            }
            answer={answer}
            onRun={handleRun}
            onCancel={() => {
              setCancelledRequest(request);
              // Query cancellation restores query state and resolves without throwing.
              void queryClient.cancelQueries({ queryKey: result.queryKey, exact: true });
            }}
            onClear={() => setDraft((previous) => ({ ...previous, sql: "" }))}
            onCopyLink={(linkRange) => handleCopyLink({ range: linkRange })}
            onExport={(format) => {
              if (answer !== null) download(answer, format);
            }}
          />
        </HeaderActions>
        <div hidden={isMaximized} className="[&_.cm-scroller]:overflow-auto">
          <SqlEditor
            editorRef={editorRef}
            value={sql}
            onChange={(nextSql) => setDraft((previous) => ({ ...previous, sql: nextSql }))}
            onRun={handleRun}
            isReadOnly={false}
            label="Query SQL"
            error={draftError ?? failure}
          />
        </div>
        <Tabs
          className="min-h-0 flex-1"
          spacing="flush"
          value={tab}
          onValueChange={(value) => setTab(String(value))}
        >
          <div className="section-head flex-wrap justify-between pl-0">
            <TabsList className="mx-3">
              <TabsTrigger value="library">Library</TabsTrigger>
              <TabsTrigger value="results">Results</TabsTrigger>
            </TabsList>
            {/* Kept in place, invisible, on the Library tab, so switching tabs moves nothing. */}
            {shownAnswer !== null && (
              <span className={cn("flex items-center gap-2", tab !== "results" && "invisible")}>
                <ResultViewToggle answer={shownAnswer} view={resultView} onChange={setResultView} />
                {answer !== null && resultView === "table" && (
                  <ResultColumnsMenu
                    answer={answer}
                    hidden={hiddenColumnsOn(columnView, answer)}
                    onChange={(hidden) => setColumnView({ answer, hidden })}
                  />
                )}
              </span>
            )}
            {answer !== null && <QueryStatistics answer={answer} />}
            {/* The grid's Reset view lands here. */}
            <ResetSlot ref={setResetSlot} />
            {/* A phone has no room to give, so the pane keeps the page's flow. */}
            <span className="max-sm:hidden">
              <Tooltip>
                <TooltipTrigger
                  render={
                    <Button
                      variant="ghost"
                      size="icon"
                      // The glyph, not the hover box, ends on the 20px edge.
                      className="-mr-1.5"
                      aria-label={isMaximized ? "Restore editor" : "Maximize pane"}
                      onClick={() => setIsMaximized((previous) => !previous)}
                    />
                  }
                >
                  {isMaximized ? (
                    <Minimize2Icon aria-hidden="true" />
                  ) : (
                    <Maximize2Icon aria-hidden="true" />
                  )}
                </TooltipTrigger>
                <TooltipContent>{isMaximized ? "Restore editor" : "Maximize pane"}</TooltipContent>
              </Tooltip>
            </span>
          </div>
          <TabsContent
            value="library"
            frame="focus"
            className="min-h-0 flex-1 data-ending-style:hidden"
          >
            <div className="flex h-full min-h-0 flex-col">
              <QueryLibrary
                history={history ?? []}
                onChoose={setDraft}
                onRun={runDraft}
                onRemove={removeRecent}
                historyWarning={
                  storageMessage ??
                  (history === null
                    ? "Recent queries could not be read. New runs will replace invalid history."
                    : null)
                }
                onInsert={(column, table) => {
                  // The editor shows before it takes the focus: a hidden one can't hold it.
                  flushSync(() => setIsMaximized(false));
                  editorRef.current?.insert(
                    sql.trim() === ""
                      ? `SELECT ${quotedIdentifier(column)}\nFROM ${quotedIdentifier(table)}`
                      : quotedIdentifier(column),
                  );
                }}
              />
            </div>
          </TabsContent>
          {/* The grid scrolls in its own box, so its header stays in view. */}
          <ResetSlotProvider slot={resetSlot}>
            {/* A leaving panel stays a frame beside the new one, which would move it; it hides at once. */}
            <TabsContent
              value="results"
              frame="focus"
              className="flex min-h-0 min-w-0 flex-1 flex-col data-ending-style:hidden"
            >
              <div className="flex min-h-0 flex-1 flex-col">
                {request === null && (
                  <p className="px-5 py-4 text-sm text-muted-foreground">
                    Run a SELECT to see its rows.
                  </p>
                )}
                {isCancelled ? (
                  <output className="block px-5 py-4 text-sm text-muted-foreground">
                    Browser request cancelled.
                  </output>
                ) : (
                  request !== null && content
                )}
                {lastGood !== null && (
                  <>
                    {/* The query and range it answered show in a card on hover. */}
                    <Tooltip>
                      <TooltipTrigger
                        render={
                          <p className="self-start px-5 pt-3 text-xs text-muted-foreground" />
                        }
                      >
                        The last result that worked, from{" "}
                        <time dateTime={lastGood.receivedAt}>
                          {formatQueryTime(Date.parse(lastGood.receivedAt))}
                        </time>
                        .
                      </TooltipTrigger>
                      <TooltipContent>
                        <CardTitle>The query it answered</CardTitle>
                        <p className="line-clamp-6 font-mono wrap-break-word whitespace-pre-wrap">
                          {lastGood.request.query.source === "sql"
                            ? lastGood.request.query.sql
                            : "Metric query"}
                        </p>
                        <CardDivider>
                          <CardRow name="From">{lastGood.request.range_start}</CardRow>
                          <CardRow name="To">{lastGood.request.range_end}</CardRow>
                        </CardDivider>
                      </TooltipContent>
                    </Tooltip>
                    <div
                      className="pointer-events-none flex min-h-0 flex-1 flex-col opacity-50"
                      aria-label="Previous successful result"
                    >
                      <QueryResults
                        answer={lastGood.answer}
                        view={resultView}
                        timeZone={resultTimeZone}
                        hiddenColumns={NO_COLUMN_VIEW.hidden}
                      />
                    </div>
                  </>
                )}
                {request !== null && (
                  <p className="border-t border-line px-5 py-2.5 text-xs text-muted-foreground">
                    <time dateTime={request.range_start}>
                      {formatQueryTime(Date.parse(request.range_start), resultTimeZone)}
                    </time>{" "}
                    to{" "}
                    <time dateTime={request.range_end}>
                      {formatQueryTime(Date.parse(request.range_end), resultTimeZone)}
                    </time>
                    , times in {resultTimeZone}.
                    {request.query.source === "sql" &&
                    queryIdentity(draft) !== queryIdentity(request.query) ? (
                      <span className="ml-0.5 inline-flex align-middle">
                        <WarningTip message="The query changed since this run, so these rows answer the SQL as it was. Run it again to answer the SQL as it is." />
                      </span>
                    ) : null}
                  </p>
                )}
              </div>
            </TabsContent>
          </ResetSlotProvider>
        </Tabs>
      </div>
    </main>
  );
}

function refusal(info: unknown): string {
  const parsed = Problem.safeParse(info);
  return (
    (parsed.success ? parsed.data.errors?.[0]?.message : null) ??
    problemText(info) ??
    "The scry API didn’t answer. Run the query again."
  );
}

function download(answer: QueryResultOutput, format: "csv" | "json") {
  // JSON keeps positional columns: duplicate result names must not overwrite one another.
  const body = format === "csv" ? resultCsv(answer) : JSON.stringify(answer, null, 2);
  const url = URL.createObjectURL(
    new Blob([body], { type: format === "csv" ? "text/csv;charset=utf-8" : "application/json" }),
  );
  const link = document.createElement("a");
  link.href = url;
  link.download = `query.${format}`;
  link.click();
  URL.revokeObjectURL(url);
}

function QueryStatistics({ answer }: { answer: QueryResultOutput }) {
  const figure = "font-medium text-foreground";
  return (
    <div
      aria-live="polite"
      className="ml-auto flex min-h-8 flex-wrap items-center gap-x-4 gap-y-0.5 text-xs text-muted-foreground max-sm:order-last max-sm:ml-0 max-sm:min-h-0 max-sm:w-full max-sm:px-5 max-sm:pb-2"
    >
      <span className="inline-flex items-center gap-0.5">
        <span>
          <b className={figure}>{answer.rows.length.toLocaleString()}</b> rows
        </span>
        {/* What the figures can't say, as one warning after the row count. */}
        {(answer.is_truncated || answer.read === null) && (
          <WarningTip
            message={[
              answer.is_truncated
                ? "The result is cut at the row limit: the query returned more rows than show."
                : null,
              answer.read === null
                ? "ClickHouse didn't report what it read or how long it took."
                : null,
            ]
              .filter((part) => part !== null)
              .join(" ")}
          />
        )}
      </span>
      {answer.read !== null && (
        <>
          <span>
            Read <b className={figure}>{formatCount(answer.read.rows_read)}</b> rows,{" "}
            <b className={figure}>{formatBytes(answer.read.bytes_read)}</b>
          </span>
          <b className={figure}>{answer.read.elapsed_ms.toLocaleString()} ms</b>
        </>
      )}
    </div>
  );
}
