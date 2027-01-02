import { useQuery } from "@tanstack/react-query";
import ArrowDownIcon from "lucide-react/icons/arrow-down";
import { Link } from "@tanstack/react-router";
import { NO_VALUE, formatCount, formatPercent } from "#/components/charts/format";
import { Spark } from "#/components/charts/spark";
import { SparkPopover } from "#/components/charts/spark-popover";
import { CardRow } from "#/components/ui/hover-card";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { PanelError } from "#/components/ui/panel-error";
import { MoneySplit } from "#/components/ui/money-split";
import { BasisPicker } from "#/components/shell/basis-picker";
import { useIsPhone } from "#/lib/breakpoints";
import { MetricTile, MetricTileRow } from "#/components/charts/metric-tile";
import {
  compactMoneyText,
  moneyText,
  spentOf,
  SPEND_BASIS_DESCRIPTIONS,
  SPEND_BASIS_NAMES,
  basisAmount,
  useSpendBasis,
} from "#/lib/billing";
import { bucketedTimes, metricTotal } from "#/lib/metric-reads";
import { failureOf } from "#/lib/refresh-failure";
import { runningCountText, runningSessionsOptions } from "#/lib/running-sessions";
import { RUNNING_POLL_MS, rangePhrase } from "#/lib/time-range";
import {
  billingAmounts,
  groupingsOf,
  newTokensAnswer,
  undatedLine,
  overallValues,
  basisResponse,
} from "#/routes/usage/-components/usage-data";
import { figureAnswer } from "#/routes/usage/-components/usage-queries";
import { linkedSessionsOptions, useHomeFigures } from "./home-queries";
import type { HomeMetric } from "./home-trend";
import type { MetricResponseOutput } from "@scry/api/model";
import type { ChartUnit } from "#/components/charts/format";
import type { BucketedTimes } from "#/components/charts/options";
import type { MoneyKind, SpendBasis } from "#/lib/billing";
import type { TimeWindow } from "#/lib/time-range";

const SESSION_LINK =
  "relative hover:text-foreground hover:underline focus-visible:underline pointer-coarse:after:absolute pointer-coarse:after:inset-x-0 pointer-coarse:after:top-1/2 pointer-coarse:after:min-h-11 pointer-coarse:after:-translate-y-1/2";
const BILLING_FIGURE = "max-sm:flex max-sm:flex-1 max-sm:flex-col max-sm:whitespace-nowrap";

interface HeadlineStripProps {
  metric: HomeMetric;
  timeWindow: TimeWindow;
  nowMs: number;
  timeZone: string | undefined;
}

/** A figure not yet read: "–" once its read failed, else null, which draws a skeleton. */
function unreadFigure(isFailed: boolean): string | null {
  return isFailed ? NO_VALUE : null;
}

/** The cache-hit share of `headline`, "–" when no call carried input. */
function hitPercent(headline: MetricResponseOutput): string {
  return headline.series.length === 0 ? NO_VALUE : formatPercent(metricTotal(headline));
}

/** The one line of `response` over its buckets. */
function trendOf(response: MetricResponseOutput): Array<number | null> {
  return overallValues(response, bucketedTimes(response).times.length);
}

/** Lead with the selected total and keep the other readings available for context. */
export function HeadlineStrip({ timeWindow, nowMs, timeZone, metric }: HeadlineStripProps) {
  const figuresQuery = useHomeFigures(timeWindow, nowMs, timeZone);
  const running = useQuery({ ...runningSessionsOptions(), refetchInterval: RUNNING_POLL_MS });
  const sessions = useQuery(linkedSessionsOptions(timeWindow, nowMs));
  const figures = figuresQuery.data?.data;
  const spend = figures === undefined ? undefined : figureAnswer(figures, "spend").current;
  const tokenFigure = figures === undefined ? undefined : figureAnswer(figures, "tokens");
  const tokens = tokenFigure === undefined ? undefined : newTokensAnswer(tokenFigure).current;
  const processed = tokenFigure?.current;
  const undated = undatedLine(tokenFigure);
  const hit = figures === undefined ? undefined : figureAnswer(figures, "hit").current;
  const amounts = spend === undefined ? null : billingAmounts(spend.total);
  const basis = useSpendBasis();
  const failure = failureOf([figuresQuery, running, sessions]);
  // A read that failed with nothing to show reads "–"; one still loading draws its skeleton.
  const isFiguresFailed = figuresQuery.status === "error" && figures === undefined;
  const trend = (
    id: string,
    label: string,
    unit: ChartUnit,
    response: MetricResponseOutput | undefined,
    fill?: (value: number | null) => number | null,
    moneyKind?: SpendBasis,
  ) =>
    response !== undefined && (
      <TrendSpark
        id={id}
        label={label}
        unit={unit}
        moneyKind={moneyKind}
        times={bucketedTimes(response)}
        values={trendOf(response).map(fill ?? ((value) => value))}
        shape={unit === "percent" ? "line" : "overlay"}
      />
    );

  const tokenCount = tokens === undefined ? null : metricTotal(tokens.total);
  const totalCount = processed === undefined ? null : metricTotal(processed.total);
  const sessionCount = sessions.data?.data.session_count;
  const isPhone = useIsPhone();
  const isMoney = metric === "spend";
  const tokensText = isMoney ? formatCount : (value: number) => value.toLocaleString();
  // The API-price total leads the cost view, so what was paid stands beside it at the same size.
  const isSpentBeside = isMoney && basis === "total";
  const moneyTile = (kind: SpendBasis) => (
    <MetricTile
      label={
        kind === "total" && (!isPhone || isMoney) ? "Total at API prices" : SPEND_BASIS_NAMES[kind]
      }
      info={
        <InfoTip label={`About ${SPEND_BASIS_NAMES[kind]}`}>
          {SPEND_BASIS_DESCRIPTIONS[kind]}
          {amounts !== null && <MoneySplit amounts={amounts} />}
        </InfoTip>
      }
      value={
        amounts === null
          ? unreadFigure(isFiguresFailed)
          : (isMoney ? moneyText : compactMoneyText)(kind, basisAmount(amounts, kind))
      }
      trend={trend(
        `money-${kind}`,
        SPEND_BASIS_NAMES[kind],
        "usd",
        spend && basisResponse(spend.buckets, kind),
        undefined,
        kind,
      )}
    />
  );
  const tokenTile = (
    <MetricTile
      label="New tokens"
      info={
        <InfoTip label="About new tokens">
          {isMoney && tokenCount !== null && (
            <CardRow name="New tokens">{tokenCount.toLocaleString()}</CardRow>
          )}
          Output, uncached input and cache writes. Cache reads are left out.
        </InfoTip>
      }
      value={tokenCount === null ? unreadFigure(isFiguresFailed) : tokensText(tokenCount)}
      trend={trend("tokens", "New tokens", "count", tokens?.buckets)}
    />
  );
  const totalTokenTile = (
    <MetricTile
      label="Total tokens"
      info={
        <InfoTip label="About total tokens">
          {totalCount !== null && (
            <CardRow name="Total tokens">{totalCount.toLocaleString()}</CardRow>
          )}
          All processed tokens, including cache reads, cache writes, uncached input and output.
        </InfoTip>
      }
      value={totalCount === null ? unreadFigure(isFiguresFailed) : formatCount(totalCount)}
      trend={trend("processed", "Total tokens", "count", processed?.buckets)}
    />
  );
  return (
    <Panel
      title={
        timeZone === undefined
          ? "Headline figures"
          : `Headline figures, ${rangePhrase(timeWindow.range, timeZone)}`
      }
      // The tiles name themselves; a failed read's error row gets the strip's title over it.
      heading={failure === null ? "hidden" : "visible"}
      state={{ status: "success" }}
      body="flush"
    >
      {failure !== null && (
        <PanelError
          message={failure.message}
          detail={failure.detail}
          lastGoodTime={failure.lastGoodTime}
          onRetry={failure.onRetry}
        />
      )}
      <MetricTileRow>
        {isMoney ? moneyTile(basis) : tokenTile}
        {isSpentBeside && moneyTile("spent")}
        {isMoney ? tokenTile : totalTokenTile}
        {isMoney ? totalTokenTile : moneyTile(basis)}
        <MetricTile
          label="Cache hit"
          info={<InfoTip label="About cache hit">The share of input read from the cache.</InfoTip>}
          value={hit === undefined ? unreadFigure(isFiguresFailed) : hitPercent(hit.headline)}
          trend={trend(
            "hit",
            "Cache hit",
            "percent",
            hit && groupingsOf(hit).overall,
            (value) => value ?? 100,
          )}
        />
      </MetricTileRow>
      {undated !== null && (
        <p className="px-5 py-2 text-xs text-muted-foreground tabular-nums max-sm:px-3">
          {undated}
        </p>
      )}
      <div className="flex min-h-10 flex-wrap items-center gap-2 border-t border-line px-5 py-2 text-xs text-muted-foreground tabular-nums max-sm:px-3 md:gap-x-4">
        {basis === "total" && !isFiguresFailed && (
          <div className="flex min-h-8 w-full flex-wrap gap-2 sm:contents">
            {amounts !== null && (
              <>
                {!isSpentBeside && (
                  <span className={BILLING_FIGURE}>
                    Spent{" "}
                    <span className="text-foreground">{moneyText("spent", spentOf(amounts))}</span>
                  </span>
                )}
                <span className={BILLING_FIGURE}>
                  Plan value{" "}
                  <span className="text-foreground">
                    {moneyText("plan_value", amounts.included)}
                  </span>
                </span>
                {amounts.unknown > 0 && (
                  <span className={BILLING_FIGURE}>
                    Billing unknown <span>{moneyText("unknown", amounts.unknown)}</span>
                  </span>
                )}
              </>
            )}
          </div>
        )}
        {isPhone && <BasisPicker />}
        <Link from="/" to="/sessions" className={`ml-auto ${SESSION_LINK}`}>
          {sessionCount !== undefined && (
            <>
              {sessionCount.toLocaleString()} {sessionCount === 1 ? "session" : "sessions"} ·{" "}
            </>
          )}
          {running.data === undefined ? NO_VALUE : runningCountText(running.data.data)} running
          <span className="max-sm:sr-only"> now</span>
        </Link>
        {/* A native fragment moves keyboard focus as well as the viewport to the chart. */}
        <a
          href="#activity"
          className={`inline-flex items-center gap-1 font-medium text-foreground ${SESSION_LINK}`}
        >
          Activity <ArrowDownIcon aria-hidden="true" className="size-3" />
        </a>
      </div>
    </Panel>
  );
}

/** A figure's trend as a sparkline that opens, on click, the same buckets as a readable chart. */
function TrendSpark({
  id,
  label,
  unit,
  moneyKind,
  times,
  values,
  shape,
}: {
  id: string;
  label: string;
  unit: ChartUnit;
  /** The kind of money a `usd` trend is: the top bar's basis. */
  moneyKind: MoneyKind | undefined;
  times: BucketedTimes;
  values: Array<number | null>;
  shape: "overlay" | "line";
}) {
  // One point draws as a lone bar that reads as a divider: a trend needs two.
  if (values.filter((value) => value !== null).length < 2) return null;
  return (
    <SparkPopover
      label={label}
      spark={
        <Spark
          series={[{ id, values }]}
          colorBy="accent"
          shape={shape}
          {...(shape === "line" ? { minSpan: 10 } : {})}
          className="size-full"
        />
      }
      data={{ ...times, series: [{ id, name: label, values }] }}
      unit={unit}
      moneyKind={moneyKind}
      colorBy="accent"
      link={
        <Link to="/usage" className="text-muted-foreground hover:text-foreground">
          View in Usage
        </Link>
      }
    />
  );
}
