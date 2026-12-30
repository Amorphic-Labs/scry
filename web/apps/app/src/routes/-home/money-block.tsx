import type { MetricResponseOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { Panel } from "#/components/ui/panel";
import { Skeleton } from "#/components/ui/skeleton";
import type { PanelState } from "#/components/ui/panel";
import { MoneyRibbon } from "#/components/viz/money-ribbon";
import type { MoneyRibbonSegment } from "#/components/viz/money-ribbon";
import {
  SPEND_BASIS_EMPTY_PHRASES,
  basisAmount,
  isBasisKind,
  isBillingKind,
  presentBillingKinds,
  useSpendBasis,
} from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { useHasShown } from "#/lib/has-shown";
import { useImportingMessage } from "#/lib/history-import";
import { pointValue } from "#/lib/metric-reads";
import { dimensionOf } from "#/lib/metric-pages";
import { panelState } from "#/lib/refresh-failure";
import type { Failure } from "#/lib/refresh-failure";
import { subagentTypeName } from "#/lib/subagent-type";
import type { TimeWindow } from "#/lib/time-range";
import { billingAmounts } from "#/routes/usage/-components/usage-data";
import { figureAnswer } from "#/routes/usage/-components/usage-queries";
import { compositionOptions } from "./composition-data";
import { useHomeFigures, subagentSpendOptions } from "./home-queries";
import { starterParts } from "./starter-split";
import { useBreakdown } from "./use-breakdown";

interface MoneyBlockProps {
  timeWindow: TimeWindow;
  nowMs: number;
  timeZone: string | undefined;
}

/** How many subagent types the ribbon names before folding the rest into "Other subagents". */
const NAMED_TYPE_COUNT = 3;

/** Whether `series` of a spend split by `billing_kind` counts toward `basis`. */
function isBasisSeries(
  response: MetricResponseOutput,
  series: MetricResponseOutput["series"][number],
  basis: SpendBasis,
): boolean {
  const kind = dimensionOf(response, series, "billing_kind");
  return kind !== null && isBillingKind(kind) && isBasisKind(kind, basis);
}

/**
 * The range's spend toward `basis` split into the root sessions' own and each subagent type's,
 * largest types first: Claude Code attributes calls to the subagent they ran in, and the rest is
 * the roots' own.
 */
function spendParts(
  total: number,
  attributed: MetricResponseOutput,
  basis: SpendBasis,
): MoneyRibbonSegment[] {
  const byType = new Map<string, number>();
  for (const series of attributed.series) {
    const type = dimensionOf(attributed, series, "subagent_type");
    if (type === null || !isBasisSeries(attributed, series, basis)) continue;
    // A totals answer holds one point per series; a point with no value spent nothing.
    const amount = pointValue(attributed, series.points[0], "cost_estimated") ?? 0;
    byType.set(type, (byType.get(type) ?? 0) + amount);
  }
  const types = [...byType.entries()];
  types.sort(([nameA, a], [nameB, b]) => b - a || nameA.localeCompare(nameB));
  const subagents = types.reduce((sum, [, amount]) => sum + amount, 0);
  const named = types.slice(0, NAMED_TYPE_COUNT);
  const other = types.slice(NAMED_TYPE_COUNT).reduce((sum, [, amount]) => sum + amount, 0);
  return [
    { key: "own", label: "Own", amount: Math.max(0, total - subagents) },
    ...named.map(([type, amount]) => ({
      key: `type:${type}`,
      label: subagentTypeName(type),
      amount,
    })),
    ...(other > 0
      ? [{ key: "other", label: "Other subagents", amount: other, tone: "muted" as const }]
      : []),
  ];
}

/** The block's state: loading until its reads answer, empty for a range that spent nothing at all. */
function blockState({
  isPending,
  failure,
  hasSpend,
  importing,
}: {
  isPending: boolean;
  failure: Failure | null;
  hasSpend: boolean | null;
  /** What an empty block says while history is still being imported; null once it is all in. */
  importing: string | null;
}): PanelState {
  if (isPending && failure === null) return { status: "pending" };
  if (hasSpend === false && failure === null) {
    return { status: "empty", message: importing ?? "No spend in this range" };
  }
  return panelState(failure, { isPageStale: false });
}

/**
 * Where the range's money went toward the top bar's basis: as two 100% bars, roots against
 * subagents by type, and person against harness by who started the turn; Home draws spend per
 * bucket on its ruler (`SpendTrack`).
 */
export function MoneyBlock({ timeWindow, nowMs, timeZone }: MoneyBlockProps) {
  const basis = useSpendBasis();
  const importing = useImportingMessage();
  const figuresQuery = useHomeFigures(timeWindow, nowMs, timeZone);
  const [ref, hasShown] = useHasShown();
  const figures = figuresQuery.data?.data;
  const spend = figures === undefined ? undefined : figureAnswer(figures, "spend").current;
  const isEnabled = hasShown && spend !== undefined;
  const attributedQuery = useQuery({
    ...subagentSpendOptions(timeWindow, spend?.total),
    enabled: isEnabled,
  });
  const starterQuery = useQuery({
    ...compositionOptions(timeWindow, spend?.total),
    enabled: isEnabled,
  });
  const { data, failure, isPending } = useBreakdown({
    panel: "money",
    timeWindow,
    timeZone,
    current:
      spend !== undefined && attributedQuery.data !== undefined && starterQuery.data !== undefined
        ? {
            total: spend.total,
            attributed: attributedQuery.data.data,
            starter: starterQuery.data.data,
          }
        : undefined,
    queries: [figuresQuery, attributedQuery, starterQuery],
  });
  const amounts = data === undefined ? null : billingAmounts(data.total);
  // The block is empty only when the range spent nothing of any kind.
  const hasSpend = amounts === null ? null : presentBillingKinds(amounts).length > 0;
  const total = amounts === null ? null : basisAmount(amounts, basis);
  // A basis with nothing in it, such as plan value for API-key use alone, draws no ribbon.
  const parts =
    total === null || total === 0 || data === undefined
      ? null
      : spendParts(total, data.attributed, basis);
  return (
    <Panel
      ref={ref}
      title="Where the money went"
      state={blockState({ isPending, failure, hasSpend, importing })}
      emptySize="compact"
      skeleton={<RibbonSkeleton />}
      body="padded"
    >
      <div className="grid grid-cols-1 gap-4 lg:grid-cols-home lg:gap-10">
        {total === 0 && (
          <p className="text-sm text-muted-foreground">
            {SPEND_BASIS_EMPTY_PHRASES[basis]} in this range
          </p>
        )}
        {parts !== null && <MoneyRibbon label="By agent" segments={parts} moneyKind={basis} />}
        {parts !== null && data !== undefined && (
          <MoneyRibbon
            label="Started by"
            segments={starterParts(data.starter, basis)}
            moneyKind={basis}
          />
        )}
      </div>
    </Panel>
  );
}

/** The two ribbons' frame while they load: each label, its 12px bar and its key's parts. */
function RibbonSkeleton() {
  return (
    <div
      aria-hidden="true"
      className="grid grid-cols-1 gap-4 px-5 py-(--section-head-gap) lg:grid-cols-home lg:gap-10"
    >
      {/* Part-sized blocks wrap as the loaded key does: the agents' key usually has five parts, the starters' three. */}
      {(
        [
          { label: 14, parts: 5, width: "w-38" },
          { label: 16, parts: 3, width: "w-36" },
        ] as const
      ).map((ribbon) => (
        <div key={ribbon.label} className="flex flex-col gap-2">
          <span className="flex h-4 items-center">
            <Skeleton className="h-3" width={ribbon.label} />
          </span>
          <Skeleton className="h-3" shape="plot" />
          <span className="flex flex-wrap gap-x-5 gap-y-1">
            {Array.from({ length: ribbon.parts }, (_, index) => (
              <span key={index} className={`flex h-4 items-center ${ribbon.width}`}>
                <Skeleton className="h-3 w-full" />
              </span>
            ))}
          </span>
        </div>
      ))}
    </div>
  );
}
