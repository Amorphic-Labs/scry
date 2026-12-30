import { InlineSkeleton, SkeletonRows } from "#/components/ui/skeleton";
import type { MetricQueryError, MetricQueryResult } from "@scry/api/endpoints/metrics/metrics";
import { useListMonitors } from "@scry/api/endpoints/monitors/monitors";
import { useReplays } from "@scry/api/endpoints/pipeline/pipeline";
import type { PipelineLagOutput, ReplayRunOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import type { UseQueryResult } from "@tanstack/react-query";
import { getRouteApi } from "@tanstack/react-router";
import { useState } from "react";
import { formatCount } from "#/components/charts/format";
import { ContextNumber } from "#/components/ui/context-number";
import { HistoryImportNotice } from "#/components/history-import-notice";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { failedPanel, failureOf } from "#/lib/refresh-failure";
import { rangePhrase, useTimeWindow } from "#/lib/time-range";
import { browserTimeZone, useMetricTimeZone } from "#/lib/time-zone";
import type { OutcomeHistories } from "./outcome-history";
import { LookList } from "./look-list";
import { REPLAYS_REFETCH_MS, useNeedsALook } from "./needs-a-look";
import { PIPELINE_TABS, REPLAYS_PARAMS, sourceOutcomesOptions } from "./pipeline-queries";
import type { PipelineTab } from "./pipeline-queries";
import { PipelineTabBar, defaultTab } from "./pipeline-tab-bar";
import { coverageOf, noRecords, nothingToLookAt, recordsSummary } from "./record-coverage";
import type { Coverage } from "./record-coverage";
import { lostCount, outcomeTotals, receivedCount } from "./record-accounting";
import type { KindCounts, LookItem } from "./record-accounting";
import { RecordsTab } from "./records-tab";
import { listedRuns, replaysSummary } from "./replay-runs";
import { ReplaysTab } from "./replays-tab";
import { selfReadOptions } from "./self-queries";
import { selfSummary } from "./self-readings";
import { SelfTab } from "./self-tab";
import { sourcesSummary } from "./source-checks";
import type { StreamGroup } from "./source-checks";
import { SourcesTab } from "./sources-tab";

const pipelineRoute = getRouteApi("/settings/pipeline/");

/** A query a panel shows: one of its metrics, or the lag, which says where counting starts. */
type PanelQuery = UseQueryResult<unknown, MetricQueryError>;

/** Needs a look's sub line: how many items lose records from core, and how many more to check. */
function lookSub(items: readonly LookItem[]): string {
  const lossCount = items.filter((item) => item.severity === "loss").length;
  return `${formatCount(lossCount)} lose records from core, ${formatCount(items.length - lossCount)} more to check`;
}

/**
 * A panel's state from its queries: the first failure, over the data still shown when every query
 * has some; else pending until all load, then empty with `emptyMessage` or its content.
 */
function queriesPanelState(
  queries: readonly PanelQuery[],
  emptyMessage: string | null,
): PanelState {
  const failure = failureOf(queries);
  if (failure !== null) {
    return {
      status: "error",
      message: failure.message,
      detail: failure.detail,
      // Data is shown only when every query has some, or a figure would read a missing answer.
      lastGoodTime: queries.some((query) => query.data === undefined) ? null : failure.lastGoodTime,
      onRetry: failure.onRetry,
    };
  }
  if (queries.some((query) => query.status === "pending")) return { status: "pending" };
  return emptyMessage === null ? { status: "success" } : { status: "empty", message: emptyMessage };
}

interface TabBodyProps {
  tab: PipelineTab;
  /** The lag, which says where counting starts and which runs haven't ended. */
  lagQuery: PanelQuery;
  /** The lag's answer; null until it loads. */
  lag: PipelineLagOutput | null;
  /** The reads the Sources tab waits for: the record history and the lag. */
  sourcesQueries: readonly PanelQuery[];
  /** The Sources tab's streams by harness; null until the record history and the lag load. */
  sourceGroups: readonly StreamGroup[] | null;
  /** The records over time the streams are made of; null until they load. */
  sourceHistories: OutcomeHistories | null;
  sourceOutcomesQuery: UseQueryResult<MetricQueryResult, MetricQueryError>;
  /** The stream whose panel the Sources tab has open; null for none. */
  selectedStream: string | null;
  onCloseSourcePanel: () => void;
  outcomesQuery: PanelQuery;
  kinds: readonly KindCounts[];
  totals: KindCounts["counts"];
  /** How much of the range the record counts cover; null until the counts and the lag load. */
  coverage: Coverage | null;
  /** The page's range in words. */
  range: string;
  /** The zone the page reads times in, such as a replay's start. */
  timeZone: string;
  replaysQuery: PanelQuery;
  /** The runs the Replays tab lists; null until the newest load. */
  replayRuns: readonly ReplayRunOutput[] | null;
}

/** The open tab's body, from the page's reads and what it derives from them. */
function TabBody({
  tab,
  lagQuery,
  lag,
  sourcesQueries,
  sourceGroups,
  sourceHistories,
  sourceOutcomesQuery,
  selectedStream,
  onCloseSourcePanel,
  outcomesQuery,
  kinds,
  totals,
  coverage,
  range,
  timeZone,
  replaysQuery,
  replayRuns,
}: TabBodyProps) {
  switch (tab) {
    case "sources":
      return (
        <SourcesTab
          groups={sourceGroups}
          histories={sourceHistories}
          outcomesQuery={sourceOutcomesQuery}
          lag={lag}
          selectedStream={selectedStream}
          onClosePanel={onCloseSourcePanel}
          state={queriesPanelState(
            sourcesQueries,
            sourceGroups?.length === 0 ? "No records yet" : null,
          )}
          nowMs={lagQuery.dataUpdatedAt}
        />
      );
    case "records":
      return (
        <RecordsTab
          kinds={kinds}
          totals={totals}
          state={queriesPanelState(
            [outcomesQuery, lagQuery],
            kinds.length === 0 && coverage !== null ? noRecords(coverage, range) : null,
          )}
          coverage={coverage}
        />
      );
    case "replays": {
      const lagFailure = lagQuery.status === "error" ? failedPanel(lagQuery) : null;
      return (
        <ReplaysTab
          runs={replayRuns}
          state={queriesPanelState(
            [replaysQuery],
            replayRuns?.length === 0 ? "No replays yet" : null,
          )}
          unfinishedFailure={
            lagFailure === null
              ? null
              : {
                  message: "Runs still going didn't load, so one may be missing.",
                  detail: lagFailure.detail ?? null,
                  lastGoodTime: lagFailure.lastGoodTime,
                  onRetry: lagFailure.onRetry,
                }
          }
          nowMs={replaysQuery.dataUpdatedAt}
          timeZone={timeZone}
        />
      );
    }
    case "self":
      return <SelfTab />;
    default: {
      const unknown: never = tab;
      throw new Error(`cannot render pipeline tab ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * Pipeline health: the range's losses and known gaps over a tab bar that names each tab's state:
 * Sources, each harness's and connector's streams checked over the last 7 days; Records, every
 * record counted once by its outcome from the newest record time of the oldest row scry counted;
 * Replays, the newest replay runs; and scry itself, its own resource use.
 */
export function PipelinePage() {
  const timeWindow = useTimeWindow();
  const timeZone = useMetricTimeZone();
  // The instant the loader picked the window's span at, so the page reads the keys it prefetched.
  const { nowMs } = pipelineRoute.useLoaderData();
  const {
    items: lookItems,
    alertsQuery,
    outcomesQuery,
    forksQuery,
    callsQuery,
    unlinkedQuery,
    lagQuery,
    sourcesQuery,
    outcomes,
    kinds,
    lag,
    sourceHistories,
    sourceGroups,
  } = useNeedsALook(timeWindow, nowMs, timeZone);
  const isReplaying = (lagQuery.data?.data.replays.length ?? 0) > 0;
  const replaysQuery = useReplays(REPLAYS_PARAMS, {
    query: {
      refetchInterval: (query) =>
        isReplaying || query.state.data?.data.items.some((run) => run.ended_at === null) === true
          ? REPLAYS_REFETCH_MS
          : false,
    },
  });
  // The tab bar's state reads ClickHouse's memory and patch parts, the data disk and the monitors
  // that judge them, whichever tab is open.
  const clickhouseMemoryQuery = useQuery(
    selfReadOptions("clickhouseMemory", timeWindow, nowMs, timeZone),
  );
  const clickhousePatchesQuery = useQuery(
    selfReadOptions("clickhousePatches", timeWindow, nowMs, timeZone),
  );
  const dataDiskQuery = useQuery(selfReadOptions("dataDisk", timeWindow, nowMs, timeZone));
  const monitorsQuery = useListMonitors();
  const search = pipelineRoute.useSearch();
  const navigate = pipelineRoute.useNavigate();

  const zone = timeZone ?? browserTimeZone();
  const range = rangePhrase(timeWindow.range, zone);
  const totals = outcomeTotals(kinds);

  // Counts start at the newest record time of the oldest row counted, so no figure covers time
  // before it; unknown until both the range's counts and counting's start load.
  const coverage =
    lagQuery.data === undefined || outcomes === undefined
      ? null
      : coverageOf(
          lagQuery.data.data.counting_start,
          {
            range: timeWindow.range,
            fromMs: Date.parse(outcomes.from),
            toMs: Date.parse(outcomes.to),
          },
          zone,
        );

  const sourcesQueries = [sourcesQuery, lagQuery];

  // The newest runs show once they load; the lag adds the older runs still running once it answers,
  // and the tab notes its failure.
  const replaysPage = replaysQuery.data?.data ?? null;
  const replayRuns =
    replaysPage === null ? null : listedRuns(replaysPage.items, lag === null ? [] : lag.replays);

  const summaries = {
    sources: sourcesSummary(sourceGroups, sourcesQueries),
    records: recordsSummary(coverage, totals, [outcomesQuery, lagQuery]),
    replays: replaysSummary(replayRuns, { replays: replaysQuery.status, lag: lagQuery.status }),
    self: selfSummary({
      clickhouseMemory: clickhouseMemoryQuery,
      clickhousePatches: clickhousePatchesQuery,
      dataDisk: dataDiskQuery,
      monitors: monitorsQuery,
    }),
  };
  const isSettled = PIPELINE_TABS.every((name) => summaries[name].status !== "pending");
  // A link to a source opens the Sources tab that holds its panel, whichever tab has a problem.
  const defaultOpen = search.source === undefined ? defaultTab(summaries) : "sources";
  // Once every tab's state has loaded, the tab the page opened stays, so a refetch that changes a
  // state later never switches tabs under the reader. The URL keeps only what the reader picked.
  const [openedTab, setOpenedTab] = useState<PipelineTab | null>(null);
  if (openedTab === null && isSettled) setOpenedTab(defaultOpen);
  const tab = search.tab ?? openedTab ?? defaultOpen;
  const selectedStream =
    tab === "sources" &&
    sourceGroups?.some((group) => group.streams.some((row) => row.stream === search.source)) ===
      true
      ? (search.source ?? null)
      : null;
  const sourceOutcomesQuery = useQuery(sourceOutcomesOptions(timeWindow, nowMs, selectedStream));
  const lookState = queriesPanelState(
    // Its empty state names what the record counts cover, which counting's start tells.
    lookItems.length === 0
      ? [alertsQuery, outcomesQuery, forksQuery, callsQuery, unlinkedQuery, lagQuery, sourcesQuery]
      : [outcomesQuery, forksQuery, callsQuery, unlinkedQuery],
    lookItems.length === 0 && coverage !== null ? nothingToLookAt(coverage, range) : null,
  );

  return (
    <main className="flex flex-col section-gap page-grid">
      <h1 className="sr-only">Pipeline health</h1>
      <HistoryImportNotice />
      <Panel
        title="Needs a look"
        // Counts only once the items read: a failed read has nothing to count.
        {...(lookState.status === "success" ? { sub: lookSub(lookItems) } : {})}
        // The page's context, folded into its first panel's header.
        context={
          coverage?.extent === "whole" || coverage?.extent === "partial" ? (
            <>
              {/* The time button names the range, so only a part of it is worded. */}
              <ContextNumber>{receivedCount(totals).toLocaleString()}</ContextNumber> records
              {coverage.extent === "partial" && ` ${coverage.coveredPhrase}`},{" "}
              <ContextNumber>{lostCount(totals).toLocaleString()}</ContextNumber> not mapped
            </>
          ) : (
            lookState.status === "pending" && <InlineSkeleton className="h-3 w-48" />
          )
        }
        state={lookState}
        // Usually nothing needs a look: the compact empty line's height.
        skeleton={
          <div className="py-1.5">
            <SkeletonRows rows={1} />
          </div>
        }
        body="flush"
        emptySize="compact"
      >
        <LookList
          items={lookItems}
          isSourceOpen={selectedStream !== null}
          range={range}
          timeZone={zone}
        />
      </Panel>
      <div className="flex flex-col section-gap">
        <PipelineTabBar current={tab} summaries={summaries} />
        <TabBody
          tab={tab}
          lagQuery={lagQuery}
          lag={lag}
          sourcesQueries={sourcesQueries}
          sourceGroups={sourceGroups}
          sourceHistories={sourceHistories}
          sourceOutcomesQuery={sourceOutcomesQuery}
          selectedStream={selectedStream}
          onCloseSourcePanel={() => {
            // The router shows a failed navigation in the route's error component.
            void navigate({
              search: (previous) => ({ ...previous, source: undefined }),
            });
          }}
          outcomesQuery={outcomesQuery}
          kinds={kinds}
          totals={totals}
          coverage={coverage}
          range={range}
          timeZone={zone}
          replaysQuery={replaysQuery}
          replayRuns={replayRuns}
        />
      </div>
    </main>
  );
}
