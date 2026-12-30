import { skipToken, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { NO_VALUE, formatDuration } from "#/components/charts/format";
import { seriesColor } from "#/components/charts/palette";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import { HarnessMark } from "#/components/ui/harness-mark";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { TruncatedText } from "#/components/ui/truncated-text";
import { SortableHeader, sortedRows, useColumnSort } from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import { Table, TableBody, TableCell, TableRow } from "#/components/ui/table";
import { modelName } from "#/lib/model-name";
import { failureOf, panelState } from "#/lib/refresh-failure";
import type { TimeWindow } from "#/lib/time-range";
import { modelRows, spreadScale } from "#/routes/latency/-components/latency-data";
import { latencyPageOptions } from "#/routes/latency/-components/latency-queries";
import { Spread } from "#/routes/latency/-components/spread";
import { SpreadTicks } from "#/routes/latency/-components/spread-ticks";
import { changeCell } from "#/routes/latency/-components/row-table";
import { useHasShown } from "#/lib/has-shown";
import { useImportingMessage } from "#/lib/history-import";
import { HeadedSkeleton } from "#/components/headed-skeleton";

const ROW_COUNT = 6;

type LatencyColumnKey = "model" | "spread" | "p95" | "change";

/** The block's columns, the spread's header drawing `ticks`, its scale. */
function latencyColumns(ticks: ReactNode): ReadonlyArray<Column<LatencyColumnKey>> {
  return [
    { key: "model", label: "Model", isNumeric: false, className: "" },
    {
      key: "spread",
      label: "p50 to p95",
      isNumeric: false,
      className: "",
      heading: ticks,
      isFill: true,
    },
    { key: "p95", label: "p95", isNumeric: true, className: "" },
    { key: "change", label: "Change", isNumeric: true, className: "" },
  ];
}

interface LatencyBlockProps {
  timeWindow: TimeWindow;
  nowMs: number;
  timeZone: string | undefined;
}

/**
 * Request latency of the busiest models, the slowest first: each model's p50 as a dot and p95 as a
 * tick on one shared log scale, then its p95 and that p95's change on the compared period.
 */
export function LatencyBlock({ timeWindow, nowMs, timeZone }: LatencyBlockProps) {
  const theme = useChartTheme();
  // The slowest first; the columns' set never changes, so no header falls back.
  const { sort, headerSort } = useColumnSort<LatencyColumnKey>({
    initial: { key: "p95", direction: "descending" },
    columns: latencyColumns(null),
  });
  const reads = latencyPageOptions(timeWindow, "request", {
    nowMs,
    timeZone: timeZone ?? null,
  }).models;
  const [ref, hasShown] = useHasShown();
  const request = useQuery({ ...reads.request, enabled: hasShown });
  const isCompared = reads.previousMeasure.queryFn !== skipToken;
  const previous = useQuery({ ...reads.previousMeasure, enabled: hasShown && isCompared });
  const ttft = useQuery({ ...reads.ttft, enabled: hasShown });
  const throughput = useQuery({ ...reads.throughput, enabled: hasShown });
  const coverage = useQuery({ ...reads.coverage, enabled: hasShown });
  const slow = useQuery({ ...reads.slow, enabled: hasShown });
  const [requestData, ttftData, throughputData, coverageData, slowData] = [
    request,
    ttft,
    throughput,
    coverage,
    slow,
  ].map((query) => query.data?.data);
  const previousData = isCompared ? previous.data?.data : null;
  const rows =
    requestData === undefined ||
    ttftData === undefined ||
    throughputData === undefined ||
    coverageData === undefined ||
    slowData === undefined ||
    previousData === undefined
      ? null
      : modelRows({
          request: requestData,
          previousMeasure: previousData,
          ttft: ttftData,
          throughput: throughputData,
          coverage: coverageData,
          slow: slowData,
        })
          .filter((row) => row.duration.p50 !== null)
          .toSorted((a, b) => b.calls - a.calls)
          .slice(0, ROW_COUNT);
  // The scale ends at the slowest p95, the last mark drawn.
  const scale =
    rows === null
      ? null
      : spreadScale(rows.map((row) => ({ ...row.duration, p99: row.duration.p95 })));
  const sorted =
    rows === null
      ? null
      : sortedRows(
          rows,
          (row) => {
            switch (sort.key) {
              case "model":
                return modelName(row.model);
              case "spread":
                return row.duration.p50;
              case "p95":
                return row.duration.p95;
              case "change":
                return row.duration.p95 === null || row.previousP95Ms === null
                  ? null
                  : row.duration.p95 - row.previousP95Ms;
              default: {
                const unknown: never = sort.key;
                throw new Error(`cannot sort latency by ${String(unknown)}`);
              }
            }
          },
          sort.direction,
        );
  const failure = failureOf([
    request,
    ttft,
    throughput,
    coverage,
    slow,
    ...(isCompared ? [previous] : []),
  ]);
  const importing = useImportingMessage();
  let state = panelState(failure, { isPageStale: false });
  if (rows === null && failure === null) state = { status: "pending" };
  else if (rows !== null && rows.length === 0)
    state = { status: "empty", message: importing ?? "No timed model calls in this range" };
  return (
    <Panel
      ref={ref}
      title="Latency"
      sub="request time"
      state={state}
      emptySize="compact"
      skeleton={<HeadedSkeleton rows={ROW_COUNT} />}
      body="flush"
      info={
        <InfoTip label="About latency">
          The busiest models' request time on one log scale: the dot is p50, the tick p95. Change
          compares p95 with the previous period.
        </InfoTip>
      }
      actions={
        <Link to="/latency" className="text-xs text-muted-foreground hover:text-foreground">
          Latency
        </Link>
      }
    >
      {sorted !== null && scale !== null && (
        <Table density="responsive">
          <SortableHeader
            columns={latencyColumns(<SpreadTicks scale={scale} />)}
            headerSort={headerSort}
          />
          <TableBody>
            {sorted.map((row) => (
              <TableRow key={row.id}>
                <TableCell>
                  <span className="flex min-w-0 items-center gap-3">
                    <HarnessMark harness={row.harness} />
                    <TruncatedText {...(row.model === null ? {} : { tip: row.model })}>
                      {modelName(row.model)}
                    </TruncatedText>
                  </span>
                </TableCell>
                <TableCell variant="chart">
                  <span
                    // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the spread is drawn in spans, which have no image source; role=img makes it one picture with a name
                    role="img"
                    aria-label={`p50 ${row.duration.p50 === null ? NO_VALUE : formatDuration(row.duration.p50)}, p95 ${row.duration.p95 === null ? NO_VALUE : formatDuration(row.duration.p95)}`}
                    className="flex"
                  >
                    <Spread
                      percentiles={row.duration}
                      scale={scale}
                      fill={seriesColor("model", row.model ?? "", 0, theme)}
                    />
                  </span>
                </TableCell>
                <TableCell variant="numeric">
                  {row.duration.p95 === null ? NO_VALUE : formatDuration(row.duration.p95)}
                </TableCell>
                <TableCell
                  variant="numeric"
                  className="@max-[24rem]:[&_[data-slot=delta-percent]]:hidden"
                >
                  {changeCell(row.duration.p95, row.previousP95Ms, { unit: "ms", worse: "up" })}
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}
    </Panel>
  );
}
