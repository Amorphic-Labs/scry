import { getRouteApi } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { NO_VALUE } from "#/components/charts/format";
import { HistoryImportNotice } from "#/components/history-import-notice";
import { FigureTabs } from "#/components/charts/figure-tabs";
import { ChangeMarksTip } from "#/components/change-marks-tip";
import { useChangeMarks } from "#/lib/change-marks";
import { useHasShown } from "#/lib/has-shown";
import type { Harness } from "#/lib/harness";
import { PercentileChart } from "#/components/charts/percentile-chart";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { Button } from "#/components/ui/button";
import { WarningTip } from "#/components/ui/info-tip";
import { SkeletonRows } from "#/components/ui/skeleton";
import { COMPARE_NAMES, bucketPhrase, rangePhrase, useTimeWindow } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import { browserTimeZone, useMetricTimeZone } from "#/lib/time-zone";
import {
  chartState,
  comparedHarnessLines,
  harnessLines,
  summedValue,
  useMetricRead,
} from "#/lib/metric-reads";
import type { MetricOptions, MetricQuery, ReadAt } from "#/lib/metric-reads";
import { failureOf, panelState } from "#/lib/refresh-failure";
import { ChartTitleRow } from "#/components/charts/chart-title-row";
import { CallMap } from "./call-map";
import { FIGURES, durationPercentiles, figureOf, isAdditiveUnit } from "./tool-figures";
import { bucketTotals, sumOf } from "#/components/charts/series";
import type { Figure } from "#/components/charts/figure-tabs";
import type { ChartUnit } from "#/components/charts/format";
import type { TimeSeriesData } from "#/components/charts/options";
import type { MetricResponseOutput } from "@scry/api/model";
import { ContextFillersPanel } from "./context-fillers-panel";
import { ErrorGroupsPanel } from "./error-groups-panel";
import { FailureTimeline } from "./failure-timeline";
import { ToolFilters } from "./tool-filters";
import { ToolTable, useToolColumns } from "./tool-table";
import {
  FIGURE_IDS,
  FIGURE_VALUES,
  ROW_KINDS,
  callsByHarnessOptions,
  readList,
  toolsPageOptions,
} from "./tool-queries";
import type { FigureId, KindReads, ToolFigureReads, ToolsReads } from "./tool-queries";
import {
  attributedByRow,
  contextByRow,
  contextCostByRow,
  deniedWaitsByRow,
  kindRows,
  outcomesByRow,
  waitsByRow,
} from "./tool-rows";
import type { ToolRow } from "./tool-rows";

const toolsRoute = getRouteApi("/tools/");

function useFigureQueries(
  options: ToolFigureReads<MetricOptions>,
  isPicked: boolean,
): ToolFigureReads<MetricQuery> {
  return {
    total: useMetricRead(options.total),
    previousTotal: useMetricRead(options.previousTotal),
    buckets: useMetricRead(options.buckets),
    previousBuckets: useMetricRead(options.previousBuckets, { enabled: isPicked }),
  };
}

interface TableReads {
  hasRows: boolean;
  hasTrends: boolean;
  hasOutcomes: boolean;
}

function useKindQueries(
  options: KindReads<MetricOptions>,
  columns: TableReads,
): KindReads<MetricQuery> {
  return {
    current: useMetricRead(options.current, { enabled: columns.hasRows }),
    previous: useMetricRead(options.previous, { enabled: columns.hasRows }),
    trend: useMetricRead(options.trend, { enabled: columns.hasTrends }),
    outcomes: useMetricRead(options.outcomes, { enabled: columns.hasOutcomes }),
  };
}

interface HeroOptions {
  /** The picked figure as the tabs show it, whose value is the whole's; undefined before it loads. */
  figure: Figure | undefined;
  value: string;
  unit: ChartUnit;
  comparedName: string | null;
}

/**
 * The hero's lines from `current`: a count's or an amount's harnesses stacked under their Total,
 * each with its sum, and the compared period's Total dashed; any other figure's harness lines,
 * each with its compared line dashed.
 */
function heroLines(
  current: MetricResponseOutput,
  previous: MetricResponseOutput | undefined,
  { figure, value, unit, comparedName }: HeroOptions,
): TimeSeriesData {
  if (!isAdditiveUnit(unit))
    return comparedHarnessLines(current, previous, { value, unit }, comparedName);
  const lines = harnessLines(current, value);
  const wholeOf = (response: MetricResponseOutput) =>
    bucketTotals(
      harnessLines(response, value).series.map((line) => line.values),
      lines.times.length,
    );
  const measured = figure?.status === "measured" ? figure : null;
  return {
    ...lines,
    series: lines.series.map((line) => ({ ...line, overall: sumOf(line.values) })),
    total: {
      line: {
        id: "total",
        name: "Total",
        values: wholeOf(current),
        ...(measured === null ? {} : { overall: measured.value }),
      },
      previous:
        comparedName === null || previous === undefined
          ? null
          : {
              id: "previous",
              name: comparedName,
              values: wholeOf(previous),
              ...(measured?.previous == null ? {} : { overall: measured.previous }),
            },
      parts: "stacked",
    },
  };
}

/** Each query the Tools page reads, named as the loader starts it. */
function useToolsQueries(
  timeWindow: TimeWindow,
  at: ReadAt,
  selectedId: FigureId,
  harness: Harness | undefined,
  {
    hasFilters,
    hasTable,
    hasContext,
  }: { hasFilters: boolean; hasTable: boolean; hasContext: boolean },
): ToolsReads<MetricQuery> {
  const options = toolsPageOptions(timeWindow, at, { harness });
  const columns = useToolColumns();
  const details = {
    // A restored scroll position can put the table itself on screen before the chart starts.
    hasRows: hasTable || hasContext || (hasFilters && at.timeZone !== null),
    hasTrends: hasTable && at.timeZone !== null && columns.some(({ key }) => key === "trend"),
    hasOutcomes: hasTable && columns.some(({ key }) => key === "outcome"),
  };
  return {
    figures: {
      calls: useFigureQueries(options.figures.calls, selectedId === "calls"),
      failures: useFigureQueries(options.figures.failures, selectedId === "failures"),
      // The p95 figure charts every call's percentiles, with no compared line.
      p95: useFigureQueries(options.figures.p95, false),
      waits: useFigureQueries(options.figures.waits, selectedId === "waits"),
      context: useFigureQueries(options.figures.context, selectedId === "context"),
    },
    kinds: {
      builtin: useKindQueries(options.kinds.builtin, details),
      shell: useKindQueries(options.kinds.shell, details),
      mcp: useKindQueries(options.kinds.mcp, details),
      skill: useKindQueries(options.kinds.skill, details),
      subagent: useKindQueries(options.kinds.subagent, details),
      hook: useKindQueries(options.kinds.hook, details),
    },
    waits: useMetricRead(options.waits),
    decisions: useMetricRead(options.decisions, {
      enabled: hasTable && columns.some(({ key }) => key === "denied"),
    }),
    attributed: useMetricRead(options.attributed, { enabled: details.hasRows }),
    context: useMetricRead(options.context),
    contextCost: useMetricRead(options.contextCost, { enabled: hasContext }),
    shellContext: useMetricRead(options.shellContext, { enabled: hasContext }),
    shellContextCost: useMetricRead(options.shellContextCost, { enabled: hasContext }),
    // The p95 chart and the failure rate's and p95's trends read every call's buckets.
    durations: useMetricRead(options.durations),
  };
}

/**
 * The Tools page: figure tabs over the selected figure's chart, one ranked table of every tool,
 * program, MCP server, skill, subagent type and hook, the rows with a problem pinned first, then
 * the error groups, the call map beside the programs inside shell calls, and the context fillers.
 */
export function ToolsPage() {
  const { harness, figure: pickedId } = toolsRoute.useSearch();
  const navigate = toolsRoute.useNavigate();
  const selectedId: FigureId = pickedId ?? "calls";
  const timeWindow = useTimeWindow();
  const isCompared = timeWindow.compare !== "off";
  const timeZone = useMetricTimeZone();
  // The instant the loader picked the chart bucket at, so the page reads the keys it prefetched.
  const { nowMs } = toolsRoute.useLoaderData();
  const changeMarks = useChangeMarks(timeWindow, nowMs, { harness });
  // Words for the range the top bar picked, in the zone its own label reads.
  const range = rangePhrase(timeWindow.range, timeZone ?? browserTimeZone());

  // Any of these can be the first to need the rows, including a restored scroll position.
  const [filtersRef, hasFilters] = useHasShown();
  const [tableRef, hasTable] = useHasShown();
  const [contextRef, hasContext] = useHasShown();
  const reads = useToolsQueries(
    timeWindow,
    { nowMs, timeZone: timeZone ?? null },
    selectedId,
    harness,
    { hasFilters, hasTable, hasContext },
  );

  const waitsTotal = reads.figures.waits.total.data?.data;
  // The waits' total reads the waits table, so the time waited adds up its rows.
  const waitMs = waitsTotal === undefined ? null : summedValue(waitsTotal, "wait_ms");
  const figures = FIGURE_IDS.map((id) =>
    figureOf(id, reads.figures[id], { isCompared, waitMs, whole: reads.durations }),
  );
  const selected = reads.figures[selectedId];

  // The table's rows, once every answer it reads has loaded. Context tokens and their cost, which
  // the context fillers rank, don't hold the rows back or fail them: until one loads, no row has
  // it. The decisions and outcome reads only draw their bars: until they load, a row shows its
  // denied count and failure rate alone.
  const waits = reads.waits.data?.data;
  const decisions = reads.decisions.data?.data;
  const attributed = reads.attributed.data?.data;
  const context = reads.context.data?.data;
  const contextCost = reads.contextCost.data?.data;
  const shellContext = reads.shellContext.data?.data;
  const shellContextCost = reads.shellContextCost.data?.data;
  // Every kind's outcomes, or none: a row's bar shows once all of them have loaded.
  const outcomes = ROW_KINDS.flatMap((kind) => {
    const response = reads.kinds[kind].outcomes.data?.data;
    return response === undefined ? [] : [[kind, outcomesByRow(kind, response)] as const];
  });
  const extras =
    waits === undefined || attributed === undefined
      ? null
      : {
          waits: waitsByRow(waits),
          deniedWaits: decisions === undefined ? null : deniedWaitsByRow(decisions),
          attributed: attributedByRow(attributed),
          contextTokens: new Map([
            ...(context === undefined ? [] : contextByRow(context)),
            ...(shellContext === undefined ? [] : contextByRow(shellContext)),
          ]),
          contextCost: new Map([
            ...(contextCost === undefined ? [] : contextCostByRow(contextCost)),
            ...(shellContextCost === undefined ? [] : contextCostByRow(shellContextCost)),
          ]),
          outcomes: outcomes.length === ROW_KINDS.length ? new Map(outcomes) : null,
        };
  const rows: ToolRow[] | null =
    extras === null
      ? null
      : ROW_KINDS.flatMap((kind) => {
          const current = reads.kinds[kind].current.data?.data;
          const trend = reads.kinds[kind].trend.data?.data ?? null;
          const previous = isCompared ? reads.kinds[kind].previous.data?.data : null;
          if (current === undefined || previous === undefined) return [];
          return kindRows({ kind, current, previous, trend }, extras);
        });
  const tableQueries = [
    ...ROW_KINDS.flatMap((kind) => {
      const { current, previous } = reads.kinds[kind];
      return isCompared ? [current, previous] : [current];
    }),
    reads.waits,
    reads.attributed,
  ];
  const isTablePending = tableQueries.some((query) => query.status === "pending");

  // The figures name a failed refresh once for the page, and its retry fetches every query whose
  // last good data still shows; the table then only says when its rows are from. A failed first
  // load names itself where its data would show.
  const refreshFailure = failureOf(
    readList(reads, selectedId).filter((query) => query.isEnabled && query.data !== undefined),
  );
  const tableState = panelState(failureOf(tableQueries), { isPageStale: refreshFailure !== null });
  // Over rows that still show, so a failed first load of one column leaves the others.
  const outcomeQueries = ROW_KINDS.map((kind) => reads.kinds[kind].outcomes).filter(
    (query) => query.isEnabled,
  );
  const trendQueries = ROW_KINDS.map((kind) => reads.kinds[kind].trend).filter(
    (query) => query.isEnabled,
  );
  const tableFailures = [
    {
      what: "outcomes",
      failure: extras?.outcomes === null ? failureOf(outcomeQueries) : null,
    },
    {
      what: "7-day trends",
      failure: failureOf(trendQueries.filter((query) => query.data === undefined)),
    },
    {
      what: "decisions",
      failure:
        reads.decisions.isEnabled && decisions === undefined ? failureOf([reads.decisions]) : null,
    },
  ];
  const contextFailures = [
    {
      what: "estimated context cost",
      failure: contextCost === undefined ? failureOf([reads.contextCost]) : null,
    },
  ];
  const programFailures = [
    {
      what: "shared result context cost",
      failure: shellContextCost === undefined ? failureOf([reads.shellContextCost]) : null,
    },
  ];
  // Both panels need the tools and their context. Only the programs need the shell breakdown.
  const contextState = contextPanelState(
    isTablePending && tableState.status === "success" ? { status: "pending" } : tableState,
    reads.context,
  );
  const programsState = contextPanelState(contextState, reads.shellContext);
  const bucket = selected.buckets.data?.data.bucket ?? null;
  // Tool calls per harness, from the calls figure's unfiltered buckets, so the harness not picked
  // still shows how many it had. Unfiltered, it is the figure's own read.
  const unfilteredCalls = useMetricRead(
    callsByHarnessOptions(timeWindow, { nowMs, timeZone: timeZone ?? null }),
  ).data?.data;
  const callsByHarness = new Map(
    unfilteredCalls === undefined
      ? []
      : harnessLines(unfilteredCalls, FIGURE_VALUES.calls.value).series.map((line) => [
          line.id,
          line.values.reduce<number>((sum, value) => sum + (value ?? 0), 0),
        ]),
  );

  const isLoadingRows = rows === null || isTablePending;
  const pendingTrends = new Set(
    ROW_KINDS.filter((kind) => isColumnLoading(reads.kinds[kind].trend)),
  );
  const countsStatus = isLoadingRows ? "pending" : "success";
  return (
    <main className="flex flex-col section-gap page-grid">
      <h1 className="sr-only">Tools</h1>
      <HistoryImportNotice />
      <ToolFilters
        ref={filtersRef}
        rows={rows ?? []}
        countsStatus={tableState.status === "error" ? "error" : countsStatus}
        callsByHarness={callsByHarness}
      />
      <FigureTabs
        label="Tool figures"
        figures={figures}
        selectedId={selectedId}
        onSelect={(id) => {
          const figureId = FIGURE_IDS.find((candidate) => candidate === id);
          if (figureId !== undefined) {
            // A failed navigation renders in the route's error component.
            void navigate({
              search: (previous) => ({
                ...previous,
                figure: figureId === "calls" ? undefined : figureId,
              }),
              replace: true,
            });
          }
        }}
        {...(refreshFailure !== null && refreshFailure.lastGoodTime !== null
          ? {
              error: {
                message: `Refresh failed: ${refreshFailure.message}`,
                detail: refreshFailure.detail,
                lastGoodTime: refreshFailure.lastGoodTime,
                onRetry: refreshFailure.onRetry,
              },
            }
          : {})}
      >
        <ChartTitleRow
          title={`${FIGURES[selectedId].label} over time`}
          // The p95 figure's percentile chart draws no change marks, so it warns of none.
          controls={
            selectedId === "p95" ? undefined : <ChangeMarksTip caveat={changeMarks.caveat} />
          }
        >
          {selectedId === "p95" ? (
            <PercentileChart
              state={chartState(reads.durations, (response) =>
                durationPercentiles(response, reads.figures.p95.total.data?.data),
              )}
              label="Duration percentiles over every call"
              emptyMessage={FIGURES.p95.gap}
              unit="ms"
              colorBy="accent"
              yTitle={bucket === null ? "Duration" : `Duration ${bucketPhrase(bucket)}`}
              size="hero"
            />
          ) : (
            <TimeSeriesChart
              state={chartState(selected.buckets, (response) =>
                heroLines(response, selected.previousBuckets.data?.data, {
                  figure: figures.find((figure) => figure.id === selectedId),
                  value: FIGURE_VALUES[selectedId].value,
                  unit: FIGURES[selectedId].unit,
                  comparedName: COMPARE_NAMES[timeWindow.compare],
                }),
              )}
              label={`${FIGURES[selectedId].title} by harness`}
              emptyMessage={FIGURES[selectedId].gap}
              unit={FIGURES[selectedId].unit}
              colorBy="harness"
              yTitle={
                bucket === null
                  ? FIGURES[selectedId].title
                  : `${FIGURES[selectedId].title} ${bucketPhrase(bucket)}`
              }
              events={changeMarks.events}
              size="hero"
            />
          )}
        </ChartTitleRow>
      </FigureTabs>

      <FailureTimeline
        timeWindow={timeWindow}
        at={{ nowMs, timeZone: timeZone ?? null }}
        harness={harness}
      />

      {/* The table draws its own title row once it shows; until then the panel's names it. */}
      <Panel
        ref={tableRef}
        title="Tools"
        heading={
          tableState.status === "success" || tableState.status === "stale" ? "hidden" : "visible"
        }
        body="flush"
        state={tableState}
        skeleton={
          <div aria-hidden="true">
            <div className="h-8" />
            <SkeletonRows rows={10} />
          </div>
        }
      >
        <ToolTable
          warning={failedColumnsWarning(tableFailures)}
          rows={rows ?? []}
          isPending={isLoadingRows}
          pendingTrends={pendingTrends}
          isDecisionPending={isColumnLoading(reads.decisions)}
        />
      </Panel>

      <ErrorGroupsPanel
        timeWindow={timeWindow}
        nowMs={nowMs}
        harness={harness}
        timeZone={timeZone ?? browserTimeZone()}
        range={range}
      />

      <ContextFillersPanel
        ref={contextRef}
        programsState={programsState}
        programErrors={
          programsState.status === "error" ? null : failedColumnsWarning(programFailures)
        }
        rows={context === undefined ? null : rows}
        state={contextState}
        // A panel that failed outright says so in its error row alone.
        errors={contextState.status === "error" ? null : failedColumnsWarning(contextFailures)}
        // What runs, by tool and lead program, beside every program a command line runs. Keyed by
        // the harness filter, so a new filter starts the map unzoomed.
        besidePrograms={
          <CallMap key={harness ?? "all"} timeWindow={timeWindow} nowMs={nowMs} harness={harness} />
        }
      />
    </main>
  );
}

/** A retrying first load shows the failure in place of its placeholder. */
function isColumnLoading(query: MetricQuery): boolean {
  return query.isEnabled && query.isPending && query.failureReason === null;
}

/** A failed first read of the panel's ranking metric blocks only panels that depend on it. */
function contextPanelState(parent: PanelState, query: MetricQuery): PanelState {
  if (parent.status === "error" || query.data !== undefined) return parent;
  const failure = failureOf([query]);
  return failure === null ? { status: "pending" } : panelState(failure, { isPageStale: false });
}

/**
 * The reads behind some columns that failed while the rows still show, as one warning icon after
 * the table's title (web/DESIGN.md "States"), whose Retry fetches each; null when none.
 */
function failedColumnsWarning(
  failures: ReadonlyArray<{
    what: string;
    failure: { message: string; onRetry: () => void } | null;
  }>,
): ReactNode {
  const failed = failures.flatMap(({ what, failure }) =>
    failure === null ? [] : [{ what, failure }],
  );
  const [first] = failed;
  if (first === undefined) return null;
  return (
    <WarningTip
      message={`The ${failed.map(({ what }) => what).join(" and ")} couldn't load (${first.failure.message}), so those columns read ${NO_VALUE}.`}
      action={
        <Button
          size="xs"
          onClick={() => {
            for (const { failure } of failed) failure.onRetry();
          }}
        >
          Retry
        </Button>
      }
    />
  );
}
