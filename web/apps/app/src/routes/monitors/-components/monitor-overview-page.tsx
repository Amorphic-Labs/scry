import {
  getListChangesQueryKey,
  getListRunsQueryKey,
  useListActivity,
  useListAlerts,
  useListMonitors,
  usePatchMonitor,
  useResetMonitor,
  useCreateMonitor,
} from "@scry/api/endpoints/monitors/monitors";
import { NewMonitor } from "@scry/api/model";
import type {
  AlertOutput,
  MetricUnitOutput,
  MonitorOutput,
  MonitorRunOutput,
} from "@scry/api/model";
import type { listRuns } from "@scry/api/endpoints/monitors/monitors";
import { useListMetrics } from "@scry/api/endpoints/metrics/metrics";
import {
  keepPreviousData,
  useInfiniteQuery,
  useQuery,
  useQueryClient,
} from "@tanstack/react-query";
import type { InfiniteData, UseInfiniteQueryResult } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import type { z } from "zod";
import { HISTORY_TABS } from "./monitors-search";
import type { overviewSearchSchema } from "./monitors-search";
import BellOffIcon from "lucide-react/icons/bell-off";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import CopyIcon from "lucide-react/icons/copy";
import { Dialog, DialogContent, DialogTitle } from "#/components/ui/dialog";
import PencilIcon from "lucide-react/icons/pencil";
import { useState } from "react";
import { TruncatedText } from "#/components/ui/truncated-text";
import type { ReactNode } from "react";
import { FigureTabs } from "#/components/charts/figure-tabs";
import { presentValues } from "#/components/charts/series";
import type { ChartState } from "#/components/charts/series";
import type { TimeSeriesData, ChartThreshold, FiringSpan } from "#/components/charts/options";
import {
  formatAxisMoment,
  formatClockTime,
  formatCount,
  NO_VALUE,
} from "#/components/charts/format";
import { StackedTimeChart } from "#/components/charts/stacked-time-chart";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import { Button, buttonVariants } from "#/components/ui/button";
import { useIsBelow } from "#/lib/breakpoints";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { HeaderActions } from "#/components/shell/header-slots";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { PanelError } from "#/components/ui/panel-error";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { RefreshWarning } from "#/components/refresh-warning";
import { InlineSkeleton, Skeleton, SkeletonRows } from "#/components/ui/skeleton";
import { Switch } from "#/components/ui/switch";
import { Tabs, TabsList, TabsTrigger } from "#/components/ui/tabs";
import { Input } from "#/components/ui/input";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { chartScale } from "#/lib/metric-units";
import type { MetricQuery } from "#/lib/metric-reads";
import { valueText } from "./monitor-value";
import { bucketsOptions, groupLines, chartState as metricChartState } from "#/lib/metric-reads";
import { formatMetricGroupNames, hasAccountDimensions, hasAccountGroup } from "#/lib/group-label";
import { useQuotaAccountNames } from "#/lib/quota-account-names";
import { METRIC_REGISTRY, useMetricTimeZone } from "#/lib/time-zone";
import { invalidateMonitorReads } from "#/lib/monitor-reads";
import { monitorState, SEVERITY_LABELS } from "#/lib/monitor-rows";
import type { MonitorState } from "#/lib/monitor-rows";
import { problemText } from "#/lib/problem";
import { failedPanel } from "#/lib/refresh-failure";
import { queryPanelState } from "#/lib/query-panel-state";
import { DAY_MS } from "#/lib/time-range";
import {
  boundedChart,
  figureLabel,
  matchBars,
  observedKeys,
  OVERVIEW_FIGURES,
  runChart,
} from "./overview-data";
import type { OverviewFigure } from "./overview-data";
import { figureUnit, overviewFigure } from "./overview-figures";
import { OverviewHistory } from "./overview-history";
import type { MinHeightStyle } from "#/lib/use-tallest-height";
import { MonitorHistoryTrack } from "#/components/trace/monitor-history-track";
import { overviewChangesOptions, overviewRunsOptions } from "./overview-queries";
import { SEVERITIES } from "./monitor-condition";
import { copyRequest, metricById, metricValue } from "./monitor-draft";
import { MonitorCrumbs } from "./monitor-crumbs";
import { MonitorFacts } from "./monitor-facts";
import { SNOOZE_DURATIONS, snoozeEnd } from "#/lib/snooze";
import { TableSkeleton } from "./table-skeleton";
import { MonitorStateLabel } from "#/components/ui/monitor-state-label";

interface MonitorOverviewPageProps {
  monitorId: string;
  nowMs: number;
}

/** A monitor's retained execution evidence and configuration, using the existing read contracts. */
export function MonitorOverviewPage({ monitorId, nowMs }: MonitorOverviewPageProps) {
  const monitors = useListMonitors({ query: { refetchInterval: 30_000 } });
  const metrics = useListMetrics(METRIC_REGISTRY);
  const alerts = useListAlerts({ query: { refetchInterval: 30_000 } });
  const activity = useListActivity({ query: { refetchInterval: 30_000 } });
  const runs = useInfiniteQuery(overviewRunsOptions(monitorId));
  const monitor = monitors.data?.data.monitors.find(({ id }) => id === monitorId);
  if (monitors.status === "pending") return <OverviewSkeleton />;
  if (monitor === undefined) {
    return (
      <main className="flex min-w-0 flex-col section-gap page-grid">
        <MonitorCrumbs title="Monitor" crumbs={["Monitor"]} />
        <Panel
          title="Monitor"
          body="padded"
          state={queryPanelState(
            monitors,
            monitors.status === "success" ? "This monitor no longer exists." : null,
          )}
        >
          {null}
        </Panel>
      </main>
    );
  }
  const history = runs.data?.pages.flatMap((page) => page.data.runs) ?? [];
  const monitorAlerts =
    alerts.data?.data.alerts.filter((alert) => alert.monitor_id === monitorId) ?? [];
  const state = monitorState(
    monitor,
    monitorAlerts,
    activity.data?.data.monitors.find((entry) => entry.monitor_id === monitorId) ?? null,
  );
  const { query } = monitor;
  const value =
    query.source === "metric"
      ? metricValue(metricById(metrics.data?.data.metrics ?? [], query.metric_id), query.value_name)
      : undefined;
  return (
    <OverviewContent
      key={monitorId}
      monitor={monitor}
      alerts={monitorAlerts}
      state={state}
      history={history}
      runs={runs}
      nowMs={Math.max(nowMs, runs.dataUpdatedAt)}
      statesRead={alerts}
      activity={activity}
      registry={metrics}
      unit={value?.unit ?? null}
      valueName={value?.name ?? null}
    />
  );
}

interface OverviewContentProps {
  monitor: MonitorOutput;
  alerts: readonly AlertOutput[];
  state: MonitorState;
  history: readonly MonitorRunOutput[];
  runs: UseInfiniteQueryResult<InfiniteData<RunPage>>;
  nowMs: number;
  statesRead: ReturnType<typeof useListAlerts>;
  activity: ReturnType<typeof useListActivity>;
  registry: ReturnType<typeof useListMetrics>;
  unit: MetricUnitOutput | null;
  valueName: string | null;
}

type RunPage = Awaited<ReturnType<typeof listRuns>>;

function OverviewContent({
  monitor,
  alerts,
  state,
  history,
  runs,
  nowMs,
  statesRead,
  activity,
  registry,
  unit: registryUnit,
  valueName,
}: OverviewContentProps) {
  const search = useSearch({ from: "/monitors/$monitorId/" });
  const navigate = useNavigate({ from: "/monitors/$monitorId/" });
  const figure = search.figure ?? "value";
  const spanDays = search.span === "24h" ? 1 : 7;
  const tab = search.tab ?? "main";
  // A pick is a view of this page, not a step to go Back through, so it replaces the entry.
  const setSearch = (next: z.input<typeof overviewSearchSchema>) => {
    // A failed navigation renders in the route's error component.
    void navigate({ search: (previous) => ({ ...previous, ...next }), replace: true });
  };
  const writes = useMonitorWrites(monitor.id);

  // Changes are read with the page, so the Runs tab opens on its rows rather than inserting them.
  const changes = useInfiniteQuery(overviewChangesOptions(monitor.id));
  const returnedChanges = changes.data?.pages.flatMap((page) => page.data.changes) ?? [];
  const rangeStartMs = nowMs - spanDays * DAY_MS;
  const shownRuns = history.filter(
    (run) => Date.parse(run.ran_at) >= rangeStartMs && Date.parse(run.ran_at) < nowMs,
  );

  // Registry units and buckets let the metric chart include non-crossing values.
  const alertUnit = alerts
    .flatMap(({ state: alertState }) => ("unit" in alertState ? [alertState.unit] : []))
    .at(0);
  const metricUnit = registryUnit ?? alertUnit ?? null;
  const { chartUnit, toChart } = chartScale(metricUnit);
  const isMatch = monitor.condition.kind === "match";
  const source = monitor.query;
  const isMetric = source.source === "metric" && !isMatch;
  const timeZone = useMetricTimeZone();
  const metricRead = useQuery({
    ...bucketsOptions(
      { range: { kind: "relative", durationMs: spanDays * DAY_MS }, compare: "off" },
      { nowMs, timeZone: timeZone ?? null },
      source.source === "metric" ? source.metric_id : "",
      {
        groupBy: monitor.group_by.length === 0 ? [""] : monitor.group_by,
        filter:
          source.source === "metric"
            ? source.filters.map(({ dimension, value }) => `${dimension}:${value}`)
            : [],
        period: "current",
        bucket: spanDays === 1 ? { count: 15, unit: "minute" } : { count: 1, unit: "hour" },
      },
    ),
    enabled: isMetric && valueName !== null && timeZone !== undefined,
    refetchInterval: 30_000,
    // 24 hours and 7 days swap the chart in place once the other span loads.
    placeholderData: keepPreviousData,
  });
  const hasAccount =
    hasAccountDimensions(monitor.group_by) ||
    shownRuns.some((run) => run.crossing.some(({ group }) => hasAccountGroup(group)));
  const accountNames = useQuotaAccountNames({ isEnabled: hasAccount });
  const metricData =
    metricRead.data === undefined || valueName === null
      ? null
      : formatMetricGroupNames(
          groupLines(metricRead.data.data, valueName, toChart),
          metricRead.data.data,
          accountNames,
        );

  // Run-derived figures retain unknown values and share the selected history span.
  const data =
    isMatch && figure === "value"
      ? matchBars(shownRuns, { startMs: rangeStartMs, endMs: nowMs })
      : runChart(shownRuns, monitor, figure, { accountNames });
  const runData =
    figure === "value" && !isMatch
      ? {
          ...data,
          series: data.series.map((series) => ({
            ...series,
            values: series.values.map((value) => (value === null ? null : toChart(value))),
          })),
        }
      : data;
  const selectedData =
    isMetric && figure === "value"
      ? (metricData ?? {
          times: [],
          bucket: { count: 1, unit: "hour", time_zone: "UTC" },
          series: [],
        })
      : runData;
  const chartData =
    isMatch && figure === "value" ? selectedData : boundedChart(selectedData, rangeStartMs, nowMs);

  const figures = OVERVIEW_FIGURES.map((id) =>
    overviewFigure(id, {
      monitor,
      shownRuns,
      isMatch,
      isMetric,
      runs,
      registry,
      metricRead,
      metricData,
      valueName,
      chartUnit,
      toChart,
      rangeStartMs,
      nowMs,
      spanDays,
    }),
  );

  // A failed refresh of the runs keeps the last good figures, each with that caveat.
  const runsWarning =
    runs.status === "error" && runs.data !== undefined
      ? {
          message: `Couldn't refresh the monitor's runs. These show its runs as of ${formatClockTime(runs.dataUpdatedAt)}.`,
          action: (
            <Button size="sm" className="mt-1.5" onClick={() => void runs.refetch()}>
              Retry
            </Button>
          ),
        }
      : null;
  const shownFigures = figures.map((one) =>
    runsWarning === null || one.status !== "measured" ? one : { ...one, warning: runsWarning },
  );

  const label = figureLabel(figure, monitor.condition.kind);
  const chartState =
    isMetric && figure === "value"
      ? metricChartStateOf({ runs, registry, metricRead, valueName, chartData })
      : chartStateOf(runs, chartData);

  // The failed runs since the last run that didn't fail, newest first.
  const lastGoodRun = history.findIndex((run) => run.status.kind === "ok");
  const failedRuns = history.slice(0, lastGoodRun === -1 ? history.length : lastGoodRun);
  // The reads the state leans on; the chart and history show their own failures.
  const failedRead = [
    statesRead,
    activity,
    ...(isMetric && registry.data !== undefined ? [registry] : []),
  ].find((read) => read.status === "error");
  const stateLabel = stateLabelOf({
    state,
    statesRead,
    activity,
    caveat: stateCaveatOf({ failedRead, state, failedRuns, monitor }),
  });

  // Table labels describe returned evidence rather than lifetime history.
  const bounds = historyBounds(history, { hasMore: runs.hasNextPage });
  const title = isMatch ? "Matches" : "Firings";
  const mainKind = isMatch ? "matches" : "firings";
  const historyKind = tab === "runs" ? "runs" : mainKind;
  const conditionThresholds =
    monitor.condition.kind === "threshold" ? monitor.condition.thresholds : null;
  const chartSub = chartSubOf(figure, { isMatch, isMetric, spanDays });
  const thresholds: ChartThreshold[] =
    figure === "value" && conditionThresholds !== null
      ? SEVERITIES.flatMap((severity) => {
          const threshold = conditionThresholds[severity];
          if (threshold === null) return [];
          const text = `${SEVERITY_LABELS[severity]} ${valueText(threshold.value, metricUnit)}`;
          return [{ level: severity, value: toChart(threshold.value), label: text }];
        })
      : [];
  // Each episode the alerts endpoint returns shades the value chart over the time it fired.
  const firings: FiringSpan[] =
    figure === "value"
      ? alerts.flatMap(({ state: alertState }) => {
          if (alertState.kind === "firing") {
            const startMs = Date.parse(alertState.fired_at);
            return [{ startMs, endMs: nowMs, level: alertState.severity }];
          }
          if (alertState.kind === "resolved") {
            const startMs = Date.parse(alertState.fired_at);
            const endMs = Date.parse(alertState.resolved_at);
            return [{ startMs, endMs, level: alertState.severity }];
          }
          return [];
        })
      : [];
  // The rows the taller of the two history tabs shows, at most a page and its "Show all" row, so
  // switching tabs moves nothing under them.
  const shownRows = (count: number) => (count > 10 ? 11 : count);
  const historyRows = Math.max(
    shownRows(
      isMatch
        ? observedKeys(history).length
        : alerts.filter((alert) => "alert_id" in alert.state).length,
    ),
    shownRows(history.length + returnedChanges.length),
  );
  const historyState: PanelState =
    tab === "runs"
      ? queryPanelState(runs, null)
      : queryPanelState(isMatch ? runs : statesRead, null);
  return (
    <main className="flex min-w-0 flex-col section-gap page-grid">
      <MonitorCrumbs
        title={monitor.name}
        crumbs={[
          <>
            <TruncatedText>{monitor.name}</TruncatedText>
            {stateLabel}
          </>,
        ]}
      />
      <MonitorControls monitor={monitor} state={state} writes={writes} />
      <div className="flex min-w-0 flex-col section-gap min-[1101px]:flex-row">
        <div className="flex min-w-0 flex-1 flex-col section-gap">
          <FigureTabs
            label="Monitor figures"
            figures={shownFigures}
            selectedId={figure}
            onSelect={(id) => {
              const next = OVERVIEW_FIGURES.find((candidate) => candidate === id);
              if (next !== undefined) setSearch({ figure: next === "value" ? undefined : next });
            }}
          >
            {/* The selected figure's head, as a panel head: its name, what it plots, and its span. */}
            <div className="-mx-5 -mt-3 mb-3 section-head">
              <h2 className="section-title">{label}</h2>
              <span className="min-w-0 truncate text-xs text-muted-foreground">{chartSub}</span>
              <ToggleGroup
                variant="segmented"
                aria-label="History range"
                className="ml-auto"
                value={[String(spanDays)]}
                onValueChange={([value]) => {
                  if (value === "1") setSearch({ span: "24h" });
                  else if (value === "7") setSearch({ span: undefined });
                }}
              >
                <ToggleGroupItem value="1">24 h</ToggleGroupItem>
                <ToggleGroupItem value="7">7 days</ToggleGroupItem>
              </ToggleGroup>
            </div>
            <div className={CHART_SPACE}>
              {isMatch && figure === "value" ? (
                <StackedTimeChart
                  state={
                    chartState.status === "success"
                      ? { status: "success", data: { ...chartData, totalSplit: null } }
                      : chartState
                  }
                  label={label}
                  emptyMessage="No successful matching run was returned in this range."
                  unit="count"
                  colorBy="accent"
                  shape="bars"
                  size="hero"
                />
              ) : (
                <TimeSeriesChart
                  state={withLatest(chartState)}
                  label={label}
                  emptyMessage="No reported value was returned in this range."
                  unit={figureUnit(figure, chartUnit)}
                  // The measure in cobalt; a split into groups in greys, so its lines tell apart.
                  colorBy={chartData.series.length > 1 ? "neutral" : "accent"}
                  size="hero"
                  lines="straight"
                  thresholds={thresholds}
                  firings={firings}
                  legend="values"
                />
              )}
            </div>
          </FigureTabs>
          {/* A card as the shared Panel draws one, so matte drops it with the rest. */}
          <div className="min-w-0 overflow-clip bg-card">
            <Tabs
              spacing="flush"
              value={tab}
              onValueChange={(value) => {
                const next = HISTORY_TABS.find((candidate) => candidate === value);
                if (next !== undefined) setSearch({ tab: next === "main" ? undefined : next });
              }}
            >
              {/* The tabs' own 8px inset puts the first label on the cards' 20px edge. */}
              <header className="section-head pl-3">
                <TabsList aria-label="Monitor history">
                  <TabsTrigger value="main">{title}</TabsTrigger>
                  <TabsTrigger value="runs">Runs</TabsTrigger>
                </TabsList>
                {isMatch && tab !== "runs" && (
                  <InfoTip label="About matches">
                    First and last observed count only the successful runs listed. A built-in match
                    monitor keeps every column of the first rows each run returned, for the days it
                    keeps runs, and a purge removes those of the sessions it touches; a monitor of
                    your own SQL keeps only each match&apos;s key.
                  </InfoTip>
                )}
                {changes.status === "error" && (
                  <RefreshWarning
                    failure={{ ...failedPanel(changes), message: "Changes didn't load." }}
                    means="The history lists runs only, and its track marks no changes."
                  />
                )}
              </header>
              {/* The run log's whole 7 days, as the tables under it list, whatever span the chart
                  shows; so the chart's span switch moves nothing here. */}
              <MonitorHistoryTrack
                runs={history}
                changes={returnedChanges}
                alerts={alerts}
                startMs={nowMs - 7 * DAY_MS}
                endMs={nowMs}
              />
              <HistoryBody state={historyState} minRows={historyRows}>
                <OverviewHistory
                  monitorId={monitor.id}
                  kind={historyKind}
                  runs={history}
                  changes={returnedChanges}
                  alerts={alerts}
                />
              </HistoryBody>
              <footer className="flex min-h-11 flex-wrap items-center gap-3 px-5 py-2 text-xs text-muted-foreground">
                <span>{!runs.isPending && bounds}</span>
                {runs.hasNextPage && (
                  <Button
                    loading={runs.isFetchingNextPage}
                    onClick={() => {
                      // The history panel reports a failed page read.
                      void runs.fetchNextPage();
                    }}
                  >
                    Load older runs
                  </Button>
                )}
                {tab === "runs" && changes.hasNextPage && (
                  <Button
                    loading={changes.isFetchingNextPage}
                    onClick={() => {
                      // The history panel reports a failed change-page read.
                      void changes.fetchNextPage();
                    }}
                  >
                    Load older changes
                  </Button>
                )}
              </footer>
            </Tabs>
          </div>
        </div>
        <div className="min-w-0 shrink-0 min-[1101px]:sticky min-[1101px]:top-top-bar min-[1101px]:w-88 min-[1101px]:grow-0">
          <MonitorFacts
            monitor={monitor}
            stateLabel={stateLabel}
            unit={metricUnit}
            lastRun={history[0]}
            nextRunAt={runs.data?.pages[0]?.data.next_run_at ?? null}
            nowMs={nowMs}
            range={{ startMs: rangeStartMs, durationMs: spanDays * DAY_MS }}
          />
        </div>
      </div>
    </main>
  );
}

// Four mouse rows or three touch rows below the hero. Longer keys scroll in place so
// the history stays put when the groups arrive or the reader switches figures.
const CHART_SPACE =
  "min-h-77 sm:min-h-89 pointer-coarse:min-h-86 pointer-coarse:sm:min-h-98 [&_ul]:max-h-25 [&_ul]:overflow-y-auto [&_ul]:overscroll-contain pointer-coarse:[&_ul]:max-h-34";

/**
 * The page while the monitor loads, in its loaded layout: the figure tiles, the chart's title row
 * and empty axes and the history beside the overview, so nothing moves when it lands.
 */
function OverviewSkeleton() {
  return (
    <main className="flex min-w-0 flex-col section-gap page-grid">
      <MonitorCrumbs
        title="Monitor"
        crumbs={[<InlineSkeleton key="name" className="h-3 w-32" />]}
      />
      <output className="flex min-w-0 flex-col section-gap min-[1101px]:flex-row">
        <span className="sr-only">Loading the monitor</span>
        <div aria-hidden="true" className="flex min-w-0 flex-1 flex-col section-gap">
          <div className="bg-card">
            <div className="grid auto-rows-25 grid-cols-2 min-[1280px]:grid-cols-4">
              {["value", "groups", "duration", "rows"].map((tile) => (
                // The label's and the number's bars centred where the loaded tile's glyphs sit.
                <div key={tile} className="flex flex-col gap-3 px-5 pt-5">
                  <Skeleton className="h-3 w-20" />
                  <Skeleton className="h-6 w-24" />
                </div>
              ))}
            </div>
            <div className="section-head">
              <Skeleton className="h-3 w-28" />
            </div>
            <div className="px-5 pt-3 pb-4">
              <div className={CHART_SPACE}>
                <TimeSeriesChart
                  legend="values"
                  state={{ status: "pending" }}
                  label="The monitor's value"
                  emptyMessage=""
                  unit="count"
                  colorBy="neutral"
                  size="hero"
                />
                {/* A per-group legend usually wraps to three lines. */}
                <Skeleton className="mt-2 h-3 w-3/5" />
                <Skeleton className="mt-2 h-3 w-2/5" />
              </div>
            </div>
          </div>
          <div className="bg-card">
            <div className="section-head">
              <Skeleton className="h-3 w-24" />
            </div>
            {/* The history track's rows, the firings table, then the footer's line. */}
            <TableSkeleton rows={6} />
            <div className="h-12" />
          </div>
        </div>
        <div className="min-w-0 shrink-0 bg-card min-[1101px]:w-88">
          <div className="section-head">
            <Skeleton className="h-3 w-20" />
          </div>
          <div className="pt-3">
            <SkeletonRows rows={8} />
          </div>
        </div>
      </output>
    </main>
  );
}

/**
 * The history panel's body: its rows, or the pending, empty or failed state standing in for them.
 * Loaded, it keeps the height of a `minRows`-row table and its header.
 */
function HistoryBody({
  state,
  minRows,
  children,
}: {
  state: PanelState;
  minRows: number;
  children: ReactNode;
}) {
  const heightStyle: MinHeightStyle = { "--h": `${String((minRows + 1) * 32)}px` };
  switch (state.status) {
    case "success":
    case "stale":
      // Rows and the header are 32px each (web/DESIGN.md "Spacing and density").
      return (
        <div className="min-h-(--h) min-w-0" style={heightStyle}>
          {children}
        </div>
      );
    case "pending":
      return (
        <output className="block">
          <span className="sr-only">Loading the monitor's history</span>
          <TableSkeleton rows={Math.max(3, minRows)} />
        </output>
      );
    case "empty":
      return <p className="px-6 py-12 text-center text-muted-foreground">{state.message}</p>;
    case "error":
      return (
        <>
          <PanelError
            message={state.message}
            detail={state.detail ?? null}
            lastGoodTime={state.lastGoodTime}
            onRetry={state.onRetry}
          />
          {state.lastGoodTime !== null && children}
        </>
      );
    default: {
      const unknown: never = state;
      throw new Error(`cannot render history state ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * The overview's writes to its monitor, which the header's controls and the snooze banner share;
 * each re-reads what the change moves.
 */
function useMonitorWrites(monitorId: string) {
  const queryClient = useQueryClient();
  const refetch = () =>
    Promise.all([
      invalidateMonitorReads(queryClient),
      queryClient.invalidateQueries({ queryKey: getListRunsQueryKey(monitorId) }),
      queryClient.invalidateQueries({ queryKey: getListChangesQueryKey(monitorId) }),
    ]);
  return {
    patch: usePatchMonitor({ mutation: { onSuccess: refetch } }),
    snooze: usePatchMonitor({ mutation: { onSuccess: refetch } }),
    reset: useResetMonitor({ mutation: { onSuccess: refetch } }),
    duplicate: useCreateMonitor({ mutation: { onSuccess: refetch } }),
  };
}

interface MonitorControlsProps {
  monitor: MonitorOutput;
  state: MonitorState;
  writes: ReturnType<typeof useMonitorWrites>;
}

function MonitorControls({
  monitor,
  state,
  writes: { patch, snooze, reset, duplicate },
}: MonitorControlsProps) {
  const navigate = useNavigate({ from: "/monitors/$monitorId/" });
  const monitors = useListMonitors();
  const [customUntil, setCustomUntil] = useState<string | null>(null);
  const [customError, setCustomError] = useState<string | null>(null);
  const isCompact = useIsBelow("md");
  const isSaving = patch.isPending || reset.isPending || duplicate.isPending || snooze.isPending;
  const closeCustom = () => {
    setCustomUntil(null);
    setCustomError(null);
    snooze.reset();
  };
  const error = patch.error ?? reset.error ?? duplicate.error;
  const snoozeLabel = state.kind === "snoozed" ? "Snoozed" : "Snooze";
  const isEnabled =
    (patch.isPending && patch.variables.monitorId === monitor.id
      ? patch.variables.data.is_enabled
      : undefined) ?? monitor.is_enabled;
  return (
    <>
      {error !== null && (
        <span role="alert" className="px-5 py-2 text-xs wrap-anywhere text-critical">
          Couldn't save: {problemText(error.info) ?? "the scry API didn't answer"}
        </span>
      )}
      <HeaderActions>
        <DropdownMenu>
          <DropdownMenuTrigger
            disabled={isSaving}
            render={
              <Button size="icon-phone" aria-label={snoozeLabel}>
                <BellOffIcon aria-hidden="true" data-icon="inline-start" />
                <span className="max-sm:hidden">{snoozeLabel}</span>
                <ChevronDownIcon
                  className="max-sm:hidden"
                  aria-hidden="true"
                  data-icon="inline-end"
                />
              </Button>
            }
          />
          <DropdownMenuContent align="end">
            <DropdownMenuGroup>
              {state.kind !== "snoozed" &&
                SNOOZE_DURATIONS.map(({ label, durationMs }) => (
                  <DropdownMenuItem
                    key={label}
                    onClick={() => {
                      patch.mutate({
                        monitorId: monitor.id,
                        data: { disabled_until: snoozeEnd(durationMs) },
                      });
                    }}
                  >
                    Snooze for {label}
                  </DropdownMenuItem>
                ))}
              <DropdownMenuItem
                onClick={() => {
                  setCustomUntil("");
                  setCustomError(null);
                }}
              >
                Snooze until…
              </DropdownMenuItem>
              {state.kind === "snoozed" && (
                <DropdownMenuItem
                  onClick={() => {
                    patch.mutate({ monitorId: monitor.id, data: { disabled_until: null } });
                  }}
                >
                  Wake now
                </DropdownMenuItem>
              )}
              {monitor.origin.kind === "builtin" && monitor.origin.is_edited && (
                <DropdownMenuItem
                  onClick={() => {
                    reset.mutate({ monitorId: monitor.id });
                  }}
                >
                  Reset to default
                </DropdownMenuItem>
              )}
            </DropdownMenuGroup>
          </DropdownMenuContent>
        </DropdownMenu>
        {/* A button-shaped box around the switch and its state; only the switch takes the click. */}
        <span className={buttonVariants({ className: "gap-2 after:hidden max-sm:px-1.5" })}>
          <Switch
            aria-label={`${monitor.name} runs`}
            checked={isEnabled}
            aria-busy={isSaving || undefined}
            disabled={isSaving}
            onCheckedChange={(checked) => {
              patch.mutate({ monitorId: monitor.id, data: { is_enabled: checked } });
            }}
          />
          <span aria-hidden="true" className="max-sm:hidden">
            {isEnabled ? "On" : "Off"}
          </span>
        </span>
        <Button
          size={isCompact ? "icon" : "default"}
          loading={duplicate.isPending}
          disabled={isSaving || monitors.data === undefined}
          onClick={() => {
            const names = new Set((monitors.data?.data.monitors ?? []).map(({ name }) => name));
            duplicate.mutate(
              { data: copyRequest(NewMonitor.parse(monitor), names) },
              {
                onSuccess: ({ data }) => {
                  // A failed navigation renders in the route's error component.
                  void navigate({
                    to: "/monitors/$monitorId/edit",
                    params: { monitorId: data.id },
                  });
                },
              },
            );
          }}
        >
          <CopyIcon aria-hidden="true" data-icon="inline-start" />
          <span className="max-md:sr-only">Duplicate</span>
        </Button>
        <Link
          from="/monitors/$monitorId/"
          to="/monitors/$monitorId/edit"
          params={{ monitorId: monitor.id }}
          aria-label="Edit"
          className={buttonVariants({ size: "icon-phone", variant: "primary" })}
        >
          <PencilIcon aria-hidden="true" data-icon="inline-start" />
          <span className="max-sm:sr-only">Edit</span>
        </Link>
      </HeaderActions>
      {customUntil !== null && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !snooze.isPending) closeCustom();
          }}
        >
          <DialogContent>
            <DialogTitle>Snooze until</DialogTitle>
            <form
              className="flex min-w-0 flex-wrap items-center justify-end gap-2"
              onSubmit={(event) => {
                event.preventDefault();
                const atMs = Date.parse(customUntil);
                if (!Number.isFinite(atMs) || atMs <= Date.now()) {
                  setCustomError("Choose a future time.");
                  return;
                }
                snooze.mutate(
                  { monitorId: monitor.id, data: { disabled_until: new Date(atMs).toISOString() } },
                  { onSuccess: closeCustom },
                );
              }}
            >
              <Input
                className="min-w-0 basis-full"
                aria-label="Snooze until, local time"
                type="datetime-local"
                required
                disabled={snooze.isPending}
                value={customUntil}
                onChange={(event) => {
                  setCustomUntil(event.target.value);
                  setCustomError(null);
                }}
              />
              <Button type="submit" loading={isSaving}>
                Snooze
              </Button>
              <Button type="button" disabled={snooze.isPending} onClick={closeCustom}>
                Cancel
              </Button>
              {snooze.error !== null && (
                <span role="alert" className="basis-full text-xs text-critical">
                  Couldn't save: {problemText(snooze.error.info) ?? "the scry API didn't answer"}
                </span>
              )}
              {customError !== null && (
                <span role="alert" className="basis-full text-xs text-critical">
                  {customError}
                </span>
              )}
            </form>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}

function historyBounds(
  runs: readonly MonitorRunOutput[],
  { hasMore }: { hasMore: boolean },
): string {
  if (runs.length === 0) return "No runs returned. The run log is retained for seven days.";
  const newest = runs[0];
  const oldest = runs[runs.length - 1];
  if (newest === undefined || oldest === undefined) return NO_VALUE;
  return `${formatCount(runs.length)} returned runs, ${formatAxisMoment(Date.parse(oldest.ran_at), 7 * DAY_MS)} to ${formatAxisMoment(Date.parse(newest.ran_at), 7 * DAY_MS)}. ${hasMore ? "More retained runs are available." : "End of returned history."} The run log is retained for seven days.`;
}

/** `state`'s series, each with its latest reading as the value its legend shows. */
function withLatest(state: ChartState<TimeSeriesData>): ChartState<TimeSeriesData> {
  if (state.status !== "success") return state;
  const series = state.data.series.map((line) => {
    const latest = presentValues(line.values).at(-1);
    return latest === undefined ? line : { ...line, overall: latest };
  });
  return { status: "success", data: { ...state.data, series } };
}

function chartStateOf(
  runs: OverviewContentProps["runs"],
  data: TimeSeriesData,
): ChartState<TimeSeriesData> {
  switch (runs.status) {
    case "pending":
      return { status: "pending" };
    case "error":
      if (runs.data === undefined)
        return {
          status: "error",
          message: "Couldn't read the monitor's runs.",
          onRetry: () => {
            // The chart's error state reports a failed retry.
            void runs.refetch();
          },
        };
      return { status: "success", data };
    case "success":
      return { status: "success", data };
    default: {
      const unknown: never = runs;
      throw new Error(`cannot choose run chart state ${String(unknown)}`);
    }
  }
}

/** The chart's state for a metric monitor's value, which also waits on the metric registry. */
function metricChartStateOf({
  runs,
  registry,
  metricRead,
  valueName,
  chartData,
}: {
  runs: OverviewContentProps["runs"];
  registry: OverviewContentProps["registry"];
  metricRead: MetricQuery;
  valueName: string | null;
  chartData: TimeSeriesData;
}): ChartState<TimeSeriesData> {
  // Missing registry evidence is a failed read, rather than an absent metric value.
  switch (registry.status) {
    case "pending":
      return { status: "pending" };
    case "error":
      if (registry.data === undefined) {
        return {
          status: "error",
          message: "Couldn't read the metric registry.",
          onRetry: () => {
            // The chart's error state reports a failed retry.
            void registry.refetch();
          },
        };
      }
      return valueName === null
        ? chartStateOf(runs, chartData)
        : metricChartState(metricRead, () => chartData);
    case "success":
      return valueName === null
        ? chartStateOf(runs, chartData)
        : metricChartState(metricRead, () => chartData);
    default: {
      const unknown: never = registry;
      throw new Error(`cannot choose metric chart state ${String(unknown)}`);
    }
  }
}

/** What the state means for the figures, as a warning after its label (web/DESIGN.md "Hover cards"): a failed read of it, a failing query and its fix, or a metric no feature registers; null when none applies. */
function stateCaveatOf({
  failedRead,
  state,
  failedRuns,
  monitor,
}: {
  failedRead: Parameters<typeof failedPanel>[0] | undefined;
  state: MonitorState;
  failedRuns: readonly MonitorRunOutput[];
  monitor: MonitorOutput;
}): ReactNode {
  if (failedRead !== undefined) {
    return (
      <RefreshWarning failure={failedPanel(failedRead)} means="The state may be out of date." />
    );
  }
  if (state.kind === "failed" && failedRuns.length > 0) {
    const [newestFailed] = failedRuns;
    const error =
      newestFailed !== undefined && "error" in newestFailed.status
        ? ` ${newestFailed.status.error}`
        : "";
    return (
      <WarningTip
        message={`The query failed on the last ${failedRuns.length === 1 ? "run" : `${formatCount(failedRuns.length)} runs`}, so the figures stop at the last run that worked.${error}`}
        action={
          <Link
            from="/monitors/$monitorId/"
            to="/monitors/$monitorId/edit"
            params={{ monitorId: monitor.id }}
            className={buttonVariants({ size: "sm", className: "mt-1.5" })}
          >
            <PencilIcon aria-hidden="true" data-icon="inline-start" />
            Fix the query
          </Link>
        }
      />
    );
  }
  if (state.kind === "waiting" && monitor.query.source === "metric") {
    return (
      <WarningTip
        message={`No feature registers ${monitor.query.metric_id} yet, so each run returns no data.`}
      />
    );
  }
  return null;
}

/** The monitor's state beside its name: its label, or why there is none yet, then its `caveat`. */
function stateLabelOf({
  state,
  statesRead,
  activity,
  caveat,
}: {
  state: MonitorState;
  statesRead: OverviewContentProps["statesRead"];
  activity: OverviewContentProps["activity"];
  caveat: ReactNode;
}): ReactNode {
  let label = <MonitorStateLabel state={state} />;
  if (statesRead.status === "error" || activity.status === "error") {
    // The warning after it carries the why, so the label itself stays plain.
    label = <span className="text-xs text-muted-foreground">State unavailable</span>;
  } else if (statesRead.status === "pending" || activity.status === "pending") {
    label = (
      <output>
        <span className="sr-only">Loading the state</span>
        <InlineSkeleton className="h-3 w-14" />
      </output>
    );
  }
  if (caveat === null) return label;
  return (
    <span className="inline-flex min-w-0 items-center gap-0.5">
      {label}
      {caveat}
    </span>
  );
}

/** The chart's unit and sampling under its title; the chart labels its own threshold lines. */
function chartSubOf(
  figure: OverviewFigure,
  { isMatch, isMetric, spanDays }: { isMatch: boolean; isMetric: boolean; spanDays: number },
): string {
  if (figure !== "value") return "per run";
  if (isMatch) return "keys per 6 h";
  if (isMetric) return `per group, ${spanDays === 1 ? "every 15 min" : "hourly"}`;
  return "crossing values only";
}
