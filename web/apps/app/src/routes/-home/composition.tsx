import { useQuery } from "@tanstack/react-query";
import { useRef } from "react";
import { focusSeries } from "#/components/charts/legend-focus";
import type { CSSProperties } from "react";
import { formatCount, formatShare } from "#/components/charts/format";
import { CardNote } from "#/components/ui/hover-card";
import { InfoTip } from "#/components/ui/info-tip";
import { MoneyFigure } from "#/components/ui/money-cell";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { Skeleton } from "#/components/ui/skeleton";
import { Swatch } from "#/components/ui/swatch";
import {
  SPEND_BASIS_EMPTY_PHRASES,
  basisAmount,
  compactMoneyText,
  presentBillingKinds,
  useSpendBasis,
} from "#/lib/billing";
import type { MoneyKind } from "#/lib/billing";
import { useHasShown } from "#/lib/has-shown";
import { useImportingMessage } from "#/lib/history-import";
import { failureOf, panelState } from "#/lib/refresh-failure";
import type { Failure } from "#/lib/refresh-failure";
import type { TimeWindow } from "#/lib/time-range";
import { basisResponse, billingAmounts } from "#/routes/usage/-components/usage-data";
import { figureAnswer } from "#/routes/usage/-components/usage-queries";
import {
  cacheReadSummary,
  segmentTotal,
  speedCosts,
  speedNewTokens,
  tokenTypeCosts,
  compositionOptions,
  tokenTypeCounts,
} from "./composition-data";
import type { CacheReadSummary, CompositionSegment } from "./composition-data";
import type { HomeMetric } from "./home-trend";
import { useHomeFigures } from "./home-queries";
import { useBreakdown } from "./use-breakdown";

interface CompositionProps {
  timeWindow: TimeWindow;
  nowMs: number;
  timeZone: string | undefined;
  metric: HomeMetric;
}

/** A bar slice's flex weight and fill colour, read by `flex-(--part-size)` and `bg-(--fill)`. */
interface SliceStyle extends CSSProperties {
  "--part-size": number;
  "--fill": string;
}

interface SectionCopy {
  readonly tokenTypeTitle: string;
  readonly tokenTypeSub: string | undefined;
  readonly tokenTypeInfo: string;
  readonly speedTitle: string;
  readonly speedSub: string | undefined;
  readonly speedInfo: string;
}

function sectionCopy(metric: CompositionProps["metric"]): SectionCopy {
  switch (metric) {
    case "spend":
      return {
        tokenTypeTitle: "Cost by token type",
        tokenTypeSub: undefined,
        tokenTypeInfo:
          "Each token type's cost summed directly from priced call lines at their own rates under the selected cost basis.",
        speedTitle: "Cost by speed",
        speedSub: undefined,
        speedInfo:
          "Estimated cost grouped by each call's served or requested speed under the selected cost basis.",
      };
    case "tokens":
      return {
        tokenTypeTitle: "Tokens by type",
        tokenTypeSub: "all processed",
        tokenTypeInfo: "All tokens processed in this range, including cache reads.",
        speedTitle: "Tokens by speed",
        speedSub: "new tokens",
        speedInfo:
          "New tokens (output, uncached input and cache writes, excluding cache reads) grouped by each call's speed.",
      };
    default: {
      const unknown: never = metric;
      throw new Error(`cannot format composition metric ${String(unknown)}`);
    }
  }
}

/** Computes a composition panel's state: pending until ready, empty when absent, or error/success. */
function compositionPanelState({
  isPending,
  failure,
  emptyMessage,
}: {
  isPending: boolean;
  failure: Failure | null;
  emptyMessage: string | null;
}): PanelState {
  if (isPending && failure === null) return { status: "pending" };
  if (emptyMessage !== null) return { status: "empty", message: emptyMessage };
  return panelState(failure, { isPageStale: false });
}

/**
 * Home's composition pair directly below the main trend: token-type composition on the left and
 * speed composition on the right, each as a flat section with a compact segmented horizontal bar
 * and aligned amounts. In spend mode, token-type costs load lazily once scrolled into view from one
 * read-only query over `llm_usage_lines`, respecting the top bar's cost basis; speed and token
 * totals reuse `useHomeFigures`.
 */
export function Composition({ timeWindow, nowMs, timeZone, metric }: CompositionProps) {
  const basis = useSpendBasis();
  const importing = useImportingMessage();
  const figuresQuery = useHomeFigures(timeWindow, nowMs, timeZone);
  const [ref, hasShown] = useHasShown();

  const figures = figuresQuery.data?.data;
  const tokensTotal =
    figures === undefined ? undefined : figureAnswer(figures, "tokens").current.total;
  const spendTotal =
    metric === "spend" && figures !== undefined
      ? figureAnswer(figures, "spend").current.total
      : undefined;

  const amounts = spendTotal === undefined ? null : billingAmounts(spendTotal);
  const hasAnySpend = amounts === null ? null : presentBillingKinds(amounts).length > 0;
  const basisTotal = amounts === null ? null : basisAmount(amounts, basis);
  const isEmptyBasis = metric === "spend" && hasAnySpend === true && basisTotal === 0;
  const needsCosts = metric === "spend" && hasAnySpend === true && !isEmptyBasis;
  const tokenTypeCostsQuery = useQuery({
    ...compositionOptions(timeWindow, spendTotal),
    enabled: needsCosts && hasShown,
  });
  const costs = useBreakdown({
    panel: "token-costs",
    timeWindow,
    timeZone,
    current:
      needsCosts && tokensTotal !== undefined && tokenTypeCostsQuery.data !== undefined
        ? { tokensTotal, result: tokenTypeCostsQuery.data.data }
        : undefined,
    queries: [figuresQuery, tokenTypeCostsQuery],
  });
  const shownTokens = needsCosts ? costs.data?.tokensTotal : tokensTotal;
  const cacheReads =
    shownTokens === undefined
      ? null
      : cacheReadSummary(metric === "spend" ? basisResponse(shownTokens, basis) : shownTokens);

  const tokenCostResult = needsCosts ? costs.data?.result : undefined;
  const tokenCostBreakdown =
    metric === "spend" && tokenCostResult !== undefined
      ? tokenTypeCosts(tokenCostResult, basis)
      : null;

  // Token-type section state and segments.
  let tokenSegments: readonly CompositionSegment[] | null = null;
  if (metric === "spend") {
    tokenSegments = tokenCostBreakdown?.segments ?? null;
  } else if (tokensTotal !== undefined) {
    tokenSegments = tokenTypeCounts(tokensTotal);
  }
  const tokenTypeFailure = needsCosts ? costs.failure : failureOf([figuresQuery]);
  const isTokenTypePending = needsCosts ? costs.isPending : figuresQuery.status === "pending";

  let tokenTypeEmpty: string | null = null;
  if (metric === "spend") {
    if (hasAnySpend === false) tokenTypeEmpty = importing ?? "No spend in this range";
  } else if (cacheReads !== null && cacheReads.processedTokens === 0) {
    tokenTypeEmpty = importing ?? "No tokens in this range";
  }

  // Speed section state and segments (always served from `useHomeFigures`).
  let speedSegments: readonly CompositionSegment[] | null = null;
  if (metric === "spend") {
    if (spendTotal !== undefined) speedSegments = speedCosts(spendTotal, basis);
  } else if (tokensTotal !== undefined) {
    speedSegments = speedNewTokens(tokensTotal);
  }
  const speedFailure = failureOf([figuresQuery]);
  const isSpeedPending = figuresQuery.status === "pending";

  let speedEmpty: string | null = null;
  if (metric === "spend") {
    if (hasAnySpend === false) speedEmpty = importing ?? "No spend in this range";
  } else if (cacheReads !== null && cacheReads.processedTokens === 0) {
    speedEmpty = importing ?? "No tokens in this range";
  } else if (speedSegments !== null && speedSegments.length === 0) {
    speedEmpty = importing ?? "No new tokens in this range";
  }

  const copy = sectionCopy(metric);
  const cachePriceDifferenceUsd =
    metric === "spend" && !isEmptyBasis
      ? (tokenCostBreakdown?.cachePriceDifferenceUsd ?? null)
      : null;

  const format: ValueFormat =
    metric === "spend" ? { kind: "money", moneyKind: basis } : { kind: "tokens" };

  return (
    // On desktop the sections have no boxes, so their grid cells own the fill and clipping.
    // The footer spans both columns there and stays with token type on phones.
    <div
      ref={ref}
      className="grid grid-cols-1 section-gap lg:grid-flow-col lg:grid-cols-home lg:grid-rows-breakdowns lg:gap-y-0 [&_footer]:border-t [&_footer]:border-border lg:[&>section]:contents lg:[&>section]:overflow-visible lg:[&>section>*]:min-w-0 lg:[&>section>*]:overflow-clip lg:[&>section>*]:bg-card"
    >
      <Panel
        title={copy.tokenTypeTitle}
        {...(copy.tokenTypeSub === undefined ? {} : { sub: copy.tokenTypeSub })}
        info={
          <InfoTip label={`About ${copy.tokenTypeTitle.toLowerCase()}`}>
            {copy.tokenTypeInfo}
          </InfoTip>
        }
        state={compositionPanelState({
          isPending: isTokenTypePending,
          failure: tokenTypeFailure,
          emptyMessage: tokenTypeEmpty,
        })}
        emptySize="compact"
        footer={
          cacheReads !== null && !isEmptyBasis && tokenTypeEmpty === null && tokenSegments !== null
            ? cacheReadNote({ summary: cacheReads, priceDifferenceUsd: cachePriceDifferenceUsd })
            : undefined
        }
        footerClassName="lg:col-span-full lg:row-start-3"
        skeleton={<CompositionSkeleton rows={4} />}
        body="flush"
      >
        {isEmptyBasis ? (
          <EmptyBasisMessage basis={basis} />
        ) : (
          tokenSegments !== null && (
            <BreakdownSection
              label={copy.tokenTypeTitle}
              segments={tokenSegments}
              format={format}
              emptyFallback="No priced token costs in this range"
            />
          )
        )}
      </Panel>
      <Panel
        title={copy.speedTitle}
        {...(copy.speedSub === undefined ? {} : { sub: copy.speedSub })}
        info={<InfoTip label={`About ${copy.speedTitle.toLowerCase()}`}>{copy.speedInfo}</InfoTip>}
        state={compositionPanelState({
          isPending: isSpeedPending,
          failure: speedFailure,
          emptyMessage: speedEmpty,
        })}
        emptySize="compact"
        skeleton={<CompositionSkeleton rows={2} />}
        body="flush"
      >
        {isEmptyBasis ? (
          <EmptyBasisMessage basis={basis} />
        ) : (
          speedSegments !== null && (
            <BreakdownSection
              label={copy.speedTitle}
              segments={speedSegments}
              format={format}
              emptyFallback="No speed breakdown in this range"
            />
          )
        )}
      </Panel>
    </div>
  );
}

type ValueFormat =
  | { readonly kind: "money"; readonly moneyKind: MoneyKind }
  | { readonly kind: "tokens" };

const BREAKDOWN_GRID =
  "grid grid-cols-breakdown justify-start gap-x-2 px-3 pb-2 text-xs @min-[35rem]/breakdown:has-[>:nth-child(4)]:grid-cols-breakdown-pair";
const BREAKDOWN_ROW = "col-span-3 grid h-6 grid-cols-subgrid items-center";

/** Compact segmented horizontal bar above aligned key rows whose hover dims sibling slices. */
function BreakdownSection({
  label,
  segments,
  format,
  emptyFallback,
}: {
  label: string;
  segments: readonly CompositionSegment[];
  format: ValueFormat;
  emptyFallback: string;
}) {
  const root = useRef<HTMLDivElement>(null);
  const total = segmentTotal(segments);
  const positive = segments.filter((segment) => segment.amount > 0);
  if (total <= 0) {
    return <p className="px-5 py-3 text-sm text-muted-foreground">{emptyFallback}</p>;
  }
  return (
    <div ref={root} className="group/composition @container/breakdown flex flex-col">
      <div className="px-5 pt-4 pb-2">
        <div aria-hidden="true" className="flex h-2 w-full gap-px overflow-hidden bg-muted">
          {positive.map((segment) => {
            const style: SliceStyle = {
              "--part-size": segment.amount,
              "--fill": segment.color,
            };
            return (
              <div
                key={segment.key}
                data-series={segment.key}
                className="min-w-0 flex-(--part-size) bg-(--fill) group-data-focusing/composition:not-data-focused:opacity-30"
                style={style}
              />
            );
          })}
        </div>
      </div>
      <ul aria-label={label} className={BREAKDOWN_GRID}>
        {segments.map((segment) => {
          const share = Math.max(0, segment.amount) / total;
          return (
            <li
              key={segment.key}
              className={`${BREAKDOWN_ROW} hover:bg-accent`}
              onPointerEnter={() => focusSeries(root.current, segment.key)}
              onPointerLeave={() => focusSeries(root.current, null)}
            >
              <span className="flex min-w-0 items-center gap-2 px-2">
                <Swatch color={segment.color} />
                <span className="truncate text-foreground">{segment.label}</span>
              </span>
              <span className="shrink-0 text-right tabular-nums">
                {format.kind === "money" ? (
                  <MoneyFigure kind={format.moneyKind} dollars={segment.amount} />
                ) : (
                  formatCount(segment.amount)
                )}
              </span>
              <span className="pr-2 text-right text-muted-foreground tabular-nums">
                {formatShare(share)}
              </span>
            </li>
          );
        })}
      </ul>
    </div>
  );
}

/** Compact cache-reads readout with explanation and optional estimated API-price difference. */
function cacheReadNote({
  summary,
  priceDifferenceUsd,
}: {
  summary: CacheReadSummary;
  priceDifferenceUsd: number | null;
}) {
  if (summary.share === null) return undefined;
  return (
    <div className="flex min-h-10 w-full flex-wrap items-center gap-x-5 gap-y-1 py-2">
      <span className="inline-flex min-w-0 items-center gap-1">
        <span>
          Cache reads{" "}
          <span className="font-medium text-foreground tabular-nums">
            {formatShare(summary.share)}
          </span>{" "}
          of processed{" "}
          <span className="whitespace-nowrap tabular-nums">
            ({formatCount(summary.cacheReadTokens)} / {formatCount(summary.processedTokens)})
          </span>
        </span>
        <InfoTip label="About cache reads">
          <p>
            Share of all processed tokens (uncached input, cache reads, cache writes and output)
            served from prompt cache.
          </p>
          {priceDifferenceUsd !== null && (
            <CardNote>
              The estimated API-price difference compares priced cache reads against each
              line&apos;s uncached input rate, minus the cache-write premium paid above uncached
              input. It uses API list prices under the selected cost basis and is not cash saved.
            </CardNote>
          )}
        </InfoTip>
      </span>
      {priceDifferenceUsd !== null && (
        <span className="tabular-nums">
          <span className="font-medium text-foreground">
            {compactMoneyText("total", priceDifferenceUsd)}
          </span>{" "}
          estimated cache savings <span className="sr-only">(API-price difference)</span>
        </span>
      )}
    </div>
  );
}

function EmptyBasisMessage({ basis }: { basis: keyof typeof SPEND_BASIS_EMPTY_PHRASES }) {
  return (
    <p className="px-5 py-3 text-sm text-muted-foreground">
      {SPEND_BASIS_EMPTY_PHRASES[basis]} in this range
    </p>
  );
}

/** Loading skeleton matching the segmented bar and compact rows at their exact height. */
function CompositionSkeleton({ rows }: { rows: number }) {
  const widths = [22, 16, 20, 14] as const;
  return (
    <div aria-hidden="true" className="@container/breakdown flex flex-col">
      <div className="px-5 pt-4 pb-2">
        <Skeleton className="h-2" shape="plot" />
      </div>
      <div className={BREAKDOWN_GRID}>
        {Array.from({ length: rows }, (_, index) => (
          <div key={index} className={BREAKDOWN_ROW}>
            <Skeleton className="ml-2 h-3" width={widths[index % widths.length] ?? 16} />
            <Skeleton className="h-3 w-12" />
            <Skeleton className="mr-2 h-3 w-8 justify-self-end" />
          </div>
        ))}
      </div>
    </div>
  );
}
