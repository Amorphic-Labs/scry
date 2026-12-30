import { PercentileChart } from "#/components/charts/percentile-chart";
import type { PercentileData } from "#/components/charts/options";
import type { Ref } from "react";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { PHONE_HIDDEN } from "#/components/ui/sortable-table";
import { chartState } from "#/lib/metric-reads";
import type { MetricQuery } from "#/lib/metric-reads";
import type { Harness } from "#/lib/harness";
import { failureOf, panelState } from "#/lib/refresh-failure";
import { NO_VALUE } from "#/components/charts/format";
import { LATENCY_HINTS, formattedValue, percentileData, turnRows } from "./latency-data";
import type { TurnRow } from "./latency-data";
import type { LatencyReads } from "./latency-queries";
import { RowTable, harnessCell, valueColumn } from "./row-table";
import type { RowColumn } from "./row-table";

// A phone keeps the harness, its turns and their p95.
const TURN_COLUMNS: ReadonlyArray<RowColumn<TurnRow>> = [
  {
    key: "harness",
    label: "Harness",
    isNumeric: false,
    className: "",
    cell: (row) => harnessCell(row.harness),
    sortValue: (row) => row.harness ?? "",
  },
  {
    ...valueColumn("turns", "Turns", { unit: "count", className: "" }, (row) => row.turns),
    tint: "accent",
  },
  valueColumn("p50", "p50", { unit: "ms", className: PHONE_HIDDEN }, (row) => row.duration.p50),
  valueColumn("p95", "p95", { unit: "ms", className: "" }, (row) => row.duration.p95),
  valueColumn("p99", "p99", { unit: "ms", className: PHONE_HIDDEN }, (row) => row.duration.p99),
  // One column for both, so the table fits half the page beside the failed requests.
  {
    key: "ttft",
    label: "TTFT p50 · p95",
    isNumeric: true,
    className: PHONE_HIDDEN,
    info: (
      <InfoTip label="About time to first token">
        Codex reports time to first token for a turn. Grok Build and Claude Code do not.
      </InfoTip>
    ),
    cell: (row) =>
      row.ttft.p50 === null && row.ttft.p95 === null
        ? NO_VALUE
        : `${formattedValue(row.ttft.p50, "ms")} · ${formattedValue(row.ttft.p95, "ms")}`,
    sortValue: (row) => row.ttft.p95,
  },
];

/** `values` without a value whose buckets on both sides are empty, a dot no line joins. */
function dropOrphans(values: ReadonlyArray<number | null>): Array<number | null> {
  return values.map((value, index) =>
    (values[index - 1] ?? null) === null && (values[index + 1] ?? null) === null ? null : value,
  );
}

/**
 * `data` with its lone bucket values dropped, the table under the chart still counting them; kept
 * whole when only lone values exist, so the chart never reads as empty.
 */
function withoutOrphans(data: PercentileData): PercentileData {
  const groups = data.groups.map((group) => ({
    ...group,
    p50: dropOrphans(group.p50),
    p95: dropOrphans(group.p95),
    p99: dropOrphans(group.p99),
  }));
  return groups.some((group) => group.p50.some((value) => value !== null))
    ? { ...data, groups }
    : data;
}

const DURATION_COLUMNS = TURN_COLUMNS.filter((column) => column.key !== "ttft");

interface TurnReads extends Pick<LatencyReads<MetricQuery>["turns"], "duration" | "buckets"> {
  /** Null for a duration-only source, distinct from a pending first-token read. */
  ttft: MetricQuery | null;
}

interface TurnsPanelProps {
  ref?: Ref<HTMLElement>;
  harness: Harness | null;
  /** Grok Build has ended turns but no individual requests in this range. */
  hasOnlyTurns?: boolean;
  reads: TurnReads;
  /** The range in words, such as "in the last 7 days". */
  range: string;
  /** Set when the figures already name a failed refresh for the page. */
  isPageStale: boolean;
}

/**
 * Elapsed time from each harness's turn start to its end, with Codex's per-turn time to first token.
 */
export function TurnsPanel({
  ref,
  reads,
  range,
  harness,
  isPageStale,
  hasOnlyTurns = false,
}: TurnsPanelProps) {
  const duration = reads.duration.data?.data;
  const firstToken = reads.ttft;
  const ttft = firstToken === null ? null : firstToken.data?.data;
  const failure = failureOf(
    firstToken === null
      ? [reads.buckets, reads.duration]
      : [reads.buckets, reads.duration, firstToken],
  );
  return (
    <Panel
      {...(ref === undefined ? {} : { ref })}
      title="Turns"
      info={
        <InfoTip label="About turn duration">
          Elapsed time from the start of a turn until it finishes or is cancelled. This includes
          model requests, tool runs, retries and waits during the turn.
        </InfoTip>
      }
      {...(hasOnlyTurns
        ? {
            partialCoverage:
              "No individual model calls were recorded. The Grok Build SDK reports whole runs. CLI request timings require OTel.",
          }
        : {})}
      body="flush"
      state={panelState(failure, { isPageStale })}
    >
      <div className="px-5 py-(--section-head-gap)">
        {hasOnlyTurns && (
          <p className="mb-3 max-w-prose text-xs text-pretty text-muted-foreground">
            Grok Build turn time includes model requests, tools and waits. For SDK runs, time in the
            queue before the run starts is excluded.
          </p>
        )}
        <PercentileChart
          state={chartState(reads.buckets, (response) =>
            // The table under the chart names each harness's percentiles, so the key keeps one line.
            withoutOrphans(percentileData(response, undefined)),
          )}
          label="Turn duration by harness"
          emptyMessage={
            harness === null || LATENCY_HINTS[harness].reportsTurnEnds
              ? `No finished turns ${range}`
              : `No turn durations recorded ${range}`
          }
          unit="ms"
          colorBy="harness"
          yTitle="Turn duration"
          legend="key"
          // As tall as the failed requests chart beside it, so the two tables' rows line up.
          size="short"
        />
      </div>
      <RowTable
        label="Turns by harness"
        noun="harnesses"
        columns={firstToken === null ? DURATION_COLUMNS : TURN_COLUMNS}
        rows={duration === undefined || ttft === undefined ? null : turnRows(duration, ttft)}
        initialSort={{ key: "p95", direction: "descending" }}
        skeletonCount={2}
        emptyMessage={null}
        variant="ruled"
      />
    </Panel>
  );
}
