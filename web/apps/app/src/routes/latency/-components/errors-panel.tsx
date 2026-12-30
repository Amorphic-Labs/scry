import { StackedTimeChart } from "#/components/charts/stacked-time-chart";
import type { Ref } from "react";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { PHONE_HIDDEN } from "#/components/ui/sortable-table";
import { NO_VALUE } from "#/components/charts/format";
import { chartState, harnessLines } from "#/lib/metric-reads";
import type { FigureReads, MetricQuery } from "#/lib/metric-reads";
import { failureOf, panelState } from "#/lib/refresh-failure";
import { bucketPhrase } from "#/lib/time-range";
import type { Harness } from "#/lib/harness";
import { LATENCY_HINTS, attemptRows, errorRows } from "./latency-data";
import type { AttemptRow, ErrorRow } from "./latency-data";
import type { LatencyReads } from "./latency-queries";
import { RowTable, changeCell, harnessCell, nameCell, valueColumn } from "./row-table";
import type { RowColumn } from "./row-table";

// A phone keeps the class, the status and the count.
const ERROR_COLUMNS: ReadonlyArray<RowColumn<ErrorRow>> = [
  {
    key: "harness",
    label: "Harness",
    isNumeric: false,
    className: PHONE_HIDDEN,
    cell: (row) => harnessCell(row.harness),
    sortValue: (row) => row.harness ?? "",
  },
  {
    key: "class",
    label: "Class",
    isNumeric: false,
    className: "",
    // Codex's failures carry no class.
    cell: (row) =>
      row.errorClass === null ? (
        <span className="text-muted-foreground">No class recorded</span>
      ) : (
        nameCell(row.errorClass)
      ),
    sortValue: (row) => row.errorClass ?? "",
  },
  {
    key: "status",
    label: "HTTP status",
    isNumeric: false,
    className: "",
    // A status is a number to read, so it stays out of the mono that names classes.
    cell: (row) => row.httpStatus ?? NO_VALUE,
    sortValue: (row) => row.httpStatus ?? "",
  },
  {
    ...valueColumn("count", "Failed", { unit: "count", className: "" }, (row) => row.count),
    tint: "critical",
  },
  // "Change" holds for either comparison; the top bar names the compared period.
  {
    key: "change",
    label: "Change",
    isNumeric: true,
    className: PHONE_HIDDEN,
    cell: (row) => changeCell(row.count, row.previous, { unit: "count", worse: "up" }),
    sortValue: (row) => (row.previous === null ? null : row.count - row.previous),
  },
];

// A phone keeps the harness, its attempts per call and its retries.
const ATTEMPT_COLUMNS: ReadonlyArray<RowColumn<AttemptRow>> = [
  {
    key: "harness",
    label: "Harness",
    isNumeric: false,
    className: "",
    cell: (row) => harnessCell(row.harness),
    sortValue: (row) => row.harness ?? "",
  },
  valueColumn("calls", "Calls", { unit: "count", className: PHONE_HIDDEN }, (row) => row.calls),
  valueColumn(
    "attempts",
    "Attempts per call",
    { unit: "multiple", className: "@max-[22rem]:leading-3 @max-[22rem]:whitespace-normal" },
    (row) => row.attemptsPerCall,
  ),
  valueColumn("retried", "Retried", { unit: "count", className: "" }, (row) => row.failedAttempts),
];

interface ErrorsPanelProps {
  ref: Ref<HTMLElement>;
  harness: Harness | null;
  /** The errors figure's reads, whose chart and totals by class and status this panel shows. */
  figure: FigureReads<MetricQuery>;
  reads: LatencyReads<MetricQuery>["errors"];
  isCompared: boolean;
  /** The range in words, such as "in the last 7 days". */
  range: string;
  /** Set when the figures already name a failed refresh for the page. */
  isPageStale: boolean;
}

/**
 * Two sections: failed model requests per harness over time, over their counts by class and HTTP
 * status; then each harness's attempts per call and retried requests.
 */
export function ErrorsPanel({
  ref,
  harness,
  figure,
  reads,
  isCompared,
  range,
  isPageStale,
}: ErrorsPanelProps) {
  const columns = ERROR_COLUMNS.filter((column) => isCompared || column.key !== "change");
  const current = figure.total.data?.data;
  const previous = isCompared ? figure.previousTotal.data?.data : null;
  const attempts = reads.attempts.data?.data;
  const bucket = figure.buckets.data?.data.bucket ?? null;
  const queries = [figure.buckets, figure.total];
  return (
    <>
      {/* The half beside Turns on wide screens; Retries below takes the width. */}
      <div data-width="half" className="flex min-w-0 flex-col">
        <Panel
          ref={ref}
          title="Failed requests"
          body="flush"
          state={panelState(failureOf(isCompared ? [...queries, figure.previousTotal] : queries), {
            isPageStale,
          })}
        >
          <div className="px-5 py-(--section-head-gap)">
            {/* Failures are sparse counts, so bars show each bucket's own count where a curve would hump. */}
            <StackedTimeChart
              state={chartState(figure.buckets, (response) => ({
                ...harnessLines(response, "error_count"),
                totalSplit: null,
              }))}
              label="Failed requests by harness"
              emptyMessage={`No failed requests ${range}`}
              unit="count"
              colorBy="harness"
              shape="bars"
              legend="key"
              size="short"
              yTitle={bucket === null ? "Failed" : `Failed ${bucketPhrase(bucket)}`}
            />
          </div>
          <RowTable
            label="Failed requests"
            noun="error classes"
            columns={columns}
            rows={
              current === undefined || previous === undefined ? null : errorRows(current, previous)
            }
            initialSort={{ key: "count", direction: "descending" }}
            skeletonCount={2}
            emptyMessage={null}
            variant="ruled"
          />
        </Panel>
      </div>
      <Panel
        title="Retries"
        info={<InfoTip label="About retries">Over the calls that name their attempt.</InfoTip>}
        body="flush"
        state={panelState(failureOf([reads.attempts]), { isPageStale })}
      >
        <RowTable
          label="Retries by harness"
          noun="harnesses"
          columns={ATTEMPT_COLUMNS}
          rows={
            attempts === undefined
              ? null
              : attemptRows(attempts).filter((row) => row.attemptsPerCall !== null)
          }
          initialSort={{ key: "retried", direction: "descending" }}
          skeletonCount={2}
          emptyMessage={
            harness === null || LATENCY_HINTS[harness].showCodexAttempts
              ? `No call ${range} named its attempt; Codex records none.`
              : `No attempt counts recorded ${range}`
          }
          variant="default"
        />
      </Panel>
    </>
  );
}
