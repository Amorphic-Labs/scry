import { TruncatedText } from "#/components/ui/truncated-text";
import type { MetricResponseOutput } from "@scry/api/model";
import { skipToken, useQuery } from "@tanstack/react-query";
import { RouteNotFound } from "#/components/route-not-found";
import { RoutePending } from "#/components/route-pending";
import { Link, getRouteApi } from "@tanstack/react-router";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import ListIcon from "lucide-react/icons/list";
import { HistoryImportNotice } from "#/components/history-import-notice";
import { FigureTabs } from "#/components/charts/figure-tabs";
import { ChartTitleRow } from "#/components/charts/chart-title-row";
import { StackedTimeChart } from "#/components/charts/stacked-time-chart";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import { Badge } from "#/components/ui/badge";
import { buttonVariants } from "#/components/ui/button";
import { HarnessMark } from "#/components/ui/harness-mark";
import { useIsBelow, useIsPhone } from "#/lib/breakpoints";
import { HeaderActions, HeaderCrumbs } from "#/components/shell/header-slots";
import { FactGrid } from "#/components/ui/fact-grid";
import type { Fact } from "#/components/ui/fact-grid";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { Skeleton } from "#/components/ui/skeleton";
import { Status } from "#/components/ui/status";
import { useSpendBasis } from "#/lib/billing";
import { harnessName, isHarness } from "#/lib/harness";
import type { Harness } from "#/lib/harness";
import { chartState, useMetricRead, withComparedGap } from "#/lib/metric-reads";
import type { MetricOptions, MetricQuery } from "#/lib/metric-reads";
import { dimensionOf } from "#/lib/metric-pages";
import { failureOf, panelState } from "#/lib/refresh-failure";
import { toolDisplayName, toolId } from "./tool-ref";
import { COMPARE_NAMES, bucketPhrase, useTimeWindow } from "#/lib/time-range";
import { useMetricTimeZone } from "#/lib/time-zone";
import { ProgramsPanel } from "./programs-panel";
import { ServerToolsPanel } from "./server-tools-panel";
import { isAdditiveUnit } from "./tool-figures";
import { KINDS } from "./tool-kinds";
import {
  FIGURE_SOURCES,
  toolFigureSettings,
  toolChartBars,
  toolChartLines,
  toolFigureIds,
  toolFigureOf,
} from "./tool-page-figures";
import { scopeOf, splitAt, toolPageOptions } from "./tool-page-queries";
import type { SourceReads } from "./tool-page-queries";
import { ToolProblems } from "./tool-problems";
import { ToolFailureLane } from "./failure-timeline";
import {
  billingKindOf,
  callFactsOf,
  combinedAttributedCost,
  problemsOf,
  seriesRows,
} from "./tool-rows";
import type { AttributedCost, CallFacts, Problem } from "./tool-rows";
import { AttributedCostText } from "./attributed-cost-text";
import { durationOrDash } from "./tool-format";
import type { ToolRef } from "./tool-ref";

const toolRoute = getRouteApi("/tools/$toolId/");

function useSourceQueries(
  options: SourceReads<MetricOptions>,
  { isSelected }: { isSelected: boolean },
): SourceReads<MetricQuery> {
  return {
    total: useMetricRead(options.total),
    previousTotal: useMetricRead(options.previousTotal),
    buckets: useMetricRead(options.buckets),
    // Only the selected figure's chart draws its compared period.
    previousBuckets: useMetricRead(options.previousBuckets, { enabled: isSelected }),
  };
}

/** The harnesses a tool's calls came from, and what it does, as its identity read names them. */
function identityOf(identity: MetricQuery["data"]): {
  harnesses: Harness[];
  category: string | null;
} {
  const response = identity?.data;
  if (response === undefined) return { harnesses: [], category: null };
  const series = response.series.map((one) => ({
    harness: dimensionOf(response, one, "harness"),
    category: response.dimensions.includes("category")
      ? dimensionOf(response, one, "category")
      : null,
  }));
  return {
    harnesses: [
      ...new Set(
        series.flatMap(({ harness }) => (harness !== null && isHarness(harness) ? [harness] : [])),
      ),
    ],
    category: series.find(({ category }) => category !== null)?.category ?? null,
  };
}

/** The level of the most severe of `problems`, or null for none. */
function worstLevel(problems: readonly Problem[]): Problem["level"] | null {
  if (problems.some((problem) => problem.level === "critical")) return "critical";
  return problems.length === 0 ? null : "warning";
}

/** One line on what the tool is, from its kind and where it ran. */
function descriptionOf(
  ref: ToolRef,
  {
    harnesses,
    category,
    runsShellCommands,
  }: { harnesses: readonly Harness[]; category: string | null; runsShellCommands: boolean },
): string {
  const names = harnesses.map((harness) => harnessName(harness)).join(" and ");
  const owner = names === "" ? "" : ` for ${names}`;
  switch (ref.kind) {
    case "builtin":
      return runsShellCommands
        ? `Runs shell commands${owner}`
        : `A built-in tool${owner}${category === null ? "" : `, in the ${category} category`}`;
    case "shell": {
      const [, subcommand] = splitAt(ref.name, " ");
      return subcommand === null
        ? "A program run through a shell tool, every subcommand counted"
        : "A program run through a shell tool";
    }
    case "mcp":
      return `An MCP server${owner}`;
    case "skill":
      return `A skill${owner}`;
    case "subagent":
      return "A subagent type";
    case "hook":
      return `A hook${owner}, run without a permission decision`;
    default: {
      const unknown: never = ref.kind;
      throw new Error(`cannot describe a tool of kind ${String(unknown)}`);
    }
  }
}

/**
 * The tool follows "Tools" in the header, with its harnesses, kind and description. A phone
 * gives the name and description their own row under the bar. The bar links to the tool's
 * sessions and, on wider screens, lists its problems once the call totals load.
 */
function ToolHeader({
  toolRef,
  harnesses,
  description,
  runsShellCommands,
  problems,
}: {
  toolRef: ToolRef;
  harnesses: readonly Harness[];
  description: string;
  runsShellCommands: boolean;
  problems: readonly Problem[] | null;
}) {
  const isPhone = useIsPhone();
  const isNarrow = useIsBelow("lg");
  const displayName = toolDisplayName(toolRef);
  const about = <InfoTip label={`About ${displayName}`}>{description}</InfoTip>;
  const title = `${KINDS[toolRef.kind].chip} ${displayName}`;
  return (
    <>
      {isPhone ? (
        <div className="flex min-w-0 items-center gap-1 px-5 py-2">
          <h1 className="min-w-0 text-sm font-medium wrap-anywhere">{title}</h1>
          {about}
        </div>
      ) : (
        <>
          <h1 className="sr-only">{title}</h1>
          <HeaderCrumbs>
            <ChevronRightIcon
              aria-hidden="true"
              className="size-3.5 shrink-0 text-muted-foreground"
            />
            <TruncatedText className="text-fg-1">{displayName}</TruncatedText>
            {harnesses.map((harness) => (
              <TruncatedText
                key={harness}
                className="inline-flex shrink-0"
                tip={harnessName(harness)}
              >
                <HarnessMark harness={harness} />
              </TruncatedText>
            ))}
            <Badge className="shrink-0 max-md:hidden">{KINDS[toolRef.kind].chip}</Badge>
            {runsShellCommands && <Badge className="shrink-0 max-md:hidden">shell</Badge>}
            <span className="-mx-1.5 flex shrink-0">{about}</span>
          </HeaderCrumbs>
        </>
      )}
      <HeaderActions>
        {problems === null ? (
          <Skeleton className="h-3 w-52 max-xl:hidden" />
        ) : (
          // Narrow screens keep the problem lines under the chart.
          <span className="w-52 text-right text-sm font-medium max-xl:hidden">
            <Status
              level={worstLevel(problems) ?? "healthy"}
              label={
                problems.length === 0
                  ? "No problems in this range"
                  : problems.map((problem) => problem.label).join(", ")
              }
            />
          </span>
        )}
        <Link
          to="/sessions"
          search={{ tool: toolId(toolRef) }}
          className={buttonVariants({ size: isNarrow ? "icon" : "default" })}
        >
          <ListIcon aria-hidden="true" data-icon="inline-start" />
          <span className="max-lg:sr-only">View sessions</span>
        </Link>
      </HeaderActions>
    </>
  );
}

/** The attributed spend summed over the response's series, or null when it has none. */
function attributedCostOf(attributed: MetricResponseOutput | undefined) {
  if (attributed === undefined || attributed.series.length === 0) return null;
  let sum: AttributedCost | undefined;
  for (const { dimensions, values } of seriesRows(attributed)) {
    sum = combinedAttributedCost(sum, billingKindOf(attributed, dimensions), values);
  }
  return sum;
}

/**
 * The tool's facts the figures leave out, as the Tools table once listed them: p50 and p99 with
 * waits, its own run time, its permission check's p95, and the spend its harness attributes to it.
 * A fact the tool has no value of is left out, and the panel with it when none has one.
 */
function ToolDetails({
  facts,
  attributed,
  expectedFacts,
  state,
}: {
  facts: CallFacts | null;
  attributed: MetricResponseOutput | undefined;
  expectedFacts: number;
  state: PanelState;
}) {
  const cost = attributedCostOf(attributed);
  const run = [
    facts?.executionP50Ms ?? null,
    facts?.executionP95Ms ?? null,
    facts?.executionP99Ms ?? null,
  ];
  const shown: Fact[] = [
    ...(facts?.p50Ms == null
      ? []
      : [{ label: "p50, incl. waits", value: durationOrDash(facts.p50Ms), isData: true }]),
    ...(facts?.p99Ms == null
      ? []
      : [{ label: "p99, incl. waits", value: durationOrDash(facts.p99Ms), isData: true }]),
    ...(run.every((ms) => ms === null)
      ? []
      : [
          {
            label: "Run p50 · p95 · p99",
            value: run.map(durationOrDash).join(" · "),
            isData: true,
          },
        ]),
    ...(facts?.permissionCheckP95Ms == null
      ? []
      : [
          {
            label: "Permission check p95",
            value: durationOrDash(facts.permissionCheckP95Ms),
            isData: true,
          },
        ]),
    ...(cost == null
      ? []
      : [
          {
            label: "Attributed spend",
            value: <AttributedCostText cost={cost} rowFocus="defers" />,
            isData: true,
          },
        ]),
  ];
  if (state.status === "success" && shown.length === 0) return null;
  return (
    <Panel
      title="Details"
      info={
        <InfoTip label="About the details">
          Durations include permission waits; run time leaves out waits and hooks. The permission
          check is how long Claude Code took to decide a call, by a rule, a hook or you. Attributed
          spend is what the model calls that name this skill, server or subagent type cost.
        </InfoTip>
      }
      body="flush"
      state={state}
      skeleton={
        <div className="@container">
          <div className="grid gap-y-1 py-2 @xs:grid-cols-2 @lg:grid-cols-3">
            {Array.from({ length: expectedFacts }, (_, cell) => (
              <div key={cell} className="flex h-12 flex-col justify-center gap-2 px-5">
                <Skeleton className="h-3 w-20" />
                <Skeleton className="h-3 w-12" />
              </div>
            ))}
          </div>
        </div>
      }
    >
      <FactGrid facts={shown} columns={3} />
    </Panel>
  );
}

/**
 * A tool's page: its identity, figures over the selected figure's chart, its problems, and the
 * programs a shell tool ran or the tools an MCP server has.
 */
export function ToolPage() {
  const { ref: toolRef, nowMs } = toolRoute.useLoaderData();
  const { figure } = toolRoute.useSearch();
  const navigate = toolRoute.useNavigate();
  const timeWindow = useTimeWindow();
  const isCompared = timeWindow.compare !== "off";
  const timeZone = useMetricTimeZone();
  const basis = useSpendBasis();
  const at = { nowMs, timeZone: timeZone ?? null };

  const scope = scopeOf(toolRef);
  const figureIds = toolFigureIds(scope);
  const selectedId = figureIds.find((id) => id === figure) ?? figureIds[0] ?? "calls";
  const options = toolPageOptions(toolRef, timeWindow, at);
  const selectedSource = FIGURE_SOURCES[selectedId];
  const reads = {
    identity: useMetricRead(options.identity),
    calls: useSourceQueries(options.calls, { isSelected: selectedSource === "calls" }),
    waits: useSourceQueries(options.waits, { isSelected: selectedSource === "waits" }),
    context: useSourceQueries(options.context, { isSelected: selectedSource === "context" }),
    cost: useSourceQueries(options.cost, { isSelected: selectedSource === "cost" }),
    attributed: useMetricRead(options.attributed),
    wholeCalls: useMetricRead(options.wholeCalls),
  };
  // There is no tool lookup. Only an empty range needs the seven-day check. Neither
  // placeholder rows from another range nor a failed read establish that the tool is missing.
  const evidence =
    options.attributed.queryFn === skipToken
      ? [reads.identity]
      : [reads.identity, reads.attributed];
  const hasMatch = evidence.some((query) => (query.data?.data.series.length ?? 0) > 0);
  const isEmpty =
    !hasMatch && evidence.every((query) => query.isSuccess && !query.isPlaceholderData);
  const recent = useQuery({ ...options.recent, enabled: isEmpty });
  const history = isEmpty ? [...evidence, recent] : evidence;
  // Until a match arrives, don't claim zero calls or load failure details for a missing tool.
  if (!hasMatch && history.some((query) => query.isPending)) return <RoutePending />;
  if (isEmpty && recent.isSuccess && recent.data.data.series.length === 0) return <RouteNotFound />;
  const { harnesses, category } = identityOf(reads.identity.data);
  const runsShellCommands = toolRef.kind === "builtin" && category === "shell";
  const hasAttribution = options.attributed.queryFn !== skipToken;
  const detailReads = [reads.calls.total, ...history];
  const keyRows = isCompared && harnesses.length > 1 ? 2 : 1;

  // The facts the tool's own problems are found from: its calls' totals over the range, against
  // the compared period's p95.
  const callsTotal = reads.calls.total.data?.data;
  const previousTotal = reads.calls.previousTotal.data?.data;
  const [callsSeries] = callsTotal === undefined ? [] : seriesRows(callsTotal);
  const previousSeries = previousTotal === undefined ? undefined : seriesRows(previousTotal)[0];
  const facts =
    callsSeries === undefined
      ? null
      : callFactsOf(
          callsSeries.values,
          scope.calls.countValue,
          isCompared ? (previousSeries?.values.get("duration_ms_p95") ?? null) : null,
        );
  const problems = facts === null ? [] : problemsOf(facts);

  const figures = figureIds.map((id) =>
    toolFigureOf(id, reads[FIGURE_SOURCES[id]], {
      isCompared,
      scope,
      whole: reads.wholeCalls,
      basis,
    }),
  );
  const selectedReads = reads[selectedSource];
  const comparedName = isCompared ? COMPARE_NAMES[timeWindow.compare] : null;
  const comparedFailure =
    isCompared && selectedReads.previousBuckets.data === undefined
      ? failureOf([selectedReads.previousBuckets])
      : null;
  const bucket = selectedReads.buckets.data?.data.bucket ?? null;
  const { title, gap, unit } = toolFigureSettings(selectedId, scope);

  // A failed refresh is named once for the page, by every read whose last good data still shows.
  const refreshFailure = failureOf(
    [
      ...history,
      ...[reads.calls, reads.waits, reads.context, reads.cost].flatMap((source) => [
        source.total,
        source.previousTotal,
        source.buckets,
      ]),
    ].filter((query) => query.data !== undefined),
  );

  const isPageStale = refreshFailure !== null;
  return (
    <main className="flex min-w-0 flex-col section-gap page-grid">
      <HistoryImportNotice />
      <ToolHeader
        toolRef={toolRef}
        harnesses={harnesses}
        description={descriptionOf(toolRef, { harnesses, category, runsShellCommands })}
        runsShellCommands={runsShellCommands}
        problems={facts === null ? null : problems}
      />
      <FigureTabs
        label="Tool figures"
        figures={withComparedGap(figures, selectedId, comparedFailure)}
        selectedId={selectedId}
        onSelect={(id) => {
          const figureId = figureIds.find((candidate) => candidate === id);
          if (figureId !== undefined) {
            // A failed navigation renders in the route's error component.
            void navigate({
              search: (previous) => ({
                ...previous,
                figure: figureId === figureIds[0] ? undefined : figureId,
              }),
              replace: true,
            });
          }
        }}
        {...(refreshFailure !== null && refreshFailure.lastGoodTime !== null
          ? {
              error: {
                message: `Refresh failed: ${refreshFailure.message}`,
                lastGoodTime: refreshFailure.lastGoodTime,
                onRetry: refreshFailure.onRetry,
              },
            }
          : {})}
      >
        <ChartTitleRow title={`${toolFigureSettings(selectedId, scope).label} over time`}>
          {isAdditiveUnit(unit) ? (
            <StackedTimeChart
              state={chartState(selectedReads.buckets, (response) =>
                toolChartBars(
                  selectedId,
                  scope,
                  { current: response, previous: selectedReads.previousBuckets.data?.data },
                  comparedName,
                  basis,
                ),
              )}
              label={`${title} by harness`}
              emptyMessage={gap}
              unit={unit}
              {...(unit === "usd" ? { moneyKind: basis } : {})}
              colorBy="harness"
              shape="bars"
              yTitle={bucket === null ? title : `${title} ${bucketPhrase(bucket)}`}
              size="hero"
              phoneKeyRows={keyRows}
            />
          ) : (
            <TimeSeriesChart
              state={chartState(selectedReads.buckets, (response) =>
                toolChartLines(
                  selectedId,
                  scope,
                  { current: response, previous: selectedReads.previousBuckets.data?.data },
                  comparedName,
                  basis,
                ),
              )}
              label={`${title} by harness`}
              emptyMessage={gap}
              unit={unit}
              {...(unit === "usd" ? { moneyKind: basis } : {})}
              colorBy="harness"
              yTitle={bucket === null ? title : `${title} ${bucketPhrase(bucket)}`}
              size="hero"
              phoneKeyRows={keyRows}
            />
          )}
        </ChartTitleRow>
        {facts !== null && problems.length > 0 && (
          // The tool's problems close its header panel, edge to edge under the chart.
          <div className="-mx-5 mt-4 -mb-4">
            <ToolProblems problems={problems} facts={facts} />
          </div>
        )}
      </FigureTabs>

      <ToolDetails
        facts={facts}
        attributed={reads.attributed.data?.data}
        expectedFacts={3 + Number(harnesses.includes("claude-code")) + Number(hasAttribution)}
        state={
          detailReads.some((read) => read.isPending) && failureOf(detailReads) === null
            ? { status: "pending" }
            : panelState(failureOf(detailReads), { isPageStale })
        }
      />

      <ToolFailureLane
        timeWindow={timeWindow}
        at={at}
        scope={scope}
        name={toolDisplayName(toolRef)}
      />

      {runsShellCommands && (
        <ProgramsPanel
          timeWindow={timeWindow}
          at={at}
          harnesses={harnesses}
          toolName={toolRef.name}
          isPageStale={isPageStale}
        />
      )}

      {toolRef.kind === "mcp" && (
        <ServerToolsPanel
          timeWindow={timeWindow}
          at={at}
          serverName={toolRef.name}
          isPageStale={isPageStale}
        />
      )}
    </main>
  );
}
