import type { ReactNode, Ref } from "react";
import { NO_VALUE, formatValue } from "#/components/charts/format";
import { seriesColor } from "#/components/charts/palette";
import type { ChartTheme } from "#/components/charts/palette";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import { ModelSessions } from "#/components/model-sessions";
import { Badge } from "#/components/ui/badge";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { NARROW_HIDDEN, PHONE_HIDDEN } from "#/components/ui/sortable-table";
import type { MetricQuery } from "#/lib/metric-reads";
import { failureOf, panelState } from "#/lib/refresh-failure";
import { MEASURE_NAMES, modelRows, spreadScale } from "./latency-data";
import type { ModelRow, SpreadScale } from "./latency-data";
import type { LatencyReads, Measure } from "./latency-queries";
import { RowTable, p95ChangeColumn, valueColumn } from "./row-table";
import type { RowColumn } from "./row-table";
import { SPREAD_LEAD, SPREAD_TAIL, spreadColumn } from "./spread";

/** Calls above their model's 7-day p95, in the slow tag, then their share of the timed calls. */
function slowCell(row: ModelRow): ReactNode {
  if (row.slowCount === null) return NO_VALUE;
  const count = formatValue(row.slowCount, "count");
  return (
    <>
      {row.slowCount === 0 ? count : <Badge variant="slow">{count}</Badge>}
      {row.slowShare !== null && (
        <span className="ml-1.5 text-muted-foreground">
          {formatValue(row.slowShare, "percent")}
        </span>
      )}
    </>
  );
}

/**
 * The Models table's columns, with each row's spread on `scale` in its model's shade from `theme`,
 * drawn once the scale is known. A phone keeps the model, its calls and its p95; a tablet adds
 * p50, the spread and the change. The remaining columns appear as the table gains room.
 */
function modelColumns(
  scale: SpreadScale | null,
  theme: ChartTheme,
  primary: "duration" | "ttft",
  previous: MetricQuery | null,
): ReadonlyArray<RowColumn<ModelRow>> {
  return [
    {
      key: "model",
      label: "Model",
      isNumeric: false,
      className: SPREAD_LEAD.name,
      isAligned: true,
      cell: (row) => <ModelSessions model={row.model} harness={row.harness} opensOnRowFocus />,
      sortValue: (row) => row.model ?? "",
    },
    {
      ...valueColumn(
        "calls",
        "Calls",
        { unit: "count", className: SPREAD_LEAD.count },
        (row) => row.calls,
      ),
      isAligned: true,
      tint: "accent",
    },
    spreadColumn(
      scale,
      (row) => row[primary],
      (row) => seriesColor("model", row.model ?? "", 0, theme),
    ),
    valueColumn(
      "p50",
      "p50",
      { unit: "ms", className: `${SPREAD_TAIL.percentile} ${PHONE_HIDDEN}` },
      (row) => row[primary].p50,
    ),
    valueColumn(
      "p95",
      "p95",
      { unit: "ms", className: SPREAD_TAIL.percentile },
      (row) => row[primary].p95,
    ),
    ...(previous === null
      ? []
      : [
          p95ChangeColumn(
            previous,
            { label: "Change", className: `${SPREAD_TAIL.change} ${PHONE_HIDDEN}` },
            (row: ModelRow) => row[primary].p95,
          ),
        ]),
    valueColumn(
      "p99",
      "p99",
      { unit: "ms", className: `${SPREAD_TAIL.percentile} @max-[56rem]:hidden` },
      (row) => row[primary].p99,
    ),
    valueColumn(
      "otherP95",
      primary === "duration" ? "TTFT p95" : "Duration p95",
      { unit: "ms", className: `${SPREAD_TAIL.otherP95} @max-[60rem]:hidden` },
      (row) => (primary === "duration" ? row.ttft : row.duration).p95,
    ),
    valueColumn(
      "speed",
      "Output speed",
      { unit: "tokens-per-second", className: `${SPREAD_TAIL.speed} @max-[64rem]:hidden` },
      (row) => row.tokensPerSecond,
    ),
    {
      key: "slow",
      label: "Slow calls",
      isNumeric: true,
      className: `${SPREAD_TAIL.slow} ${NARROW_HIDDEN}`,
      info: (
        <InfoTip label="About slow calls">
          Calls whose duration exceeded their model&apos;s p95 duration for the preceding 7 days.
        </InfoTip>
      ),
      cell: slowCell,
      sortValue: (row) => row.slowShare,
    },
  ];
}

interface ModelPanelProps {
  ref: Ref<HTMLElement>;
  reads: LatencyReads<MetricQuery>["models"];
  measure: Measure;
  isCompared: boolean;
  /** The range in words, such as "in the last 7 days". */
  range: string;
  /** Set when the figures already name a failed refresh for the page. */
  isPageStale: boolean;
}

/** One row per model and harness, slowest p95 first for the selected measure. */
export function ModelPanel({
  ref,
  reads,
  measure,
  isCompared,
  range,
  isPageStale,
}: ModelPanelProps) {
  const primary = measure === "request" ? "duration" : "ttft";
  const theme = useChartTheme();
  const current = [reads.request, reads.ttft, reads.throughput, reads.coverage, reads.slow];
  const [request, ttft, throughput, coverage, slow] = current.map((query) => query.data?.data);
  const previous = isCompared ? reads.previousMeasure : null;
  // Either period can arrive first. Until then only a matched pair of placeholders is comparable.
  const previousMeasure =
    previous !== null && reads[measure].isPlaceholderData === previous.isPlaceholderData
      ? (previous.data?.data ?? null)
      : null;
  const rows =
    request === undefined ||
    ttft === undefined ||
    throughput === undefined ||
    coverage === undefined ||
    slow === undefined
      ? null
      : modelRows({ request, previousMeasure, ttft, throughput, coverage, slow });
  const columns = modelColumns(
    // The scale ends at the slowest p95, the last mark the spread draws.
    rows === null
      ? null
      : spreadScale(rows.map((row) => ({ ...row[primary], p99: row[primary].p95 }))),
    theme,
    primary,
    previous,
  );
  return (
    <Panel
      ref={ref}
      title="By model"
      sub={MEASURE_NAMES[measure]}
      info={
        <InfoTip label="About the spread">
          A dot at p50 and a tick at p95, on one log scale every row shares.
        </InfoTip>
      }
      body="flush"
      state={panelState(failureOf(current), { isPageStale })}
    >
      <RowTable
        label="Models"
        noun="models"
        columns={columns}
        rows={rows}
        initialSort={{ key: "p95", direction: "descending" }}
        skeletonCount={6}
        emptyMessage={`No model calls ${range}`}
        variant="default"
      />
    </Panel>
  );
}
