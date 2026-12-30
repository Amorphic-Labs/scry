import { useQuery } from "@tanstack/react-query";
import type { UseQueryResult } from "@tanstack/react-query";
import { getRouteApi } from "@tanstack/react-router";
import { useState } from "react";
import type { ReactNode } from "react";
import { FigureTabs } from "#/components/charts/figure-tabs";
import type { Figure } from "#/components/charts/figure-tabs";
import { formatShare } from "#/components/charts/format";
import { sumOf } from "#/components/charts/series";
import type { ChartSeries } from "#/components/charts/series";
import { StackedTimeChart } from "#/components/charts/stacked-time-chart";
import { failureOf } from "#/lib/refresh-failure";
import { bucketPhrase, rangePhrase, useTimeWindow } from "#/lib/time-range";
import { browserTimeZone, useMetricTimeZone } from "#/lib/time-zone";
import {
  RECORD_FIGURES,
  RECORD_FIGURE_NAMES,
  figureSeries,
  outcomeHistories,
  versionMarks,
} from "./outcome-history";
import type { OutcomeHistories, RecordFigure } from "./outcome-history";
import { outcomeHistoryOptions } from "./pipeline-queries";
import { chartState } from "#/lib/metric-reads";
import { InfoTip } from "#/components/ui/info-tip";
import { sparkBars } from "#/components/charts/spark-labels";

const pipelineRoute = getRouteApi("/settings/pipeline/");

/** Every record `series` holds over the range. */
function totalOf(series: readonly ChartSeries[]): number {
  return series.reduce((sum, one) => sum + sumOf(one.values), 0);
}

/** One figure: its records over the range and, but for Received, their share of those received. */
function figureOf(
  id: RecordFigure,
  histories: OutcomeHistories | null,
  { status, range }: { status: UseQueryResult["status"]; range: string },
): Figure {
  const base = { id, label: RECORD_FIGURE_NAMES[id], unit: "count" } as const;
  if (histories === null) {
    return status === "error"
      ? { ...base, status: "uncovered", gap: "Couldn't load the records" }
      : { ...base, status: "pending", hasNote: id !== "received" };
  }
  if (histories.histories.length === 0) {
    return { ...base, status: "uncovered", gap: `No records counted in the ${range}` };
  }
  const series = figureSeries(histories, id);
  const value = totalOf(series);
  const received = totalOf(figureSeries(histories, "received"));
  return {
    ...base,
    status: "measured",
    value,
    previous: null,
    worse: id === "unmapped" || id === "malformed" ? "up" : null,
    changeForm: "absolute",
    // Each bar reads its stretch of time and records on hover.
    trend: {
      ...sparkBars(series, histories.times, {
        noun: "records",
        spanMs: (histories.times.at(-1) ?? 0) - (histories.times[0] ?? 0),
      }),
      colorBy: "accent",
      shape: "bars",
    },
    gaps: [],
    ...(id === "received" || received === 0
      ? {}
      : { note: `${formatShare(value / received)} of received` }),
  };
}

interface RecordsChartProps {
  /** The kind table, in the same card. */
  children: ReactNode;
}

/**
 * The Records tab's Accounting panel: figure tabs for the records received, mapped, skipped by
 * rule, unmapped and malformed over the page's range, each with its share of those received, over
 * the selected one's records per chart bucket, stacked by harness, with a line where each harness
 * version first appears; then `children`, the kind table, in the same card.
 */
export function RecordsChart({ children }: RecordsChartProps) {
  const [selectedId, setSelectedId] = useState<RecordFigure>("received");
  const timeWindow = useTimeWindow();
  const timeZone = useMetricTimeZone();
  const { nowMs } = pipelineRoute.useLoaderData();
  const query = useQuery(outcomeHistoryOptions(timeWindow, nowMs, timeZone));
  const range = rangePhrase(timeWindow.range, timeZone ?? browserTimeZone());

  const response = query.data?.data;
  const histories = response === undefined ? null : outcomeHistories(response);
  const figures = RECORD_FIGURES.map((id) =>
    figureOf(id, histories, { status: query.status, range }),
  );
  // A first load's failure shows in the chart; a failed refresh keeps the figures, muted.
  const refreshFailure = response === undefined ? null : failureOf([query]);

  return (
    <section className="min-w-0">
      <FigureTabs
        label="Record outcomes"
        figures={figures}
        selectedId={selectedId}
        onSelect={(id) => {
          const figure = RECORD_FIGURES.find((candidate) => candidate === id);
          if (figure !== undefined) setSelectedId(figure);
        }}
        {...(refreshFailure !== null && refreshFailure.lastGoodTime !== null
          ? {
              error: {
                message: refreshFailure.message,
                lastGoodTime: refreshFailure.lastGoodTime,
                onRetry: refreshFailure.onRetry,
              },
            }
          : {})}
        // No figure menu: the tabs below name the figure.
        renderHeader={() => (
          <div className="flex min-h-7 flex-wrap items-center gap-x-1">
            <h2 className="section-title">Accounting</h2>
            <InfoTip label="About accounting">
              <p>
                Every record counted once, by its kind&apos;s normalizer, per harness, when scry
                counted it: history read for the first time lands in one bucket. A line marks where
                a harness version first appears.
              </p>
              <p>
                Unmapped and malformed records stay in raw; a normalizer version that reads them
                re-normalizes their sessions.
              </p>
            </InfoTip>
          </div>
        )}
      >
        <StackedTimeChart
          label={`${RECORD_FIGURE_NAMES[selectedId]} records by harness`}
          state={chartState(query, (loaded) => {
            const loadedHistories = outcomeHistories(loaded);
            return {
              times: loadedHistories.times,
              bucket: loadedHistories.bucket,
              series: figureSeries(loadedHistories, selectedId),
              totalSplit: null,
            };
          })}
          emptyMessage={`No records counted in the ${range}`}
          unit="count"
          colorBy="harness"
          shape="bars"
          size="hero"
          phoneKeyRows={1}
          {...(histories === null
            ? {}
            : {
                yTitle: `Records ${bucketPhrase(histories.bucket)}`,
                events: versionMarks(histories),
              })}
        />
        {/* The kind table runs edge to edge under the chart, past the tab panel's padding. */}
        <div className="-mx-5 mt-4 -mb-4">{children}</div>
      </FigureTabs>
    </section>
  );
}
