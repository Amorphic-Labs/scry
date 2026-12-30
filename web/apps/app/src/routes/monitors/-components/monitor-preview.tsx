import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { useRunQuery } from "@scry/api/endpoints/monitors/monitors";
import type {
  RunQueryQueryError,
  RunQueryQueryResult,
} from "@scry/api/endpoints/monitors/monitors";
import { Problem } from "@scry/api/model";
import type {
  MetricInfoOutput,
  MetricUnitOutput,
  QueryRequest,
  QueryResultOutput,
  SeverityOutput,
} from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import type { UseQueryResult } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { cn } from "cn";
import {
  formatBytes,
  formatCount,
  formatDuration,
  formatValue,
  NO_VALUE,
} from "#/components/charts/format";
import type { ChartThreshold } from "#/components/charts/options";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import { Badge } from "#/components/ui/badge";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { Status } from "#/components/ui/status";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { TruncatedText } from "#/components/ui/truncated-text";
import {
  formatDimensionTuple,
  formatMetricGroupNames,
  hasAccountDimensions,
} from "#/lib/group-label";
import type { AccountDisplayNames } from "#/lib/group-label";
import { groupLines, chartState } from "#/lib/metric-reads";
import { metricPagesQueryOptions } from "#/lib/metric-pages";
import { chartScale } from "#/lib/metric-units";
import { useQuotaAccountNames } from "#/lib/quota-account-names";
import { valueText } from "./monitor-value";
import { problemText } from "#/lib/problem";
import { failedPanel } from "#/lib/refresh-failure";
import { DAY_MS } from "#/lib/time-range";
import { useSettled } from "#/lib/use-settled";
import { HotkeyKeys } from "#/components/shell/hotkey-keys";
import { RUN_HOTKEY } from "#/lib/shortcuts";
import { SEVERITY_LABELS } from "#/lib/monitor-rows";
import {
  crossingOf,
  groupRows,
  labelOf,
  MATCH_OVER_METRIC,
  matchAlertCount,
  missingColumn,
  SEVERITIES,
} from "./monitor-condition";
import type { GroupRow } from "./monitor-condition";
import { TableSkeleton } from "./table-skeleton";
import {
  draftUnit,
  metricById,
  metricValue,
  parametersOf,
  parsedCondition,
  wholeNumber,
} from "./monitor-draft";
import type {
  MetricQueryDraft,
  MonitorDraft,
  ParsedCondition,
  SqlQueryDraft,
} from "./monitor-draft";

/** How long the form stays unchanged before the preview reads again. */
const SETTLE_MS = 400;

/** What the preview reads: the monitor's query, which the form's other fields leave alone. */
interface PreviewRead {
  readonly metricId: string;
  readonly valueName: string | null;
  readonly filters: MetricQueryDraft["filters"];
  readonly groupBy: MonitorDraft["groupBy"];
  readonly rangeSeconds: number;
  /** How long before now each run's range ends. */
  readonly delaySeconds: number;
}

/**
 * The monitor's query run over its range: a row per group and what ClickHouse read for them, or
 * `unreadable` for an answer whose rows aren't what the API promises.
 */
type GroupsAnswer =
  | {
      readonly status: "parsed";
      readonly rows: GroupRow[];
      readonly read: QueryResultOutput["read"];
    }
  | { readonly status: "unreadable" };

function groupsAnswer(
  { data }: RunQueryQueryResult,
  groupColumns: readonly string[],
): GroupsAnswer {
  const rows = groupRows(data, groupColumns);
  return rows === null ? { status: "unreadable" } : { status: "parsed", rows, read: data.read };
}

/** What a failed read of `noun` says, in the words of the preview that read it. */
function failureMessage(noun: "groups" | "rows"): string {
  return `Couldn't read the ${noun} from the scry API.`;
}

/** Each threshold line of the chart, labelled with its severity and where it crosses. */
function thresholdLines(
  condition: ParsedCondition,
  unit: MetricUnitOutput | null,
  toChart: (value: number) => number,
): ChartThreshold[] {
  return SEVERITIES.flatMap((severity) => {
    const parsed = condition[severity];
    if (parsed === null) return [];
    const label = `${SEVERITY_LABELS[severity]} ${valueText(parsed.value, unit)}`;
    return [{ level: severity, value: toChart(parsed.value), label }];
  });
}

/**
 * The name of the value of `metric` that `read` reads; undefined when `metric` lacks that value, or
 * a dimension `read` filters or groups by, so the query can't run.
 */
function readableValueName(metric: MetricInfoOutput, read: PreviewRead): string | undefined {
  const dimensions = [...read.filters.map(({ dimension }) => dimension), ...read.groupBy];
  if (!dimensions.every((name) => metric.dimensions.some((known) => known.name === name))) {
    return undefined;
  }
  return metricValue(metric, read.valueName)?.name;
}

interface MetricPreviewProps {
  draft: MonitorDraft;
  /** The draft's query, which reads a metric. */
  query: MetricQueryDraft;
  /** The metric the draft reads; undefined while none is picked or the registry doesn't know it. */
  metric: MetricInfoOutput | undefined;
  /** The unit the draft's value is in; null when `metric` is undefined. */
  unit: MetricUnitOutput | null;
  /** The moment the first read is made at, in epoch milliseconds: its "now". */
  nowMs: number;
}

/**
 * What a metric monitor would see: its metric over the last 24 hours with its levels drawn on it, and
 * each group's value over the monitor's own range, judged against the condition as typed. It reads
 * again once the query settles, not on each keystroke; the levels follow the typing at once.
 */
function MetricPreview({ draft, query, metric, unit, nowMs }: MetricPreviewProps) {
  const read: PreviewRead = {
    metricId: query.metricId,
    valueName: query.valueName,
    filters: query.filters,
    groupBy: draft.groupBy,
    rangeSeconds: draft.rangeSeconds,
    delaySeconds: wholeNumber(draft.delaySeconds) ?? 0,
  };
  const { value: settled, atMs } = useSettled(read, {
    delayMs: SETTLE_MS,
    initialAtMs: nowMs,
    keyOf: (value) => JSON.stringify(value),
  });
  const valueName = metric === undefined ? undefined : readableValueName(metric, settled);
  const isReadable =
    metric !== undefined && metric.id === settled.metricId && valueName !== undefined;
  const { chartUnit, toChart } = chartScale(unit);

  const chart = useQuery({
    ...metricPagesQueryOptions(settled.metricId, {
      from: new Date(atMs - DAY_MS).toISOString(),
      to: new Date(atMs).toISOString(),
      bucket: "15m",
      // One empty `group_by` keeps no dimension, so the monitor's no groups read as one.
      group_by: settled.groupBy.length === 0 ? [""] : [...settled.groupBy],
      filter: settled.filters.map(({ dimension, value }) => `${dimension}:${value}`),
    }),
    enabled: isReadable,
  });
  // A run reads the range ending its delay before now, so the groups are judged over that one.
  const rangeEndMs = atMs - settled.delaySeconds * 1000;
  const groupsRequest: QueryRequest = {
    query: {
      source: "metric",
      metric_id: settled.metricId,
      value_name: settled.valueName,
      filters: [...settled.filters],
    },
    group_by: [...settled.groupBy],
    range_start: new Date(rangeEndMs - settled.rangeSeconds * 1000).toISOString(),
    range_end: new Date(rangeEndMs).toISOString(),
  };
  const groups = useRunQuery(groupsRequest, {
    query: { enabled: isReadable, select: (result) => groupsAnswer(result, settled.groupBy) },
  });
  const accountNames = useQuotaAccountNames({
    isEnabled: isReadable && hasAccountDimensions(settled.groupBy),
  });

  const condition = parsedCondition(draft, unit);
  const answer = groups.data?.status === "parsed" ? groups.data : undefined;
  const rows = (answer?.rows ?? []).map((row) => ({
    row,
    crossing: crossingOf(row, condition),
  }));
  const crossingCount = rows.filter(({ crossing }) => crossing !== null).length;
  const stats = answer?.read ?? null;
  // On a split screen keep Backtest in reach while the group list and chart load
  // independently. Single-value monitors need just one row and a short key.
  const isGrouped = settled.groupBy.length > 0;
  const plot = cn(
    "min-h-69 px-5 pt-3 pb-4 pointer-coarse:min-h-74",
    isGrouped &&
      "min-[1101px]:min-h-87 min-[1101px]:pointer-coarse:min-h-96 min-[1101px]:[&_ul]:max-h-25 min-[1101px]:[&_ul]:overflow-y-auto min-[1101px]:[&_ul]:overscroll-contain min-[1101px]:pointer-coarse:[&_ul]:max-h-34",
  );

  const state = ((): PanelState => {
    if (query.metricId === "") return { status: "empty", message: "Pick a metric to preview it." };
    // A registry that lacks the metric, its value or a dimension the monitor reads leaves the
    // monitor waiting for it, as the Monitors page says; there is nothing to read.
    if (metric === undefined) {
      return {
        status: "empty",
        message: `Waiting for its metric: ${query.metricId} isn't registered on this install.`,
      };
    }
    // The form picks a metric's own values and dimensions, so a settled read that names none of
    // them is a stored monitor's, and the read of a newly picked metric is still to settle.
    if (metric.id !== settled.metricId) return { status: "pending" };
    if (!isReadable) {
      return {
        status: "empty",
        message: `Waiting for its metric: ${metric.id} lacks the value or a dimension this monitor reads.`,
      };
    }
    if (groups.status === "pending") return { status: "pending" };
    if (groups.status === "error") return failedPanel(groups);
    if (groups.data.status === "unreadable") {
      return {
        status: "error",
        message: failureMessage("groups"),
        lastGoodTime: null,
        onRetry: () => {
          // A failed retry shows in this same panel.
          void groups.refetch();
        },
      };
    }
    return rows.length === 0
      ? { status: "empty", message: "No group has data in the monitor's range." }
      : { status: "success" };
  })();

  return (
    <Panel
      title="Preview"
      sub="last 24 hours"
      subWidth="wide"
      body="flush"
      state={state}
      // The chart's empty axes and the groups table's rows, where the loaded ones land.
      skeleton={
        <>
          <div className={plot}>
            <TimeSeriesChart
              legend="values"
              state={{ status: "pending" }}
              label="The monitor's value per group over the last 24 hours"
              emptyMessage=""
              unit={chartUnit}
              colorBy="neutral"
            />
          </div>
          <TableSkeleton rows={isGrouped ? 5 : 1} />
        </>
      }
      footer={
        <ReadFooter
          counts={
            answer === undefined ? null : (
              <GroupCounts count={rows.length} isCut={false} crossingCount={crossingCount} />
            )
          }
          stats={stats}
          note={null}
        />
      }
    >
      <div className={plot}>
        <TimeSeriesChart
          legend="values"
          state={
            isReadable
              ? chartState(chart, (response) =>
                  formatMetricGroupNames(
                    groupLines(response, valueName, toChart),
                    response,
                    accountNames,
                  ),
                )
              : { status: "pending" }
          }
          label="The monitor's value per group over the last 24 hours"
          emptyMessage="No data in the last 24 hours"
          unit={chartUnit}
          // The measure in cobalt; a split into groups in greys, so its lines tell apart.
          colorBy={rows.length > 1 ? "neutral" : "accent"}
          thresholds={thresholdLines(condition, unit, toChart)}
        />
      </div>
      <div className={isGrouped ? "min-[1101px]:h-48" : undefined}>
        <GroupsTable
          groupHeader={isGrouped ? settled.groupBy.join(", ") : "Group"}
          dimensions={settled.groupBy}
          accountNames={accountNames}
          rows={rows}
          unit={unit}
        />
      </div>
    </Panel>
  );
}

/** The SQL a SQL monitor's preview last ran. */
export interface SqlRun {
  /** The SQL as it was when a person ran it. */
  readonly sql: string;
  /** How many times it has been run, so a run of the same SQL reads again. */
  readonly runCount: number;
}

interface MonitorPreviewProps {
  draft: MonitorDraft;
  metrics: readonly MetricInfoOutput[];
  /** The moment a metric preview's first read is made at, in epoch milliseconds: its "now". */
  nowMs: number;
  /** The answer to the SQL as last run, which the page reads, since its form lists the columns. */
  sqlAnswer: SqlAnswer;
}

/**
 * The monitor's preview: a metric monitor's chart and groups, a SQL threshold monitor's groups, or
 * a match monitor's rows.
 */
export function MonitorPreview({ draft, metrics, nowMs, sqlAnswer }: MonitorPreviewProps) {
  const { query } = draft;
  if (draft.kind === "match" && query.source === "metric") {
    return <MatchOverMetricPreview />;
  }
  if (query.source === "sql") {
    switch (draft.kind) {
      case "threshold":
        return <SqlPreview draft={draft} sqlAnswer={sqlAnswer} />;
      case "match":
        return <MatchPreview draft={draft} sqlAnswer={sqlAnswer} />;
      default: {
        const unknown: never = draft.kind;
        throw new Error(`cannot preview monitor kind ${String(unknown)}`);
      }
    }
  }
  return (
    <MetricPreview
      draft={draft}
      query={query}
      metric={metricById(metrics, query.metricId)}
      unit={draftUnit(draft, metrics)}
      nowMs={nowMs}
    />
  );
}

/** What a match monitor over a metric, which only the API makes, shows in place of a preview. */
function MatchOverMetricPreview() {
  return (
    <Panel
      title="Preview"
      sub="now"
      subWidth="wide"
      body="flush"
      state={{ status: "empty", message: MATCH_OVER_METRIC }}
    >
      {null}
    </Panel>
  );
}

/** What ClickHouse refused a query for, as its problem words it; null for an answer that isn't one. */
function refusalText(info: unknown): string | null {
  const problem = Problem.safeParse(info);
  if (!problem.success) return null;
  return problem.data.errors?.[0]?.message ?? problemText(info);
}

const NO_CHART = "A SQL monitor has no 24-hour chart: its history comes with its runs.";

const CUT_ROWS =
  "The preview shows only the rows that fit its limit. A run reads up to its own, larger limit, and refuses a query that returns more.";

/**
 * A SQL preview's title-row icons: why it has no chart, and while the answer is cut at the
 * preview's limit, that caveat as a warning after it.
 */
function SqlPreviewTips({ isTruncated }: { isTruncated: boolean }) {
  return (
    <>
      <InfoTip label="About the preview">{NO_CHART}</InfoTip>
      {isTruncated && <WarningTip message={CUT_ROWS} />}
    </>
  );
}

/** What a SQL monitor's preview reads: the SQL as last run, its parameters, and the run's range. */
interface SqlRead {
  readonly sql: string;
  /** How many times the SQL was run; a run of the same SQL reads again. */
  readonly runCount: number;
  /** The values of the SQL's placeholders; null while the draft has no parameter for one. */
  readonly parameters: SqlQueryDraft["parameters"] | null;
  readonly rangeSeconds: number;
  readonly delaySeconds: number;
}

/** The answer to the SQL as last run: what it asked, and the query that reads it. */
export interface SqlAnswer {
  readonly settled: SqlRead;
  /** The read of the SQL over `POST /query`: a match monitor takes its rows, a threshold one its groups. */
  readonly answer: UseQueryResult<RunQueryQueryResult, RunQueryQueryError>;
  /** Whether there is SQL, with a parameter for each of its placeholders, to read. */
  readonly isReadable: boolean;
  /** Whether the SQL as typed isn't the SQL as last run. */
  readonly isEdited: boolean;
}

/**
 * Reads the SQL as last run over the range a run reads, ending its delay before now, once its
 * parameters or schedule settle and each time the SQL is run, never on a keystroke in the SQL.
 * `nowMs` is the moment the first read is made at, and the moment of each switch of the query's
 * source, whose SQL is read at once. A metric draft reads nothing.
 */
export function useSqlAnswer(draft: MonitorDraft, run: SqlRun, nowMs: number): SqlAnswer {
  const read: SqlRead = {
    sql: run.sql,
    runCount: run.runCount,
    // The SQL as last run reads the parameters it names, whatever the typed SQL names now.
    parameters: parametersOf(run.sql, draft.query.source === "sql" ? draft.query.parameters : []),
    rangeSeconds: draft.rangeSeconds,
    delaySeconds: wholeNumber(draft.delaySeconds) ?? 0,
  };
  const { value: settled, atMs } = useSettled(read, {
    delayMs: SETTLE_MS,
    initialAtMs: nowMs,
    // A new `nowMs` is no keystroke: the read is taken at once, at that moment.
    keyOf: (value) => JSON.stringify(value),
    resetKey: nowMs,
  });
  const rangeEndMs = atMs - settled.delaySeconds * 1000;
  const request: QueryRequest = {
    query: { source: "sql", sql: settled.sql, parameters: [...(settled.parameters ?? [])] },
    group_by: [],
    range_start: new Date(rangeEndMs - settled.rangeSeconds * 1000).toISOString(),
    range_end: new Date(rangeEndMs).toISOString(),
  };
  const isReadable = settled.sql.trim() !== "" && settled.parameters !== null;
  const answer = useRunQuery(request, { query: { enabled: isReadable } });
  const isEdited = draft.query.source === "sql" && draft.query.sql !== run.sql;
  return { settled, answer, isReadable, isEdited };
}

/**
 * The panel state of a read that has no answer yet or failed, in `noun`'s words; null once it has
 * one. ClickHouse's refusal shows in the panel.
 */
function unansweredState(
  { settled, answer, isReadable }: SqlAnswer,
  noun: "groups" | "rows",
): PanelState | null {
  if (settled.sql.trim() === "") {
    return { status: "empty", message: `Write the SQL, then run it to preview its ${noun}.` };
  }
  if (!isReadable) {
    return { status: "empty", message: `The SQL changed: run it to read its ${noun} again.` };
  }
  if (answer.status === "pending") return { status: "pending" };
  if (answer.status === "error") {
    return {
      ...failedPanel(answer),
      message: refusalText(answer.error.info) ?? failureMessage(noun),
    };
  }
  return null;
}

/** An error panel for an answer that isn't what the monitor reads, with a retry that reads again. */
function unreadablePanel({ answer }: SqlAnswer, message: string): PanelState {
  return {
    status: "error",
    message,
    lastGoodTime: null,
    onRetry: () => {
      // A failed retry shows in this same panel.
      void answer.refetch();
    },
  };
}

/** What the footer says of when the SQL reads again. */
function sqlNote({ isEdited }: SqlAnswer): ReactNode {
  return isEdited ? (
    "the SQL changed: run it to read again"
  ) : (
    <span className="inline-flex items-center gap-1.5">
      runs with <HotkeyKeys hotkey={RUN_HOTKEY} />
    </span>
  );
}

interface SqlPreviewProps {
  draft: MonitorDraft;
  sqlAnswer: SqlAnswer;
}

/**
 * What a SQL threshold monitor would see: its SQL as last run, each row judged against the
 * condition as typed. The groups and levels follow the typing. It has no chart, since a SQL
 * monitor's history comes with its runs.
 */
function SqlPreview({ draft, sqlAnswer }: SqlPreviewProps) {
  const condition = parsedCondition(draft, null);
  const result = sqlAnswer.answer.data?.data;
  const missing =
    result === undefined ? undefined : missingColumn(result, draft.groupBy, condition);
  const groupRowsRead =
    result === undefined || missing !== undefined ? null : groupRows(result, draft.groupBy);
  const rows = (groupRowsRead ?? []).map((row) => ({ row, crossing: crossingOf(row, condition) }));
  const accountNames = useQuotaAccountNames({
    isEnabled: rows.length > 0 && hasAccountDimensions(draft.groupBy),
  });
  const crossingCount = rows.filter(({ crossing }) => crossing !== null).length;
  // A read stops at the preview's row limit, below a run's own, so a longer answer is cut here.
  const isTruncated = result?.is_truncated === true;

  const state = ((): PanelState => {
    const unanswered = unansweredState(sqlAnswer, "groups");
    if (unanswered !== null) return unanswered;
    if (missing !== undefined) {
      return unreadablePanel(
        sqlAnswer,
        `The query returns no \`${missing}\` column, which the monitor reads.`,
      );
    }
    if (groupRowsRead === null) {
      return unreadablePanel(sqlAnswer, "A value or samples cell of the query isn't a number.");
    }
    if (new Set(rows.map(({ row }) => JSON.stringify(row.labels))).size < rows.length) {
      return unreadablePanel(
        sqlAnswer,
        "Two rows are in one group, which a run refuses: group by more columns, or return one row for each group.",
      );
    }
    return rows.length === 0
      ? { status: "empty", message: "The query returns no rows in the monitor's range." }
      : { status: "success" };
  })();

  return (
    <Panel
      title="Preview"
      sub="now"
      subWidth="wide"
      info={<SqlPreviewTips isTruncated={isTruncated} />}
      body="flush"
      state={state}
      skeleton={<TableSkeleton rows={5} />}
      footer={
        <ReadFooter
          counts={
            groupRowsRead === null ? null : (
              <GroupCounts count={rows.length} isCut={isTruncated} crossingCount={crossingCount} />
            )
          }
          stats={result?.read ?? null}
          note={sqlNote(sqlAnswer)}
        />
      }
    >
      <GroupsTable
        groupHeader={draft.groupBy.length === 0 ? "Group" : draft.groupBy.join(", ")}
        dimensions={draft.groupBy}
        accountNames={accountNames}
        rows={rows}
        unit={null}
      />
    </Panel>
  );
}

interface MatchPreviewProps {
  draft: MonitorDraft;
  sqlAnswer: SqlAnswer;
}

/**
 * What a match monitor would see: the rows its SQL as last run returns, each opening an alert,
 * keyed by the draft's key columns. It has no chart, since a match monitor's history comes with
 * its runs.
 */
function MatchPreview({ draft, sqlAnswer }: MatchPreviewProps) {
  const result = sqlAnswer.answer.data?.data;
  const missing =
    result === undefined ? undefined : draft.groupBy.find((name) => !result.columns.includes(name));
  const isTruncated = result?.is_truncated === true;

  const state = ((): PanelState => {
    const unanswered = unansweredState(sqlAnswer, "rows");
    if (unanswered !== null) return unanswered;
    if (missing !== undefined) {
      return unreadablePanel(
        sqlAnswer,
        `The query returns no \`${missing}\` column, which the key names.`,
      );
    }
    return result === undefined || result.rows.length === 0
      ? { status: "empty", message: "The query returns no rows in the monitor's range." }
      : { status: "success" };
  })();

  return (
    <Panel
      title="Preview"
      sub="now"
      subWidth="wide"
      info={<SqlPreviewTips isTruncated={isTruncated} />}
      body="flush"
      state={state}
      skeleton={<TableSkeleton rows={5} />}
      footer={
        <ReadFooter
          counts={
            result === undefined || missing !== undefined ? null : (
              <span>
                {isTruncated && "first "}
                <FooterFigure>{result.rows.length}</FooterFigure>{" "}
                {result.rows.length === 1 ? "row" : "rows"},{" "}
                <FooterFigure>
                  {matchAlertCount(result, {
                    keyColumns: draft.groupBy,
                    isPerGroup: draft.isPerGroup,
                  })}
                </FooterFigure>{" "}
                would open alerts
              </span>
            )
          }
          stats={result?.read ?? null}
          note={sqlNote(sqlAnswer)}
        />
      }
    >
      {result !== undefined && <MatchTable result={result} draft={draft} />}
    </Panel>
  );
}

/** A cell as the table shows it: a number as a SQL value of no unit, any other cell as text. */
function cellText(cell: unknown): string {
  return typeof cell === "number" ? valueText(cell, null) : labelOf(cell);
}

interface MatchTableProps {
  draft: MonitorDraft;
  result: QueryResultOutput;
}

/**
 * A match query's own columns, each tagged "key" when it names an alert and "shown" when it only
 * rides along, and a row each saying it opens an alert at the monitor's severity. A monitor that
 * isn't per group opens one alert for all rows, so no column names one and each row only matches.
 */
function MatchTable({ draft, result }: MatchTableProps) {
  const { columns, rows } = result;
  const isKey = (column: string) => draft.isPerGroup && draft.groupBy.includes(column);
  const isNumeric = columns.map((_, at) => rows.some((row) => typeof row[at] === "number"));
  return (
    <Table variant="ruled">
      <TableHeader>
        <TableRow>
          {columns.map((column, at) => (
            <TableHead key={column} variant={isNumeric[at] === true ? "numeric" : "default"}>
              <Badge className="mr-1.5">{isKey(column) ? "key" : "shown"}</Badge>
              {column}
            </TableHead>
          ))}
          <TableHead className="w-px">Now</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {rows.map((row, rowAt) => (
          // A query's rows have no id, and two can be alike, so a row is its place in the answer.
          // oxlint-disable-next-line react/no-array-index-key -- the whole answer replaces its rows
          <TableRow key={rowAt} level={draft.matchSeverity}>
            {columns.map((column, at) => (
              <TableCell key={column} variant={isNumeric[at] === true ? "numeric" : "default"}>
                {cellText(row[at])}
              </TableCell>
            ))}
            <TableCell>
              <Status
                level={draft.matchSeverity}
                label={draft.isPerGroup ? "Opens an alert" : "Matches"}
              />
            </TableCell>
          </TableRow>
        ))}
      </TableBody>
    </Table>
  );
}

interface GroupsTableProps {
  /** What the group column is called: the dimensions that name a group. */
  groupHeader: string;
  /** The dimension names corresponding to each entry in `row.labels`. */
  dimensions: readonly string[];
  accountNames: AccountDisplayNames;
  rows: ReadonlyArray<{ readonly row: GroupRow; readonly crossing: SeverityOutput | null }>;
  /** The unit the values are in; null for SQL, whose unit isn't known. */
  unit: MetricUnitOutput | null;
}

/** Each group with its value, its samples and whether it crosses the condition as typed. */
function GroupsTable({ groupHeader, dimensions, accountNames, rows, unit }: GroupsTableProps) {
  return (
    <Table variant="ruled" regionLabel="Preview groups">
      <TableHeader>
        <TableRow>
          {/* Every column is as wide as its content; the group fills the rest. */}
          <TableHead>{groupHeader}</TableHead>
          <TableHead variant="numeric">Value</TableHead>
          <TableHead variant="numeric" className="hidden sm:table-cell">
            Samples
          </TableHead>
          <TableHead>Now</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {rows.map(({ row, crossing }) => {
          const raw = row.labels.length === 0 ? "All" : row.labels.join(", ");
          const label = formatDimensionTuple(dimensions, row.labels, {
            accountNames,
            emptyLabel: "All",
          });
          return (
            <TableRow
              key={JSON.stringify(row.labels)}
              {...(crossing === null ? {} : { level: crossing })}
            >
              <TableCell>
                <TruncatedText className="max-w-80" {...(raw !== label ? { tip: raw } : {})}>
                  {label}
                </TruncatedText>
              </TableCell>
              <TableCell variant="numeric">
                {row.value === null ? NO_VALUE : valueText(row.value, unit)}
              </TableCell>
              <TableCell variant="numeric" className="hidden sm:table-cell">
                {formatValue(row.samples, "count")}
              </TableCell>
              <TableCell>
                <Status
                  level={crossing ?? "healthy"}
                  label={crossing === null ? "OK" : SEVERITY_LABELS[crossing]}
                />
              </TableCell>
            </TableRow>
          );
        })}
      </TableBody>
    </Table>
  );
}

interface ReadFooterProps {
  /** What the read found, such as how many groups; null before it has an answer. */
  counts: ReactNode;
  /** What ClickHouse read; null before it has an answer or when it reported none. */
  stats: QueryResultOutput["read"];
  /** What the footer says of when it reads again. */
  note: ReactNode;
}

/** The preview's footer: what the read found, what ClickHouse read for it, and when it reads again. */
function ReadFooter({ counts, stats, note }: ReadFooterProps) {
  return (
    <span className="flex flex-wrap items-center gap-x-4 gap-y-1">
      {counts}
      {stats !== null && (
        <span>
          read <FooterFigure>{formatCount(stats.rows_read)}</FooterFigure> rows,{" "}
          <FooterFigure>{formatBytes(stats.bytes_read)}</FooterFigure>{" "}
          <FooterFigure>{formatDuration(stats.elapsed_ms)}</FooterFigure>
        </span>
      )}
      <span className="ml-auto">{note}</span>
    </span>
  );
}

interface GroupCountsProps {
  count: number;
  /** Whether the read stopped at its row limit, so the groups are the first of more. */
  isCut: boolean;
  crossingCount: number;
}

/** The groups a read found, and how many of them cross. */
function GroupCounts({ count, isCut, crossingCount }: GroupCountsProps) {
  return (
    <span>
      {isCut && "first "}
      <FooterFigure>{count}</FooterFigure> {count === 1 ? "group" : "groups"},{" "}
      <FooterFigure>{crossingCount}</FooterFigure> crossing
    </span>
  );
}

/** A figure of the footer, mono and a step darker than the words around it. */
function FooterFigure({ children }: { children: string | number }) {
  return <span className="text-xs text-fg-1 tabular-nums">{children}</span>;
}
