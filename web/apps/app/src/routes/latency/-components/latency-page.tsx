import type { MetricResponseOutput } from "@scry/api/model";
import { skipToken, useQuery, useQueryClient } from "@tanstack/react-query";
import { getRouteApi } from "@tanstack/react-router";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import { HistoryImportNotice } from "#/components/history-import-notice";
import { HeaderActions, HeaderCrumbs } from "#/components/shell/header-slots";
import { FigureTabs } from "#/components/charts/figure-tabs";
import type { Figure } from "#/components/charts/figure-tabs";
import { HarnessFilter } from "#/components/harness-filter";
import { ChangeMarksTip } from "#/components/change-marks-tip";
import { useChangeMarks } from "#/lib/change-marks";
import type { Harness } from "#/lib/harness";
import { formatValue } from "#/components/charts/format";
import type { TimeSeriesData } from "#/components/charts/options";
import { bucketTotals, sumOf } from "#/components/charts/series";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import { Button } from "#/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { ContextNumber } from "#/components/ui/context-number";
import { cn } from "cn";
import { InlineSkeleton } from "#/components/ui/skeleton";
import { useHasShown } from "#/lib/has-shown";
import { useIsBelow, useIsPhone } from "#/lib/breakpoints";
import { dimensionOf } from "#/lib/metric-pages";
import {
  bucketedTimes,
  chartState,
  harnessLines,
  pointValue,
  useMetricRead,
  withComparedGap,
} from "#/lib/metric-reads";
import type { MetricOptions, MetricQuery, ReadAt } from "#/lib/metric-reads";
import { failureOf } from "#/lib/refresh-failure";
import { runningCountText, runningSessionsOptions } from "#/lib/running-sessions";
import { COMPARE_NAMES, inRangePhrase, useTimeWindow } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import { browserTimeZone, useMetricTimeZone } from "#/lib/time-zone";
import { ChartTitleRow } from "#/components/charts/chart-title-row";
import { ErrorsPanel } from "./errors-panel";
import {
  FIGURES,
  MEASURE_NAMES,
  chartYTitle,
  comparedGaps,
  coverageOf,
  figureGap,
  figureOf,
  figureTitle,
  totalOf,
} from "./latency-data";
import type { FigureRead } from "./latency-data";
import {
  FIGURE_IDS,
  MEASURES,
  OPENING_FIGURE_ID,
  OPENING_PERCENTILE_VIEW,
  latencyPageOptions,
  liveOptions,
  readList,
  addsUp,
} from "./latency-queries";
import type {
  ComparedFigureReads,
  LatencyReads,
  LiveReads,
  Measure,
  FigureId,
  PercentileView,
} from "./latency-queries";
import { ModelPanel } from "./model-panel";
import { PercentilesPanel } from "./percentiles-panel";
import { TurnsPanel } from "./turns-panel";

const latencyRoute = getRouteApi("/latency/");

function useFigureQueries(
  options: ComparedFigureReads<MetricOptions>,
  {
    isPicked,
    isWhole,
    byHarness = false,
  }: { isPicked: boolean; isWhole: boolean; byHarness?: boolean },
): ComparedFigureReads<MetricQuery> {
  return {
    total: useMetricRead(options.total),
    previousTotal: useMetricRead(options.previousTotal),
    buckets: useMetricRead(options.buckets, { enabled: !isWhole || isPicked || byHarness }),
    // Only one comparison line is drawn, in the same units and grouping as the current one.
    previousBuckets: useMetricRead(options.previousBuckets, { enabled: isPicked && !isWhole }),
    allBuckets: useMetricRead(options.allBuckets, { enabled: isWhole }),
    previousAllBuckets: useMetricRead(options.previousAllBuckets, { enabled: isPicked && isWhole }),
  };
}

/** The hero's answers besides the one its state follows (`heroLines`). */
interface HeroAnswers {
  /** The figure's lines per harness, the parts; undefined until they load. */
  readonly harnesses: MetricResponseOutput | undefined;
  /** The compared period's answer of the same shape as the drawn one; undefined without. */
  readonly previous: MetricResponseOutput | undefined;
  /** The measure's percentiles per harness over the range, each listed part's overall. */
  readonly harnessTotals: MetricResponseOutput | undefined;
}

/**
 * Counts stack by harness under the total. Percentiles and rates show one line across all
 * calls with each harness listed in the key. The comparison period is dashed.
 */
function heroLines(
  drawn: MetricResponseOutput,
  { harnesses, previous, harnessTotals }: HeroAnswers,
  figure: (typeof FIGURES)[FigureId],
  { shown, comparedName }: { shown: Figure | undefined; comparedName: string | null },
): TimeSeriesData {
  const isStacked = addsUp(figure.reads);
  const { times, bucket } = bucketedTimes(drawn);
  // A count's whole adds its harnesses up; any other's is its one line over every call.
  const wholeOf = (response: MetricResponseOutput) => {
    if (isStacked) {
      const lines = harnessLines(response, figure.value).series.map((line) => line.values);
      return bucketTotals(lines, times.length);
    }
    const points = response.series[0]?.points ?? [];
    return times.map((_, index) => pointValue(response, points[index], figure.value));
  };
  const overallOf = (harness: string, values: ReadonlyArray<number | null>) => {
    if (isStacked) return { overall: sumOf(values) };
    const series = harnessTotals?.series.find(
      (candidate) => (dimensionOf(harnessTotals, candidate, "harness") ?? "") === harness,
    );
    const overall =
      harnessTotals === undefined || series === undefined || figure.reads !== "measure"
        ? null
        : pointValue(harnessTotals, series.points[0], figure.value);
    return overall === null ? {} : { overall };
  };
  const parts = (isStacked ? drawn : harnesses) ?? null;
  const measured = shown?.status === "measured" ? shown : null;
  const series =
    parts === null
      ? []
      : harnessLines(parts, figure.value).series.map((part) => ({
          ...part,
          ...overallOf(part.id, part.values),
        }));
  return {
    times,
    bucket,
    series,
    total: {
      line: {
        id: "total",
        name: isStacked ? "Total" : "All calls",
        values: wholeOf(drawn),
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
      // The panel below compares percentile lines. Keep the headline on all calls.
      parts: isStacked ? "stacked" : "listed",
    },
  };
}

/**
 * The parts of the page the reader has viewed: the picked figure's read, the percentiles panel's
 * chart, and whether each panel below the fold has shown on screen.
 */
interface ViewedParts {
  readonly pickedRead: FigureRead;
  readonly percentileView: PercentileView;
  readonly hasHarnessChange: boolean;
  readonly hasModelsShown: boolean;
  readonly hasTurnsShown: boolean;
  readonly hasErrorsShown: boolean;
}

/**
 * Each query the Latency page reads, named for what it answers; a part the reader hasn't viewed yet
 * doesn't fetch.
 */
function useLatencyQueries(
  timeWindow: TimeWindow,
  measure: Measure,
  at: ReadAt,
  {
    pickedRead,
    percentileView,
    hasHarnessChange,
    hasModelsShown,
    hasTurnsShown,
    hasErrorsShown,
  }: ViewedParts,
  harness: Harness | undefined,
): LatencyReads<MetricQuery> {
  const client = useQueryClient();
  const options = latencyPageOptions(timeWindow, measure, at, { harness });
  const { figures } = options;
  const request = useMetricRead(options.models.request, { enabled: hasModelsShown });
  const ttft = useMetricRead(options.models.ttft, { enabled: hasModelsShown });
  const current = measure === "request" ? request : ttft;
  return {
    figures: {
      measure: useFigureQueries(figures.measure, {
        isPicked: pickedRead === "measure",
        isWhole: !addsUp("measure"),
        byHarness: percentileView === "harness",
      }),
      throughput: useFigureQueries(figures.throughput, {
        isPicked: pickedRead === "throughput",
        isWhole: !addsUp("throughput"),
      }),
      errors: useFigureQueries(figures.errors, {
        isPicked: pickedRead === "errors",
        isWhole: !addsUp("errors"),
      }),
      calls: useFigureQueries(figures.calls, {
        isPicked: pickedRead === "calls",
        isWhole: !addsUp("calls"),
      }),
    },
    harnesses: useMetricRead(options.harnesses),
    previousHarnesses: useQuery({
      ...options.previousHarnesses,
      enabled: hasHarnessChange && at.timeZone !== null,
    }),
    models: {
      request,
      ttft,
      previousMeasure: useQuery({
        ...options.models.previousMeasure,
        enabled: hasModelsShown && options.models.previousMeasure.queryFn !== skipToken,
        meta: {
          currentKey: options.models[measure].queryKey,
          compare: timeWindow.compare,
          timeZone: at.timeZone,
          ...(harness === undefined ? {} : { harness }),
        },
        placeholderData: (baseline, previous) => {
          if (!current.isPlaceholderData || previous?.state.status !== "success") return undefined;
          // The current query key omits the comparison and the zone that shifts its dates.
          const meta = previous.meta;
          if (
            meta?.["compare"] !== timeWindow.compare ||
            meta["timeZone"] !== at.timeZone ||
            meta["harness"] !== harness
          ) {
            return undefined;
          }
          // Rapid range changes can leave the two placeholders from different windows.
          const key = meta["currentKey"];
          return Array.isArray(key) && client.getQueryData(key) === current.data
            ? baseline
            : undefined;
        },
      }),
      throughput: useMetricRead(options.models.throughput, { enabled: hasModelsShown }),
      coverage: useMetricRead(options.models.coverage, { enabled: hasModelsShown }),
      slow: useMetricRead(options.models.slow, { enabled: hasModelsShown }),
    },
    turns: {
      buckets: useMetricRead(options.turns.buckets, { enabled: hasTurnsShown }),
      duration: useMetricRead(options.turns.duration, { enabled: hasTurnsShown }),
      ttft: useMetricRead(options.turns.ttft, {
        enabled: hasTurnsShown && harness !== "grok-build",
      }),
    },
    errors: {
      attempts: useMetricRead(options.errors.attempts, { enabled: hasErrorsShown }),
    },
  };
}

/**
 * The figures' live reading at their title row's right: "p50 10.3 s over the last hour, 67 calls",
 * then how many sessions run now; a placeholder while it loads, or why it couldn't load with a
 * retry. After a failed refresh its numbers grey out, as the figures do.
 */
function LastHourContext({
  reads,
  runningCount,
  isStale,
}: {
  reads: LiveReads<MetricQuery>;
  runningCount: string | null;
  isStale: boolean;
}) {
  const measure = reads.measure.data?.data;
  const calls = reads.calls.data?.data;
  if (measure === undefined || calls === undefined) {
    const failure = failureOf([reads.measure, reads.calls]);
    return failure === null ? (
      <InlineSkeleton className="h-3 w-56" />
    ) : (
      <span className="flex min-w-0 items-center justify-end gap-2">
        <span className="truncate">The last hour couldn&apos;t load: {failure.message}</span>
        <Button size="xs" onClick={failure.onRetry}>
          Retry
        </Button>
      </span>
    );
  }
  const p50 = totalOf("p50", measure);
  const count = formatValue(totalOf("calls", calls) ?? 0, "count");
  return (
    <span data-stale={isStale || undefined} className="group/context">
      {p50 === null ? (
        <>
          No timed calls over the last hour, <ContextNumber>{count}</ContextNumber> calls
        </>
      ) : (
        <>
          p50 <ContextNumber>{formatValue(p50, "ms")}</ContextNumber> over the last hour,{" "}
          <ContextNumber>{count}</ContextNumber> calls
        </>
      )}
      <span className="ml-2.5 inline-flex min-w-20 items-center gap-1.5">
        {runningCount !== null && (
          <>
            <span className="sr-only">, </span>
            {/* Healthy, idle and stale are quiet: the dot takes color only while sessions run. */}
            <span
              aria-hidden="true"
              className={cn(
                "size-1.5 rounded-full",
                runningCount === "0" || isStale ? "bg-fg-3" : "bg-primary",
              )}
            />
            <ContextNumber>{runningCount}</ContextNumber>
            <span className="sr-only"> sessions</span>
            {" running"}
          </>
        )}
      </span>
    </span>
  );
}

/** The measure for call percentiles across the figures, harnesses and models. */
function MeasureToken({
  measure,
  onMeasure,
}: {
  measure: Measure;
  onMeasure: (measure: Measure) => void;
}) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <Button aria-label={`Measure: ${MEASURE_NAMES[measure]}`}>
            {MEASURE_NAMES[measure]}
            <ChevronDownIcon aria-hidden="true" data-icon="inline-end" />
          </Button>
        }
      />
      <DropdownMenuContent className="min-w-44">
        <DropdownMenuRadioGroup
          value={measure}
          onValueChange={(next: string) => {
            const option = MEASURES.find((candidate) => candidate === next);
            if (option !== undefined) onMeasure(option);
          }}
        >
          {MEASURES.map((option) => (
            <DropdownMenuRadioItem key={option} value={option}>
              {MEASURE_NAMES[option]}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/** Show recorded turn timings even when the harness doesn't export individual requests. */
export function LatencyPage() {
  const { harness } = latencyRoute.useSearch();
  return harness === "grok-build" ? <GrokBuildLatency /> : <CallLatency />;
}

function GrokBuildLatency() {
  const { measure } = latencyRoute.useSearch();
  const navigate = latencyRoute.useNavigate();
  const { nowMs } = latencyRoute.useLoaderData();
  const timeWindow = useTimeWindow();
  const timeZone = useMetricTimeZone();
  const isNarrow = useIsBelow("lg");
  const options = latencyPageOptions(
    timeWindow,
    measure,
    { nowMs, timeZone: timeZone ?? null },
    { harness: "grok-build" },
  );
  const calls = useMetricRead(options.figures.calls.total);
  const errors = useMetricRead(options.figures.errors.total);
  const previousCalls = useMetricRead(options.figures.calls.previousTotal);
  const previousErrors = useMetricRead(options.figures.errors.previousTotal);
  const coverage =
    timeWindow.compare === "off" ? [calls, errors] : [calls, errors, previousCalls, previousErrors];
  const turns = {
    duration: useMetricRead(options.turns.duration),
    buckets: useMetricRead(options.turns.buckets),
    ttft: null,
  };

  // A failed coverage read isn't evidence of missing calls. Keep the full
  // page's retry controls, and never hide a recorded error or an untimed call.
  if (
    failureOf(coverage) !== null ||
    (totalOf("calls", calls.data?.data) ?? 0) > 0 ||
    (totalOf("errors", errors.data?.data) ?? 0) > 0 ||
    (timeWindow.compare !== "off" &&
      ((totalOf("calls", previousCalls.data?.data) ?? 0) > 0 ||
        (totalOf("errors", previousErrors.data?.data) ?? 0) > 0))
  ) {
    return <CallLatency />;
  }
  const filter = (
    <HarnessFilter
      value="grok-build"
      trigger="toolbar"
      onChange={(harness) => {
        // The router displays navigation failures.
        void navigate({ search: (previous) => ({ ...previous, harness }) });
      }}
    />
  );
  const hasOnlyTurns =
    coverage.every((read) => read.isSuccess && !read.isPlaceholderData) &&
    turns.duration.isSuccess &&
    !turns.duration.isPlaceholderData &&
    turns.duration.data.data.series.length > 0;
  return (
    <main className="flex flex-col section-gap page-grid">
      <h1 className="sr-only">Latency</h1>
      <HistoryImportNotice />
      {isNarrow ? (
        <div className="flex flex-wrap items-center gap-2 px-5 py-2">{filter}</div>
      ) : (
        <HeaderActions>{filter}</HeaderActions>
      )}
      <TurnsPanel
        reads={turns}
        range={inRangePhrase(timeWindow.range, timeZone ?? browserTimeZone())}
        harness="grok-build"
        isPageStale={false}
        hasOnlyTurns={hasOnlyTurns}
      />
    </main>
  );
}

/**
 * The call view: figure tabs for the measure's p50, p95 and p99, output speed, errors and calls
 * over the selected figure's chart, then the measure's percentiles over time, over every call or
 * per harness, every model with its spread, turns, and failed requests with retries.
 */
function CallLatency() {
  const { measure, harness, figure: pickedFigure, view } = latencyRoute.useSearch();
  const navigate = latencyRoute.useNavigate();
  const selectedId = pickedFigure ?? OPENING_FIGURE_ID;
  const percentileView = view ?? OPENING_PERCENTILE_VIEW;
  const timeWindow = useTimeWindow();
  const isCompared = timeWindow.compare !== "off";
  const timeZone = useMetricTimeZone();
  // The instant the loader picked the chart bucket at, so the page reads the keys it prefetched.
  const { nowMs } = latencyRoute.useLoaderData();
  const changeMarks = useChangeMarks(timeWindow, nowMs, { harness });
  // Words for the range the top bar picked, in the zone its own label reads.
  const range = inRangePhrase(timeWindow.range, timeZone ?? browserTimeZone());

  const [modelsRef, hasModelsShown] = useHasShown();
  const [turnsRef, hasTurnsShown] = useHasShown();
  const [errorsRef, hasErrorsShown] = useHasShown();
  const isNarrow = useIsBelow("lg");
  const hasHarnessChange = isCompared && !isNarrow;
  const reads = useLatencyQueries(
    timeWindow,
    measure,
    { nowMs, timeZone: timeZone ?? null },
    {
      pickedRead: FIGURES[selectedId].reads,
      percentileView,
      hasHarnessChange,
      hasModelsShown,
      hasTurnsShown,
      hasErrorsShown,
    },
    harness,
  );
  const liveReads = liveOptions(measure, nowMs, { harness });
  const showsLastHour = !useIsPhone();
  const live = {
    measure: useQuery({ ...liveReads.measure, enabled: showsLastHour }),
    calls: useQuery({ ...liveReads.calls, enabled: showsLastHour }),
  };
  const running = useQuery({ ...runningSessionsOptions(), enabled: showsLastHour });
  const gaps = comparedGaps(reads.figures, { isCompared });
  const figures = FIGURE_IDS.map((id) =>
    figureOf(id, reads.figures[FIGURES[id].reads], {
      isCompared,
      measure,
      range,
      comparedGap: gaps.get(FIGURES[id].reads) ?? null,
    }),
  );
  const callsTotal = reads.figures.calls.total.data?.data;
  const scope = { range, harness: harness ?? null };
  const coverage = callsTotal === undefined ? null : coverageOf(callsTotal, measure, scope);

  // The figures name a failed refresh once for the page, and its retry fetches every query whose
  // last good data still shows; each panel then only says when its data is from.
  const refreshFailure = failureOf(
    [...readList(reads), live.measure, live.calls, running].filter(
      (query) => query.isEnabled && query.data !== undefined,
    ),
  );
  const isPageStale = refreshFailure !== null;

  const selected = FIGURES[selectedId];
  const hero = reads.figures[selected.reads];
  const comparedName = isCompared ? COMPARE_NAMES[timeWindow.compare] : null;
  const isPercentile = selected.reads === "measure";
  // A compared chart that never loaded is the selected figure's warning, with its retry, over the
  // current lines, which still draw; a failed refresh keeps its lines and joins the page's one line.
  const isHeroStacked = addsUp(selected.reads);
  // The hero follows its harness lines when they add up, else its line over every call.
  const heroDrawn = isHeroStacked ? hero.buckets : hero.allBuckets;
  const heroPrevious = isHeroStacked ? hero.previousBuckets : hero.previousAllBuckets;
  const heroComparedFailure =
    isCompared && heroPrevious.data === undefined ? failureOf([heroPrevious]) : null;
  const runningCount = running.data === undefined ? null : runningCountText(running.data.data);

  const pageControls = (
    <>
      <MeasureToken
        measure={measure}
        onMeasure={(next) => {
          // A failed navigation renders in the route's error component.
          void navigate({ search: (previous) => ({ ...previous, measure: next }) });
        }}
      />
      <HarnessFilter
        value={harness}
        trigger="toolbar"
        onChange={(next) => {
          // A failed navigation renders in the route's error component.
          void navigate({ search: (previous) => ({ ...previous, harness: next }) });
        }}
      />
    </>
  );

  // A phone's row keeps only the controls, which take its width.
  const lastHour = showsLastHour && (
    <p className="min-h-6 min-w-0 flex-1 truncate text-right text-xs/6 text-muted-foreground">
      <LastHourContext reads={live} runningCount={runningCount} isStale={isPageStale} />
    </p>
  );

  return (
    <main className="flex flex-col section-gap page-grid">
      <h1 className="sr-only">Latency</h1>
      <HistoryImportNotice />
      {/* The measure and the harness filter set the whole page, so from lg they sit in the header
          bar after the last hour's reading (web/DESIGN.md "Shell"), the reading in the bar's
          crumbs slot, which shrinks, so it truncates before the bar overflows. Narrower, the bar
          can't hold them beside a custom range, so they lead the page, the reading after them. */}
      {isNarrow ? (
        <div className="flex flex-wrap items-center gap-2 px-5 py-2">
          {pageControls}
          {lastHour}
        </div>
      ) : (
        <>
          <HeaderCrumbs>{lastHour}</HeaderCrumbs>
          <HeaderActions>{pageControls}</HeaderActions>
        </>
      )}
      <FigureTabs
        label="Latency figures"
        figures={withComparedGap(figures, selectedId, heroComparedFailure)}
        selectedId={selectedId}
        onSelect={(id) => {
          const figureId = FIGURE_IDS.find((candidate) => candidate === id);
          if (figureId === undefined) return;
          // A pick is a view of this page, not a step to go Back through, and the opening
          // figure stays out of the URL. A failed navigation renders in the route's error
          // component.
          void navigate({
            search: (previous) => ({
              ...previous,
              figure: figureId === OPENING_FIGURE_ID ? undefined : figureId,
            }),
            replace: true,
          });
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
          title={`${figureTitle(selectedId, measure)} over time`}
          controls={<ChangeMarksTip caveat={changeMarks.caveat} />}
        >
          <TimeSeriesChart
            isKeyPending={hero.buckets.isLoading && hero.buckets.failureReason === null}
            state={chartState(heroDrawn, (response) =>
              heroLines(
                response,
                {
                  harnesses: hero.buckets.data?.data,
                  previous: heroPrevious.data?.data,
                  harnessTotals: reads.harnesses.data?.data,
                },
                selected,
                { shown: figures.find((figure) => figure.id === selectedId), comparedName },
              ),
            )}
            label={`${figureTitle(selectedId, measure)} by harness`}
            emptyMessage={
              isPercentile && coverage?.status === "none"
                ? coverage.message
                : `${figureGap(selectedId, measure)} ${range}`
            }
            unit={selected.unit}
            colorBy="harness"
            yTitle={chartYTitle(selectedId, measure, heroDrawn.data?.data.bucket ?? null)}
            events={changeMarks.events}
            size="hero"
          />
        </ChartTitleRow>
      </FigureTabs>

      <PercentilesPanel
        measure={measure}
        view={percentileView}
        onView={(next) => {
          // A failed navigation renders in the route's error component.
          void navigate({
            search: (previous) => ({
              ...previous,
              view: next === OPENING_PERCENTILE_VIEW ? undefined : next,
            }),
            replace: true,
          });
        }}
        allCallsBuckets={reads.figures.measure.allBuckets}
        allCallsTotal={reads.figures.measure.total}
        harnessBuckets={reads.figures.measure.buckets}
        harnessTotals={reads.harnesses}
        previousHarnesses={hasHarnessChange ? reads.previousHarnesses : null}
        calls={reads.figures.calls.total}
        coverage={coverage}
        range={range}
        isPageStale={isPageStale}
      />
      <ModelPanel
        ref={modelsRef}
        reads={reads.models}
        measure={measure}
        isCompared={isCompared}
        range={range}
        isPageStale={isPageStale}
      />
      {/* Turns beside the failed requests on wide screens (web/DESIGN.md "Page layout"), two
          charts over short tables; the retries under them take the width. */}
      <div data-width="half" className="flex min-w-0 flex-col">
        <TurnsPanel
          ref={turnsRef}
          reads={harness === "grok-build" ? { ...reads.turns, ttft: null } : reads.turns}
          {...scope}
          isPageStale={isPageStale}
        />
      </div>
      <ErrorsPanel
        ref={errorsRef}
        figure={reads.figures.errors}
        reads={reads.errors}
        {...scope}
        isCompared={isCompared}
        isPageStale={isPageStale}
      />
    </main>
  );
}
