import { windowMinutes } from "#/lib/quota-window";
import { useQuery } from "@tanstack/react-query";
import { cn } from "cn";
import { formatPercent } from "#/components/charts/format";
import { PanelError } from "#/components/ui/panel-error";
import { CardNote, CardRow, CardTitle } from "#/components/ui/hover-card";
import { InlineTip } from "#/components/ui/inline-tip";
import { MoneyCell } from "#/components/ui/money-cell";
import { MoneySplit } from "#/components/ui/money-split";
import { Skeleton } from "#/components/ui/skeleton";
import { TruncatedText } from "#/components/ui/truncated-text";
import {
  BILLING_UNKNOWN_REASON,
  SPEND_BASIS_EMPTY_PHRASES,
  SPEND_BASIS_LONG_NAMES,
  useSpendBasis,
} from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import type { WidthStyle } from "#/lib/css-var-style";

import type { MetricQuery } from "#/lib/metric-reads";
import { failureOf } from "#/lib/refresh-failure";
import {
  clampPercent,
  earlierWindowPeriods,
  formatPeriodSpan,
  formatWindowStart,
  periodHistoryDays,
  windowModelBreakdown,
} from "#/routes/usage/-components/quota-data";
import type {
  EarlierPeriod,
  LoginMeters,
  WindowMeter,
  WindowTarget,
  QuotaClocks,
} from "#/routes/usage/-components/quota-data";
import { windowModelBreakdownOptions } from "#/routes/usage/-components/quota-queries";
import { useQuotaPeriods } from "./quota-periods";

interface QuotaWindowDetailProps {
  login: LoginMeters;
  meter: WindowMeter;
  clocks: QuotaClocks;
  /** When the route hint was read. */
  nowMs: number;
  /** The window's pace text for narrow widths where the Pace column is hidden. */
  paceText: string;
  /** Nominal start of the current window in epoch ms, or null when unknown. */
  openedMs: number | null;
}

/**
 * Lazy per-window detail mounted only while a Home quota row is expanded: the last 3 earlier
 * periods' final provider-reported share and that
 * account's current-window model cost on the global basis (`usage.cost_estimated`).
 */
export function QuotaWindowDetail({
  login,
  meter,
  clocks,
  nowMs,
  paceText,
  openedMs,
}: QuotaWindowDetailProps) {
  const basis = useSpendBasis();
  const target = { harness: login.harness, account: login.account, window: meter.window };
  const modelQuery = useQuery(windowModelBreakdownOptions(login, openedMs, nowMs));

  return (
    <div className="flex flex-col gap-3 py-1 text-xs">
      {/* On narrow screens where the Pace column hides, keep pace and open time visible here. */}
      <p className="hidden text-muted-foreground @max-[23rem]/table:block">
        {paceText}
        {openedMs !== null && ` · Opened ${clocks.weekdayClock.format(openedMs)}`}
      </p>
      <div className="grid gap-x-6 gap-y-3 @lg/table:grid-cols-2">
        <EarlierPeriodsSection target={target} meter={meter} clocks={clocks} nowMs={nowMs} />
        <ModelBreakdownSection
          login={login}
          meter={meter}
          openedMs={openedMs}
          clocks={clocks}
          nowMs={nowMs}
          basis={basis}
          modelQuery={modelQuery}
        />
      </div>
    </div>
  );
}

function EarlierPeriodsSection({
  target,
  meter,
  clocks,
  nowMs,
}: {
  target: WindowTarget;
  meter: WindowMeter;
  clocks: QuotaClocks;
  nowMs: number;
}) {
  const reset = meter.tightness.resets_at;
  const history = useQuotaPeriods(target, reset, nowMs);
  const failure = failureOf([history]);
  const minutes = windowMinutes(target.window);
  const lookbackDays = periodHistoryDays(target.window);
  const currentResetMs = reset === null ? null : Date.parse(reset);
  const periods =
    history.data === undefined
      ? null
      : earlierWindowPeriods(history.data, target.window, { currentResetMs, nowMs });

  return (
    <section
      aria-label="Previous periods"
      className="flex max-w-legend-measure min-w-0 flex-col gap-1.5"
    >
      <div className="flex items-baseline justify-between gap-2">
        <h3 className="font-medium text-muted-foreground">Previous periods</h3>
        <span className="text-right text-muted-foreground">Quota used at last reading</span>
      </div>
      {failure !== null && <PanelError {...failure} />}
      {periods === null && failure === null && <DetailSkeleton rows={3} />}
      {periods !== null && periods.length === 0 && (
        <p className="text-muted-foreground">No earlier periods in the last {lookbackDays} days</p>
      )}
      {periods !== null && periods.length > 0 && (
        <ul className="flex flex-col gap-1.5">
          {periods.map((period) => (
            <EarlierPeriodRow
              key={`${String(period.resetMs)}-${String(period.endMs)}`}
              period={period}
              minutes={minutes}
              clocks={clocks}
              nowMs={nowMs}
            />
          ))}
        </ul>
      )}
    </section>
  );
}

function EarlierPeriodRow({
  period,
  minutes,
  clocks,
  nowMs,
}: {
  period: EarlierPeriod;
  minutes: number | null;
  clocks: QuotaClocks;
  nowMs: number;
}) {
  const label = formatPeriodSpan(period, minutes, nowMs, clocks);
  const fill: WidthStyle = { "--w": `${String(clampPercent(period.usedPercent))}%` };
  return (
    <li className="flex min-w-0 items-center gap-2">
      <span className="min-w-0 flex-1 truncate text-muted-foreground">
        {label}
        {period.isEarlyReset && (
          <InlineTip
            tip={
              <>
                <CardTitle>Reset early</CardTitle>
                <CardRow name="Scheduled reset">
                  {clocks.weekdayClock.format(period.resetMs)}
                </CardRow>
                <CardRow name="Ended by">{clocks.weekdayClock.format(period.endMs)}</CardRow>
              </>
            }
          >
            <span className="ml-1 text-fg-3">(early)</span>
          </InlineTip>
        )}
      </span>
      <span
        aria-hidden="true"
        className="relative h-1.5 w-16 shrink-0 bg-bg-3 @max-[23rem]/table:w-12"
      >
        <span
          className={cn(
            "absolute inset-y-0 left-0 w-(--w)",
            period.usedPercent >= 100 ? "bg-critical" : "bg-neutral-2",
          )}
          style={fill}
        />
      </span>
      <span className="w-10 shrink-0 text-right text-foreground tabular-nums">
        {formatPercent(period.usedPercent)}
      </span>
    </li>
  );
}

function modelUnavailableMessage(
  login: LoginMeters,
  meter: WindowMeter,
  openedMs: number | null,
  nowMs: number,
): string | null {
  if (login.account === null) return "Account unknown — model cost not attributed";
  if (openedMs === null) {
    return meter.tightness.resets_at === null ? "Window isn't open" : "Window length unknown";
  }
  if (nowMs <= openedMs) return "No cost recorded yet";
  return null;
}

function ModelBreakdownSection({
  login,
  meter,
  openedMs,
  clocks,
  nowMs,
  basis,
  modelQuery,
}: {
  login: LoginMeters;
  meter: WindowMeter;
  openedMs: number | null;
  clocks: QuotaClocks;
  nowMs: number;
  basis: SpendBasis;
  modelQuery: MetricQuery;
}) {
  const unavailable = modelUnavailableMessage(login, meter, openedMs, nowMs);
  const startLabel = openedMs === null ? null : formatWindowStart(openedMs, nowMs, clocks);
  const response = modelQuery.data?.data;
  const failure = unavailable === null ? failureOf([modelQuery]) : null;
  const breakdown =
    unavailable !== null || response === undefined
      ? null
      : windowModelBreakdown(response, login, basis);

  return (
    <section
      aria-label="Models in current window"
      className="flex max-w-legend-measure min-w-0 flex-col gap-1.5"
    >
      <div className="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-1">
        <h3 className="font-medium text-muted-foreground">Models</h3>
        <span className="text-muted-foreground">
          {SPEND_BASIS_LONG_NAMES[basis]}
          {startLabel !== null && ` since ${startLabel}`}
        </span>
      </div>
      {unavailable !== null && <p className="text-muted-foreground">{unavailable}</p>}
      {unavailable === null && failure !== null && <PanelError {...failure} />}
      {unavailable === null && breakdown === null && failure === null && (
        <DetailSkeleton rows={3} />
      )}
      {breakdown !== null && breakdown.models.length === 0 && (
        <p className="text-muted-foreground">
          {breakdown.hasAnySpend
            ? `${SPEND_BASIS_EMPTY_PHRASES[basis]} since ${startLabel ?? "window start"}`
            : `No cost recorded since ${startLabel ?? "window start"}`}
        </p>
      )}
      {breakdown !== null && breakdown.models.length > 0 && (
        <ul className="flex flex-col gap-1.5">
          {breakdown.models.map((row) => (
            <li
              key={row.model ?? "unknown"}
              className="flex min-w-0 items-baseline justify-between gap-3"
            >
              <TruncatedText
                className="min-w-0 text-foreground"
                {...(row.model !== null && row.model !== row.label ? { tip: row.model } : {})}
              >
                {row.label}
              </TruncatedText>
              <InlineTip
                tip={
                  <>
                    <MoneySplit name={row.label} amounts={row.amounts} />
                    {row.amounts.unknown > 0 && <CardNote>{BILLING_UNKNOWN_REASON}</CardNote>}
                  </>
                }
              >
                <span className="shrink-0 text-foreground">
                  <MoneyCell amounts={row.amounts} />
                </span>
              </InlineTip>
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function DetailSkeleton({ rows }: { rows: number }) {
  return (
    <div aria-hidden="true" className="flex flex-col gap-2">
      {Array.from({ length: rows }, (_, index) => (
        <div key={index} className="flex items-center justify-between gap-4">
          <Skeleton className="h-3" width="1/2" />
          <Skeleton className="h-3" width={10} />
        </div>
      ))}
    </div>
  );
}
