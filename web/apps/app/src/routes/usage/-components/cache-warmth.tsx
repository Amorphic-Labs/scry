import { useQuery } from "@tanstack/react-query";
import { formatCount, formatShare } from "#/components/charts/format";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { MoneyCell } from "#/components/ui/money-cell";
import { spendText, useSpendBasis } from "#/lib/billing";
import { useHasShown } from "#/lib/has-shown";
import { SLOW_READ } from "#/lib/slow-read";
import type { MetricResponseOutput } from "@scry/api/model";
import type { MetricQuery, ReadAt } from "#/lib/metric-reads";
import type { QueryRead } from "#/lib/refresh-failure";
import type { TimeWindow } from "#/lib/time-range";
import { stateOf } from "./panel-state";
import { coldCallsOptions } from "./token-queries";
import { billingAmounts, cacheWarmth } from "./usage-data";
import { metricTotalOptions } from "./usage-queries";

interface CacheWarmthPanelProps {
  timeWindow: TimeWindow;
  at: ReadAt;
  /** The page's figures read, whose state the calls follow. */
  figures: QueryRead;
  /** The calls per chart bucket over every call, which the cold calls are a share of. */
  calls: MetricResponseOutput | undefined;
  emptyMessage: string;
  isPageStale: boolean;
}

/**
 * How often calls arrived after their session's prompt cache went cold, so their prompt was
 * written again: the share over the range and per bucket, and an upper bound on what the rebuilds
 * cost (`usage.cache_rebuild_cost`, Claude Code only). A server without that metric answers 404,
 * which reads as not measured rather than as a failure. It reads once it shows.
 */
export function CacheWarmthPanel({
  timeWindow,
  at,
  figures,
  calls,
  emptyMessage,
  isPageStale,
}: CacheWarmthPanelProps) {
  const [ref, hasShown] = useHasShown();
  const cold = useQuery({
    ...coldCallsOptions(timeWindow, at, calls?.bucket ?? null),
    enabled: hasShown && calls !== undefined,
  });
  const rebuild = useQuery({
    ...metricTotalOptions(timeWindow, at.nowMs, "usage.cache_rebuild_cost"),
    meta: SLOW_READ,
    enabled: hasShown,
  });
  const rebuildResponse = rebuild.data?.data;
  const rebuildAmounts = rebuildResponse === undefined ? null : billingAmounts(rebuildResponse);
  const coldData = cold.data?.data;
  const warmth =
    coldData === undefined || calls === undefined ? null : cacheWarmth(coldData, calls);
  const basis = useSpendBasis();
  const state = stateOf([cold, figures], {
    emptyMessage: warmth !== null && warmth.calls === 0 ? emptyMessage : null,
    isPageStale,
  });
  return (
    <Panel
      ref={ref}
      title="Cache warmth"
      info={
        <InfoTip label="About cache warmth">
          {warmth === null
            ? null
            : `${formatCount(warmth.coldCalls)} of ${formatCount(warmth.calls)} calls came after their session's prompt cache went cold, so their prompt was written again. `}
          The rebuild cost is an upper bound, from Claude Code only
          {rebuildAmounts === null ? "" : `: ${spendText(rebuildAmounts, basis)}`}.
        </InfoTip>
      }
      sub="calls after the cache went cold"
      subWidth="wide"
      // Like Re-read ratio's beside it, the figures show once they load.
      context={
        warmth !== null && (
          <span className="tabular-nums">
            <span className="text-foreground">
              {formatShare(warmth.calls === 0 ? 0 : warmth.coldCalls / warmth.calls)}
            </span>{" "}
            cold
            <RebuildCost query={rebuild} />
          </span>
        )
      }
      body="padded"
      // The chart draws its own frame while the reads load, as Re-read ratio's beside it does.
      state={state.status === "pending" ? { status: "success" } : state}
    >
      <TimeSeriesChart
        state={warmth === null ? { status: "pending" } : { status: "success", data: warmth.chart }}
        label="Share of calls after the cache went cold"
        emptyMessage={emptyMessage}
        unit="percent"
        colorBy="accent"
        size="short"
        legend="none"
      />
    </Panel>
  );
}

/**
 * " · rebuilds ≤ $4.20", the rebuilds' upper-bound cost, "not measured" on a 404, or its failure;
 * nothing while it loads, so the line never ends on a separator.
 */
function RebuildCost({ query }: { query: MetricQuery }) {
  const response = query.data?.data;
  if (response !== undefined) {
    return (
      <>
        {" · "}rebuilds ≤{" "}
        <span className="text-foreground">
          <MoneyCell amounts={billingAmounts(response)} />
        </span>
      </>
    );
  }
  if (query.status === "error") {
    // A caveat, so a warning icon after the figures, not words (web/DESIGN.md "States").
    return (
      <WarningTip
        message={
          query.error.status === 404
            ? "This install doesn't measure the rebuild cost, so the line shows the cold share alone."
            : `The rebuild cost couldn't load (${query.error.message}), so the line shows the cold share alone.`
        }
      />
    );
  }
  return null;
}
