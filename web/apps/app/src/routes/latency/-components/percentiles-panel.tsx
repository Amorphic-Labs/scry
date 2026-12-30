import type { ComponentProps } from "react";
import { seriesColor } from "#/components/charts/palette";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import { PercentileChart } from "#/components/charts/percentile-chart";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { PHONE_HIDDEN } from "#/components/ui/sortable-table";
import { bucketsPhrase, chartState } from "#/lib/metric-reads";
import type { MetricQuery } from "#/lib/metric-reads";
import {
  MEASURE_NAMES,
  MEASURE_WORDS,
  PERCENTILES,
  allCallsData,
  coveredState,
  harnessRows,
  percentileData,
  spreadScale,
} from "./latency-data";
import type { Coverage, HarnessRow } from "./latency-data";
import { PERCENTILE_VIEWS } from "./latency-queries";
import type { Measure, PercentileView } from "./latency-queries";
import { SPREAD_LEAD, SPREAD_TAIL, spreadColumn } from "./spread";
import { RowTable, harnessCell, p95ChangeColumn, valueColumn } from "./row-table";
import type { RowColumn } from "./row-table";

/**
 * Each harness's percentiles over the range, slowest p95 first, in the shape of the By model
 * table: the calls they're over, their spread on a scale the rows share in the harness's chart
 * color, then p50, p95 and p99.
 */
function HarnessTable({
  totals,
  previous,
  measure,
}: {
  totals: MetricQuery;
  previous: MetricQuery | null;
  measure: Measure;
}) {
  const theme = useChartTheme();
  const answer = totals.data?.data;
  const rows =
    answer === undefined
      ? null
      : harnessRows(answer, totals.isPlaceholderData ? undefined : previous?.data?.data);
  // The scale ends at the slowest p95, the last mark the spread draws.
  const scale = spreadScale(
    (rows ?? []).map((row) => ({ ...row.percentiles, p99: row.percentiles.p95 })),
  );
  const columns: ReadonlyArray<RowColumn<HarnessRow>> = [
    {
      key: "harness",
      label: "Harness",
      isNumeric: false,
      className: SPREAD_LEAD.name,
      isAligned: true,
      cell: (row) => harnessCell(row.harness),
      sortValue: (row) => row.harness ?? "",
    },
    {
      ...valueColumn(
        "samples",
        MEASURE_WORDS[measure].covered,
        { unit: "count", className: SPREAD_LEAD.count },
        (row) => row.samples,
      ),
      isAligned: true,
    },
    spreadColumn(
      scale,
      (row) => row.percentiles,
      (row) => seriesColor("harness", row.harness ?? "", 0, theme),
    ),
    ...PERCENTILES.map((percentile) =>
      valueColumn(
        percentile,
        percentile,
        {
          unit: "ms",
          className: `${SPREAD_TAIL.percentile} ${percentile === "p95" ? "" : PHONE_HIDDEN}`,
        },
        (row: HarnessRow) => row.percentiles[percentile],
      ),
    ),
    ...(previous === null
      ? []
      : [
          p95ChangeColumn(
            previous,
            { label: "p95 change", className: "w-36", isUpdating: totals.isPlaceholderData },
            (row: HarnessRow) => row.percentiles.p95,
          ),
        ]),
  ];
  return (
    <RowTable
      label={`${MEASURE_NAMES[measure]} by harness`}
      noun="harnesses"
      columns={columns}
      rows={rows}
      initialSort={{ key: "p95", direction: "descending" }}
      skeletonCount={2}
      emptyMessage={null}
      variant="ruled"
    />
  );
}

/** Each chart's name on the panel's toggle. */
const VIEW_NAMES = {
  all: "All calls",
  harness: "By harness",
} as const satisfies Record<PercentileView, string>;

interface PercentilesPanelProps {
  measure: Measure;
  view: PercentileView;
  onView: (view: PercentileView) => void;
  /** The measure's percentiles per chart bucket over every call, which "All calls" draws. */
  allCallsBuckets: MetricQuery;
  /** The measure's percentiles over every call in the whole range, the "All calls" key's values. */
  allCallsTotal: MetricQuery;
  /** The measure's percentiles per chart bucket by harness, which "By harness" draws. */
  harnessBuckets: MetricQuery;
  /**
   * Each harness's percentiles over the whole range: its key's values, its line and the table's
   * rows.
   */
  harnessTotals: MetricQuery;
  /** Null when comparison is off or the table has no room for the change column. */
  previousHarnesses: MetricQuery | null;
  /** The calls over the range, which `coverage` comes from. */
  calls: MetricQuery;
  /** Null until the coverage loads. */
  coverage: Coverage | null;
  /** The range in words, such as "in the last 7 days". */
  range: string;
  /** Set when the figures already name a failed refresh for the page. */
  isPageStale: boolean;
}

/**
 * The measure's percentiles over time, as one band over every call (p50 line, p50 to p95 shaded,
 * p99 dashed) or each harness's p50 and dashed p95 in its color, over a table of each harness's
 * percentiles, their spread and the calls that have the measure, which they're over.
 */
export function PercentilesPanel({
  measure,
  view,
  onView,
  allCallsBuckets,
  allCallsTotal,
  harnessBuckets,
  harnessTotals,
  previousHarnesses,
  calls,
  coverage,
  range,
  isPageStale,
}: PercentilesPanelProps) {
  const name = MEASURE_NAMES[measure];
  const harnessTotalsAnswer = harnessTotals.data?.data;
  const shown = view === "all" ? allCallsBuckets : harnessBuckets;
  const shownResponse = shown.data?.data;
  const shownBuckets = shownResponse === undefined ? undefined : bucketsPhrase(shownResponse);
  const chart: Pick<
    ComponentProps<typeof PercentileChart>,
    "state" | "label" | "colorBy"
  > = view === "all"
    ? {
        state: chartState(allCallsBuckets, (response) =>
          allCallsData(response, allCallsTotal.data?.data),
        ),
        label: `${name} percentiles over all calls`,
        colorBy: "accent",
      }
    : {
        state: chartState(harnessBuckets, (response) =>
          percentileData(response, harnessTotalsAnswer),
        ),
        label: `${name} percentiles by harness`,
        colorBy: "harness",
      };
  return (
    <Panel
      title={`${name} over time`}
      reserveReset
      {...(shownBuckets === undefined ? {} : { sub: shownBuckets })}
      info={
        <>
          <InfoTip label="About the chart">
            {view === "all"
              ? "The line is p50, the band runs to p95, dashed is p99."
              : "Solid is p50, dashed is p95."}
          </InfoTip>
          {/* Calls without the measure, which the percentiles leave out. */}
          {coverage?.status === "partial" && (
            <WarningTip message={`${coverage.message}, so the percentiles leave them out.`} />
          )}
        </>
      }
      context={
        <ToggleGroup
          variant="segmented"
          size="sm"
          aria-label="Percentiles of"
          value={[view]}
          onValueChange={([pressed]) => {
            const picked = PERCENTILE_VIEWS.find((candidate) => candidate === pressed);
            if (picked !== undefined) onView(picked);
          }}
        >
          {PERCENTILE_VIEWS.map((option) => (
            <ToggleGroupItem key={option} value={option}>
              {VIEW_NAMES[option]}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      }
      body="flush"
      state={coveredState(coverage, [shown, harnessTotals, calls], { isPageStale })}
    >
      <div className="px-5 py-(--section-head-gap)">
        <PercentileChart
          key={view}
          {...chart}
          emptyMessage={`${MEASURE_WORDS[measure].none} ${range}`}
          unit="ms"
          yTitle={name}
        />
      </div>
      {/* While the totals load, the table's skeleton holds its place under the chart. */}
      {(harnessTotalsAnswer !== undefined || harnessTotals.isPending) && (
        <HarnessTable totals={harnessTotals} previous={previousHarnesses} measure={measure} />
      )}
    </Panel>
  );
}
