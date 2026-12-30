import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { formatValue } from "#/components/charts/format";
import { StackedTimeChart } from "#/components/charts/stacked-time-chart";
import type { ChartState } from "#/components/charts/series";
import { Panel } from "#/components/ui/panel";
import { SkeletonRows } from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { useHasShown } from "#/lib/has-shown";
import { chartState } from "#/lib/metric-reads";
import type { ReadAt } from "#/lib/metric-reads";
import { failureOf, panelState } from "#/lib/refresh-failure";
import { inRangePhrase, rangePhrase } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import {
  ACTIVITY_DAYS,
  ACTIVITY_MEASURES,
  ACTIVITY_METRICS,
  BUSY_HOUR_COUNT,
  activityBars,
  activityShape,
  busiestHours,
  hourlyDays,
} from "./activity-data";
import type { ActivityMeasure, ActivityQuantity, BusyHour } from "./activity-data";
import { activityOptions, lastDaysRange } from "./token-queries";
import type { WidthStyle } from "#/lib/css-var-style";
import { useSpendBasis } from "#/lib/billing";

interface ActivityByHourProps {
  timeWindow: TimeWindow;
  at: ReadAt;
  /** The zone the range's words and the days are in. */
  phraseZone: string;
  isPageStale: boolean;
}

/**
 * New tokens, cost toward the top bar's basis or model calls per hour over the range's last 7 days as one mark per hour,
 * so the days' rhythm and its peaks read by height, not by shade, with its busiest hours as a table
 * beside; it reads once it shows, and only the measure picked.
 */
export function ActivityByHour({ timeWindow, at, phraseZone, isPageStale }: ActivityByHourProps) {
  const [ref, hasShown] = useHasShown();
  const [measure, setMeasure] = useState<ActivityMeasure>("tokens");
  const metric = ACTIVITY_METRICS[measure];
  const basis = useSpendBasis();
  const read = useQuery({ ...activityOptions(timeWindow, at, measure), enabled: hasShown });
  const shownRange = lastDaysRange(timeWindow.range, at.nowMs, {
    days: ACTIVITY_DAYS,
    timeZone: phraseZone,
  });
  const quantity: ActivityQuantity = measure === "spend" ? { measure, basis } : { measure };
  const hourly = chartState(read, (response) => hourlyDays(response, quantity));
  const bars = chartState(read, (response) => activityBars(response, quantity));
  return (
    <Panel
      ref={ref}
      title="Activity by hour"
      sub={rangePhrase(shownRange, phraseZone)}
      subWidth="wide"
      actions={
        <ToggleGroup
          variant="segmented"
          size="sm"
          aria-label="Activity measure"
          value={[measure]}
          onValueChange={([pressed]) => {
            const option = ACTIVITY_MEASURES.find((candidate) => candidate === pressed);
            if (option !== undefined) setMeasure(option);
          }}
        >
          {ACTIVITY_MEASURES.map((option) => (
            <ToggleGroupItem key={option} value={option}>
              {ACTIVITY_METRICS[option].name}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      }
      body="flush"
      state={panelState(failureOf([read]), { isPageStale })}
    >
      {/* A figure paired with its table (web/DESIGN.md "Sections"): the chart centred in the left
          half, the table edge to edge in the right, stacked on a narrow width. */}
      <div className="grid md:has-[table]:grid-cols-2">
        <div className="flex min-w-0 flex-col justify-center px-5 py-(--section-head-gap)">
          <StackedTimeChart
            state={bars}
            label={`${metric.name} by hour`}
            emptyMessage={`No ${metric.valueLabel} ${inRangePhrase(shownRange, phraseZone)}`}
            unit={metric.unit}
            {...(measure === "spend" ? { moneyKind: basis } : {})}
            colorBy={measure === "spend" ? "neutral" : "accent"}
            shape={bars.status === "success" ? activityShape(bars.data.times.length) : "bars"}
            size="default"
            legend={measure === "spend" ? "key" : "none"}
          />
        </div>
        <div className="min-w-0 empty:hidden">
          <BusiestHours
            measure={measure}
            hours={
              hourly.status === "success"
                ? { status: "success", data: busiestHours(hourly.data) }
                : hourly
            }
          />
        </div>
      </div>
    </Panel>
  );
}

/**
 * The chart's busiest hours as a table, a skeleton of it while they load; nothing when the
 * chart is empty or failed, which the chart says.
 */
function BusiestHours({
  measure,
  hours,
}: {
  measure: ActivityMeasure;
  hours: ChartState<readonly BusyHour[]>;
}) {
  if (hours.status === "error" || (hours.status === "success" && hours.data.length === 0)) {
    return null;
  }
  const metric = ACTIVITY_METRICS[measure];
  const columns = [
    { key: "hour", label: "Busiest hour", isNumeric: false, className: "" },
    { key: "value", label: metric.name, isNumeric: true, className: "" },
    { key: "bar", label: "", isNumeric: false, className: "" },
  ] as const satisfies ReadonlyArray<Column<string>>;
  // The rows' bars share the busiest hour's scale; the bar column takes the half's spare width, so
  // each hour stays beside its value (web/DESIGN.md "Sections").
  const max = hours.status === "success" ? Math.max(...hours.data.map((hour) => hour.value)) : 0;
  return (
    <Table
      scroll="page"
      aria-label="Busiest hours"
      aria-busy={hours.status === "pending" || undefined}
    >
      <TableHeader>
        <TableRow>
          {columns.map((column) => (
            <TableHead
              key={column.key}
              variant={column.isNumeric ? "numeric" : "default"}
              isFill={column.key === "bar"}
            >
              {column.label}
            </TableHead>
          ))}
        </TableRow>
      </TableHeader>
      <TableBody>
        {hours.status === "pending" ? (
          <SkeletonRows columns={columns} count={BUSY_HOUR_COUNT} />
        ) : (
          hours.data.map((hour) => {
            const bar: WidthStyle = { "--w": `${String(max > 0 ? (hour.value / max) * 100 : 0)}%` };
            return (
              <TableRow key={hour.label}>
                <TableCell>
                  <span className="text-xs tabular-nums">{hour.label}</span>
                </TableCell>
                <TableCell variant="numeric">{formatValue(hour.value, metric.unit)}</TableCell>
                <TableCell variant="chart" aria-hidden="true">
                  <span className="block h-2 w-(--w) bg-fg-1" style={bar} />
                </TableCell>
              </TableRow>
            );
          })
        )}
      </TableBody>
    </Table>
  );
}
