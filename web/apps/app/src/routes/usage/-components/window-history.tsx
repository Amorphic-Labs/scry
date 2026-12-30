import { useQuery } from "@tanstack/react-query";
import { cn } from "cn";
import type { TimeSeriesData } from "#/components/charts/options";
import type { ChartState } from "#/components/charts/series";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import { HarnessBadge } from "#/components/ui/harness-badge";
import { Panel } from "#/components/ui/panel";
import { Skeleton } from "#/components/ui/skeleton";
import { Button } from "#/components/ui/button";
import { WarningTip } from "#/components/ui/info-tip";
import { useHasShown } from "#/lib/has-shown";
import { bucketedTimes, chartState } from "#/lib/metric-reads";
import type { ReadAt } from "#/lib/metric-reads";
import { failureOf } from "#/lib/refresh-failure";
import type { TimeWindow } from "#/lib/time-range";
import { stateOf } from "./panel-state";
import { loginCharts, loginMeters, quotaLogins } from "./quota-data";
import type { QuotaLogin } from "./quota-data";
import { quotaHintOptions, quotaHistoryOptions } from "./quota-queries";

/**
 * The share a window is flagged at, as the seeded "Quota window nearly used" monitor fires; keep it
 * in step with that monitor's threshold in the built-in monitors migration.
 */
const NEARLY_USED_PERCENT = 90;

interface WindowHistoryProps {
  timeWindow: TimeWindow;
  at: ReadAt;
  /** The range in words after a noun, such as "in the last 7 days". */
  inRange: string;
  isPageStale: boolean;
}

/**
 * Each login's windows' used share over the range, one chart per login, with a mark at each reset,
 * each window's even pace dashed and the nearly-used line; it reads once it shows.
 */
export function WindowHistory({ timeWindow, at, inRange, isPageStale }: WindowHistoryProps) {
  const [ref, hasShown] = useHasShown();
  const options = quotaHistoryOptions(timeWindow, at);
  // QuotaNow reads the current windows when either panel shows. Follow its answer without
  // starting a second request if the first failed as the reader scrolled between the two.
  const routeHint = useQuery({ ...quotaHintOptions(), enabled: false });
  const usedBuckets = useQuery({ ...options.usedBuckets, enabled: hasShown });
  const resetBuckets = useQuery({ ...options.resetBuckets, enabled: hasShown });
  const hint = routeHint.data?.data;
  const meters = hint === undefined ? [] : loginMeters(hint, routeHint.dataUpdatedAt);
  const charts =
    usedBuckets.data === undefined
      ? null
      : // The range ends when the chart was read, so a reset after that hasn't happened yet.
        loginCharts(usedBuckets.data.data, resetBuckets.data?.data, usedBuckets.dataUpdatedAt);
  const logins = quotaLogins(meters, charts ?? new Map());
  const chartOf = (login: QuotaLogin): ChartState<TimeSeriesData> =>
    chartState(
      usedBuckets,
      (response) => charts?.get(login.id)?.lines ?? { ...bucketedTimes(response), series: [] },
    );
  // Without the resets the charts lose their reset marks and even pace, not their readings.
  const resetsFailure = resetBuckets.data === undefined ? failureOf([resetBuckets]) : null;
  const state = stateOf([usedBuckets], {
    emptyMessage: logins.length === 0 ? `No quota samples ${inRange}` : null,
    isPageStale,
  });

  return (
    <Panel
      ref={ref}
      title="Window history"
      {...(resetsFailure === null
        ? {}
        : {
            info: (
              <WarningTip
                message={`The window resets couldn't load (${resetsFailure.message}), so the charts show no reset marks or even pace.`}
                action={
                  <Button size="xs" onClick={resetsFailure.onRetry}>
                    Retry
                  </Button>
                }
              />
            ),
          })}
      body="flush"
      state={state}
      skeleton={
        <div aria-hidden="true" className="grid lg:grid-cols-2">
          {([48, 40] as const).map((width) => (
            <div key={width} className="min-w-0 px-5 py-(--section-head-gap)">
              <span className="mb-1 flex h-5 items-center">
                <Skeleton className="h-3" width={width} />
              </span>
              <TimeSeriesChart
                state={{ status: "pending" }}
                label="Used share by window"
                emptyMessage=""
                unit="percent"
                colorBy="neutral"
                size="short"
              />
            </div>
          ))}
        </div>
      }
    >
      {/* Two logins to a row, each padded as a section, so the columns start on the page's 1:1
          seam below; a third wraps to a new row, and one login takes the width. */}
      <div className={cn("grid", logins.length > 1 && "lg:grid-cols-2")}>
        {logins.map((login) => (
          <section key={login.id} className="min-w-0 px-5 py-(--section-head-gap)">
            <h3 className="mb-1 flex h-5 min-w-0 items-center gap-2 text-sm">
              {login.knownHarness !== null && <HarnessBadge harness={login.knownHarness} />}
              {login.name}
            </h3>
            {login.windows === null && hint !== undefined && (
              <p className="mb-1 text-xs text-muted-foreground">
                No reading in the last {hint.readings_days} days
              </p>
            )}
            <TimeSeriesChart
              state={chartOf(login)}
              label={`${login.name}'s used share by window`}
              emptyMessage={`No quota samples ${inRange}`}
              unit="percent"
              colorBy="neutral"
              lines="straight"
              size="short"
              yMax={100}
              thresholds={[
                { value: NEARLY_USED_PERCENT, label: `${NEARLY_USED_PERCENT}%`, level: "critical" },
              ]}
              events={charts?.get(login.id)?.resets ?? []}
            />
          </section>
        ))}
      </div>
    </Panel>
  );
}
