import type {
  MetricResponseOutput,
  UncountedListOutput,
  UsageFigureOutput,
  UsageFigurePeriodOutput,
  UsageFiguresOutput,
} from "@scry/api/model";
import { getUsageCsvUrl } from "@scry/api/endpoints/usage-cost/usage-cost";
import { useQuery } from "@tanstack/react-query";
import {
  Link,
  getRouteApi,
  useElementScrollRestoration,
  useLocation,
} from "@tanstack/react-router";
import { cn } from "cn";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import DownloadIcon from "lucide-react/icons/download";
import type { z } from "zod";
import { useIsBelow, useIsPhone } from "#/lib/breakpoints";
import { useDeferredValue, useState } from "react";
import type { ReactNode } from "react";
import { MoneySplit, RANGE_NAME } from "#/components/ui/money-split";
import type { PeriodSpend } from "#/components/ui/money-split";
import { FigureTabs } from "#/components/charts/figure-tabs";
import type { Figure, FigureGap } from "#/components/charts/figure-tabs";
import { formatCompactMoney, formatMonthDay, formatValue } from "#/components/charts/format";
import type { ChartUnit } from "#/components/charts/format";
import { OTHER_MODELS_ID, modelLineColors } from "#/components/charts/palette";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import type { TimeSeriesData, TimeSeriesLine } from "#/components/charts/options";
import type { ChartState } from "#/components/charts/series";
import type { SparkShape } from "#/components/charts/spark";
import { TimeSeriesChart } from "#/components/charts/time-series-chart";
import type { ColorBy } from "#/components/charts/palette";
import { Button } from "#/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { ContextNumber } from "#/components/ui/context-number";
import { HistoryImportNotice } from "#/components/history-import-notice";
import { UncountedSheet } from "#/components/uncounted-sheet";
import { HeaderActions } from "#/components/shell/header-slots";
import { Panel } from "#/components/ui/panel";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { InlineSkeleton } from "#/components/ui/skeleton";
import { TipButton } from "#/components/ui/tip-button";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import {
  BILLING_NAMES,
  BILLING_UNKNOWN_REASON,
  SPEND_BASIS_EMPTY_PHRASES,
  SPEND_BASIS_NAMES,
  SPEND_BASIS_PHRASES,
  isBasisKind,
  presentBillingKinds,
  moneyText,
  spendText,
  useSpendBasis,
} from "#/lib/billing";
import type { BillingAmounts, MoneyKind, SpendBasis } from "#/lib/billing";
import { ChangeMarksTip } from "#/components/change-marks-tip";
import { useChangeMarks } from "#/lib/change-marks";
import { bucketedTimes, metricTotal } from "#/lib/metric-reads";
import type { MetricQuery } from "#/lib/metric-reads";
import { downloadFile } from "#/lib/download-file";
import { useHasShown } from "#/lib/has-shown";
import {
  COMPARE_NAMES,
  LAST_HOUR,
  apiSpan,
  bucketPhrase,
  inRangePhrase,
  rangeSpan,
  useTimeWindow,
} from "#/lib/time-range";
import { browserTimeZone, useMetricTimeZone } from "#/lib/time-zone";
import { failureOf, panelState } from "#/lib/refresh-failure";
import { runningCountText, runningSessionsOptions } from "#/lib/running-sessions";
import { uncountedLine, uncountedOptions } from "#/lib/uncounted";
import { queryPanelState } from "#/lib/query-panel-state";
import type { Failure, QueryRead } from "#/lib/refresh-failure";
import { ActivityByHour } from "./activity-by-hour";
import { ChartTitleRow } from "#/components/charts/chart-title-row";
import { CacheWarmthPanel } from "./cache-warmth";
import { ContextPeaksPanel } from "./context-peaks";
import { ExtraUsage } from "./extra-usage";
import { ModelTable } from "./model-table";
import { QuotaNow } from "./quota-now";
import { ReReadRatioPanel } from "./re-read-ratio";
import { TokenCalendar } from "./token-calendar";
import { WindowHistory } from "./window-history";
import { SessionsTable } from "./sessions-table";
import { RepositoryCostsPanel } from "./work-costs";
import { TokenMix, largestKindNote } from "#/components/viz/token-mix";
import {
  abortedNote,
  basisAnswer,
  billingAmounts,
  coverage,
  newTokensAnswer,
  rankedModelIds,
  splitAnswers,
  sessionRows,
  figureParts,
  groupingsOf,
  tokenMix,
  unpricedLine,
  undatedLine,
  unpricedRestLine,
  overallValues,
  wholeSeries,
} from "./usage-data";
import type { Combine, Coverage, TokenCounts } from "./usage-data";
import {
  FIGURE_IDS,
  MODEL_METRIC_IDS,
  costliestSessionsOptions,
  rankingWindow,
  figureAnswer,
  metricTotalOptions,
  useUsageFigures,
} from "./usage-queries";
import type {
  FigureId,
  FiguresQuery,
  ModelMetricId,
  Split,
  usageSearchSchema,
} from "./usage-queries";
import { HarnessShare } from "./harness-share";
import { SpendTreemap } from "./spend-treemap";
import { TokenFlow } from "./token-flow";
import { ModelMultiples } from "./model-multiples";
import { standings } from "./standings";

const usageRoute = getRouteApi("/usage/");

// The Usage page: figures over the selected figure's chart, spend by model as a chart over every
// model's row, then the range's most expensive sessions.

/** A headline figure: its metric, how its values combine, and how its chart and trend draw. */
interface FigureMetric {
  readonly label: string;
  readonly unit: ChartUnit;
  readonly combine: Combine;
  readonly trend: SparkShape;
  /** The chart's y title, before the bucket's width ("USD per 4 hours"). */
  readonly title: string;
  /** The name of the chart's line over its parts: "Total" for a sum, else what it's over. */
  readonly whole: string;
  readonly worse: "up" | "down" | null;
  /** The dimensions the reader can compare, in display order. */
  readonly splits: readonly Split[];
  /** The prefix its values carry, for the money figure (`MONEY_SYMBOLS`). */
  readonly moneyKind?: MoneyKind;
}

// Spend and tokens add across models. A distinct count or a rate needs the API's grouping
// for each line and a separate reading over all calls.
const FIGURE_METRICS = {
  tokens: {
    label: "Tokens",
    unit: "count",
    combine: "sum",
    trend: "overlay",
    title: "Tokens",
    whole: "Total",
    worse: null,
    splits: ["model", "harness"],
  },
  calls: {
    label: "Calls",
    unit: "count",
    combine: "distinct",
    trend: "overlay",
    title: "Calls",
    whole: "All calls",
    worse: null,
    splits: ["model", "harness"],
  },
  sessions: {
    label: "Sessions",
    unit: "count",
    combine: "distinct",
    trend: "bars",
    title: "Sessions with model calls",
    whole: "All sessions",
    worse: null,
    splits: ["model", "harness"],
  },
  hit: {
    label: "Cache hit",
    unit: "percent",
    combine: "ratio",
    trend: "line",
    title: "% of input read from cache",
    whole: "All calls",
    worse: "down",
    splits: ["model", "harness"],
  },
} as const satisfies Record<Exclude<FigureId, "spend">, FigureMetric>;

/** The money figure's metric toward `basis`: named for it and carrying its prefix. */
function spendMetric(basis: SpendBasis): FigureMetric {
  const name = SPEND_BASIS_NAMES[basis];
  return {
    label: name,
    unit: "usd",
    combine: "sum",
    trend: "overlay",
    title: `USD ${SPEND_BASIS_PHRASES[basis]}`,
    whole: name,
    worse: "up",
    splits: ["model", "harness", "billing"],
    moneyKind: basis,
  };
}

/** Figure `id`'s metric, the money figure's toward `basis`. */
function figureMetric(id: FigureId, basis: SpendBasis): FigureMetric {
  return id === "spend" ? spendMetric(basis) : FIGURE_METRICS[id];
}

/** What the figures' chart splits by: nothing, drawing the total alone, or one of its splits. */
type HeroSplit = Split | "total";

// Spend and tokens add across models. A session can use several models. Rates and distinct
// calls get a single trend until the reader asks to compare groups.
const DEFAULT_SPLIT = {
  spend: "model",
  tokens: "model",
  sessions: "harness",
  calls: "total",
  hit: "total",
} as const satisfies Record<FigureId, HeroSplit>;

// Two keys per row on a phone. The model split shows up to five models, Other and two totals.
const PHONE_KEY_ROWS = { total: 1, harness: 2, billing: 3, model: 4 } as const satisfies Record<
  HeroSplit,
  number
>;

const COLOR_BY = {
  total: "accent",
  billing: "neutral",
  harness: "harness",
  model: "model",
} as const satisfies Record<HeroSplit, ColorBy>;

const SPLIT_NAMES = {
  total: { token: "no split", item: "No split" },
  billing: { token: "billing kind", item: "By billing kind" },
  harness: { token: "harness", item: "By harness" },
  model: { token: "model", item: "By model" },
} as const satisfies Record<HeroSplit, { token: string; item: string }>;

/**
 * A figure's value from its headline, which merges every series but spend's billing kinds; null
 * for a rate with nothing to divide, over no calls or over calls that reported no input, while a
 * sum or a count over none is zero.
 */
function figureValue(metric: FigureMetric, headline: MetricResponseOutput): number | null {
  switch (metric.combine) {
    case "sum":
    case "distinct":
      return metricTotal(headline);
    case "ratio": {
      const hasRate = headline.series.some((series) =>
        series.points.some((point) => point.values.some((value) => value !== null)),
      );
      return hasRate ? metricTotal(headline) : null;
    }
    default: {
      const unknown: never = metric.combine;
      throw new Error(`cannot combine ${String(unknown)}`);
    }
  }
}

/**
 * What a change from nothing reads when scry holds no line before the compared period's end:
 * "no data before Oct 13", its first line's day in `timeZone`; null when it holds one, or when
 * nothing is compared.
 */
function noDataBeforeLabel(figures: UsageFiguresOutput, timeZone: string): string | null {
  const compared = figures.figures[0]?.compared;
  if (compared === undefined || compared === null || figures.first_line_at === null) return null;
  const firstMs = Date.parse(figures.first_line_at);
  return firstMs < Date.parse(compared.headline.to)
    ? null
    : // A no-break space keeps the day with its month where the words wrap, as on a phone.
      `no data before ${formatMonthDay(firstMs, timeZone).replace(" ", "\u00a0")}`;
}

/** What the figures share: the comparison, the words for a range with no cache reads, and what a change from nothing reads. */
interface FigureContext {
  readonly isCompared: boolean;
  /** Whether the range holds any call; without one, a figure shows true zeros and no change. */
  readonly hasCalls: boolean;
  /** Names a range with calls but no cache reads. */
  readonly noCacheMessage: string;
  /** What a change from nothing reads (`noDataBeforeLabel`); null when it reads as its amount. */
  readonly newLabel: string | null;
}

/** A figure's own lines beside its value. */
interface FigureNotes {
  /** The line under its value, such as Spent's billing unknown; null for a figure with none. */
  readonly note: string | null;
  /** What its info button explains, such as Spent's split; undefined for a figure with none. */
  readonly info?: ReactNode;
  /** What its value leaves out; empty when it covers every call. */
  readonly gaps: readonly FigureGap[];
}

/**
 * One figure from its answers, `answer`, in the state the figures' `query` is in; `answer` is
 * undefined until the figures load.
 */
function figureOf(
  id: FigureId,
  metric: FigureMetric,
  answer: UsageFigureOutput | undefined,
  query: FiguresQuery,
  notes: FigureNotes,
  context: FigureContext,
): Figure {
  const base = {
    id,
    label: metric.label,
    unit: metric.unit,
    ...(metric.moneyKind === undefined ? {} : { moneyKind: metric.moneyKind }),
  };
  if (answer === undefined) {
    return query.status === "error"
      ? { ...base, status: "uncovered", gap: "Couldn't load" }
      : { ...base, status: "pending", hasNote: notes.note !== null };
  }
  const value = figureValue(metric, answer.current.headline);
  if (value === null) {
    return { ...base, status: "uncovered", gap: context.noCacheMessage };
  }

  // A range with no calls shows true zeros and no change, not a gap.
  const previousHeadline = context.isCompared ? answer.compared?.headline : undefined;
  const previous =
    previousHeadline === undefined || !context.hasCalls
      ? null
      : figureValue(metric, previousHeadline);
  const isRatio = metric.combine === "ratio";
  return {
    ...base,
    status: "measured",
    value,
    previous,
    worse: metric.worse,
    // A rate's percent change means nothing; a sum's or a count's reads as one.
    changeForm: isRatio ? "absolute" : "percent",
    // A tile has room for "new" alone; the reason is its warning (web/DESIGN.md "States").
    newLabel: context.newLabel === null ? null : "new",
    ...(context.newLabel === null || previous === null
      ? {}
      : {
          warning: {
            message: `There is ${context.newLabel.replace("\u00a0", " ")}, so the compared period holds nothing and the change reads as new.`,
          },
        }),
    trend: { series: [trendLine(metric, answer.current)], colorBy: "accent", shape: metric.trend },
    gaps: notes.gaps,
    ...(notes.note === null ? {} : { note: notes.note }),
    ...(notes.info === undefined ? {} : { info: notes.info }),
  };
}

/**
 * A figure's trend over `period`, its whole alone (web/DESIGN.md "Colour"): a sum's series added,
 * or a distinct count's or a rate's own line over every call, which its parts never add up to.
 */
function trendLine(metric: FigureMetric, period: UsageFigurePeriodOutput): TimeSeriesLine {
  const whole = wholeSeries(period, metric.combine);
  return {
    id: "total",
    name: metric.whole,
    values: overallValues(whole, bucketedTimes(whole).times.length),
  };
}

/** A y title with the bucket's width: "USD per 4 hours". */
function bucketedTitle(title: string, response: MetricResponseOutput): string {
  return response.bucket === null ? title : `${title} ${bucketPhrase(response.bucket)}`;
}

/** A chart's state while its `queries` haven't all loaded: pending, or a query's failure. */
function unloadedChart(...queries: QueryRead[]): Exclude<ChartState<never>, { status: "success" }> {
  const failure = failureOf(queries);
  return failure === null
    ? { status: "pending" }
    : { status: "error", message: failure.message, onRetry: failure.onRetry };
}

/**
 * The chart of `metric` split by `split` from the figure's answers, `answer`, as the hero draws it:
 * its whole alone, or a sum's parts stacked under their total, or a distinct count's or a rate's
 * parts, which never add, drawn as independent lines; each whole with its compared
 * period dashed. A distinct count's or a rate's parts and line come from its answers grouped by
 * fewer dimensions (`figureParts`), all in the figures' one read.
 */
function heroState(
  metric: FigureMetric,
  split: HeroSplit,
  answer: UsageFigureOutput | undefined,
  query: FiguresQuery,
  comparedName: string | null,
): { state: ChartState<TimeSeriesData>; yTitle: string } {
  const yTitle = (response: MetricResponseOutput) =>
    metric.combine === "ratio" ? metric.title : bucketedTitle(metric.title, response);
  if (answer === undefined) {
    return { state: unloadedChart(query), yTitle: metric.title };
  }
  const response = answer.current.buckets;
  const bucketed = bucketedTimes(response);
  const bucketCount = bucketed.times.length;
  const parts =
    split === "total"
      ? []
      : figureParts(answer.current, {
          split,
          combine: metric.combine,
          bucketCount,
          hasBucketSplits: true,
        });
  const { compared } = answer;
  const isCompared = comparedName !== null && compared !== null;
  const wholeOf = (period: UsageFigurePeriodOutput): Array<number | null> =>
    overallValues(wholeSeries(period, metric.combine), bucketCount);
  const line = wholeOf(answer.current);
  const previousLine = isCompared ? wholeOf(compared) : null;
  const value = figureValue(metric, answer.current.headline);
  const previousValue = isCompared ? figureValue(metric, compared.headline) : null;
  const breakdown = parts.length > 1 ? "lines" : "listed";
  return {
    state: {
      status: "success",
      data: {
        ...bucketed,
        series: response.series.length === 0 ? [] : parts,
        total: {
          line: {
            id: "total",
            name: metric.whole,
            values: line,
            ...(value === null ? {} : { overall: value }),
          },
          previous:
            comparedName === null || previousLine === null
              ? null
              : {
                  id: "previous",
                  name: comparedName,
                  values: previousLine,
                  ...(previousValue === null ? {} : { overall: previousValue }),
                },
          parts: metric.combine === "sum" ? "stacked" : breakdown,
        },
      },
    },
    yTitle: yTitle(response),
  };
}

/** The name each of the by-model panel's metrics shows on its toggle. */
const MODEL_METRIC_NAMES: Record<ModelMetricId, string> = {
  spend: "Cost",
  tokens: "Tokens",
  calls: "Model calls",
};

/**
 * What a spend's info button holds, the range's or the last hour's: the
 * split by billing kind of that period and the compared one, the aborted calls that have no cost
 * to add, and why any billing is unknown.
 */
function SpendInfo({
  name = RANGE_NAME,
  amounts,
  previous,
  aborted,
}: {
  /** The split's first column, the period the spend covers; the page's range when omitted. */
  name?: string;
  amounts: BillingAmounts;
  previous: PeriodSpend | null;
  aborted: string | null;
}) {
  const hasUnknown = amounts.unknown > 0 || (previous !== null && previous.amounts.unknown > 0);
  return (
    <>
      <MoneySplit name={name} amounts={amounts} previous={previous} />
      {aborted !== null && <p>{aborted}</p>}
      {hasUnknown && (
        <p>
          {BILLING_NAMES.unknown}: {BILLING_UNKNOWN_REASON}
        </p>
      )}
    </>
  );
}

/**
 * "$10.46 spent in the last hour": the hour's money toward the top bar's basis, with its split by
 * billing kind behind an info button when it has more than one.
 */
function LastHourSpend({ amounts }: { amounts: BillingAmounts }) {
  const basis = useSpendBasis();
  const isCompact = useIsBelow("lg");
  const detail = `${SPEND_BASIS_PHRASES[basis]} in the`;
  return (
    // The button wraps with the line, so a phone never leaves it alone.
    <span className="min-w-34 text-right whitespace-nowrap lg:min-w-60">
      <ContextNumber>{spendText(amounts, basis)}</ContextNumber>{" "}
      {isCompact ? <span className="sr-only">{detail}</span> : detail} last hour
      {presentBillingKinds(amounts).length > 1 && (
        <InfoTip label="About the last hour's spend">
          <SpendInfo name="Last hour" amounts={amounts} previous={null} aborted={null} />
        </InfoTip>
      )}
    </span>
  );
}

/**
 * The last hour's spend, a placeholder while it loads, or why it couldn't load with a retry.
 */
function LastHourContext({ query, isInHeader }: { query: MetricQuery; isInHeader: boolean }) {
  const lastHour = query.data?.data;
  if (lastHour !== undefined) return <LastHourSpend amounts={billingAmounts(lastHour)} />;
  const failure = failureOf([query]);
  if (failure !== null) {
    const message = `Last hour's spend couldn't load: ${failure.message}`;
    const retry = (
      <Button size="sm" onClick={failure.onRetry}>
        Retry
      </Button>
    );
    if (isInHeader) {
      // The chart title can wrap. The top bar must keep the time picker and menu in reach.
      return (
        <span>
          Last hour <WarningTip message={message} action={retry} />
        </span>
      );
    }
    return (
      <span className="inline-flex items-center gap-2 wrap-anywhere whitespace-normal">
        {message}
        {retry}
      </span>
    );
  }
  return <InlineSkeleton className="h-3 w-34 lg:w-60" />;
}

/**
 * The page's live line: the last hour's spend and how many sessions run now, its numbers greyed
 * after a failed refresh, as the figures are.
 */
function LiveLine({
  query,
  running,
  isStale,
  isInHeader,
}: {
  query: MetricQuery;
  running: string | null;
  isStale: boolean;
  isInHeader: boolean;
}) {
  return (
    <p
      data-stale={isStale || undefined}
      className={cn(
        "group/context flex min-h-6 items-center gap-2.5 text-sm whitespace-nowrap text-muted-foreground",
        isInHeader ? "mr-1 max-md:hidden" : "min-w-34 justify-end md:hidden",
      )}
    >
      <LastHourContext query={query} isInHeader={isInHeader} />
      {isInHeader && (
        <span className="inline-flex min-w-20 items-center gap-1.5">
          {running !== null && (
            <>
              <span className="sr-only">, </span>
              {/* The dot takes colour only while sessions run. */}
              <span
                aria-hidden="true"
                className={cn(
                  "size-1.5 rounded-full",
                  running === "0" || isStale ? "bg-fg-3" : "bg-primary",
                )}
              />
              <span className="text-xs text-foreground tabular-nums group-data-stale/context:text-muted-foreground">
                {running}
              </span>
              <span className="sr-only"> sessions</span>
              {" running"}
            </>
          )}
        </span>
      )}
    </p>
  );
}

/**
 * The grouping is always visible. On phones the same choices fit behind the active one.
 */
function SplitToken({
  split,
  splits,
  title,
  onSplit,
}: {
  split: HeroSplit;
  splits: readonly HeroSplit[];
  title: string;
  onSplit: (split: HeroSplit) => void;
}) {
  const isPhone = useIsPhone();
  const select = (next: string | undefined) => {
    const option = splits.find((candidate) => candidate === next);
    if (option !== undefined) onSplit(option);
  };
  if (!isPhone) {
    return (
      <ToggleGroup
        variant="segmented"
        aria-label="Group usage by"
        value={[split]}
        onValueChange={([next]) => select(next)}
      >
        {splits.map((option) => (
          <ToggleGroupItem key={option} value={option}>
            <span className="first-letter:uppercase">{SPLIT_NAMES[option].token}</span>
          </ToggleGroupItem>
        ))}
      </ToggleGroup>
    );
  }
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <Button variant="menu" className="-ml-2.5">
            <span className="section-title">{title}</span>
            <ChevronDownIcon aria-hidden="true" data-icon="inline-end" />
          </Button>
        }
      />
      <DropdownMenuContent className="min-w-36">
        <DropdownMenuRadioGroup value={split} onValueChange={select}>
          {splits.map((option) => (
            <DropdownMenuRadioItem key={option} value={option} closeOnClick>
              {SPLIT_NAMES[option].item}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

/** What every total leaves out as figure gaps: the replies and files scry can't read. */
function uncountedGapsOf(
  list: UncountedListOutput | undefined,
  failure: Failure | null,
  onShow: () => void,
): FigureGap[] {
  if (failure !== null) {
    return [
      {
        reason: `What isn't counted couldn't load: ${failure.message}`,
        onRetry: failure.onRetry,
      },
    ];
  }
  const reason =
    list === undefined
      ? null
      : uncountedLine(list.reply_count, list.paths.length, list.record_count);
  return reason === null ? [] : [{ reason, onShow }];
}

/** What spend leaves out as figure gaps: unpriced usage, and the coverage read when it failed. */
function spendGapsOf(
  unpriced: ReadonlyArray<string | null>,
  coverageFailure: Failure | null,
): FigureGap[] {
  return [
    ...unpriced.map((reason) => (reason === null ? null : { reason })),
    // Without coverage, spend can't say what it leaves out, so it says that instead.
    coverageFailure === null
      ? null
      : {
          reason: `Coverage couldn't load: ${coverageFailure.message}`,
          onRetry: coverageFailure.onRetry,
        },
  ].filter((gap) => gap !== null);
}

/** What each figure's notes read from the page's answers. */
interface FigureNotesInput {
  readonly isCompared: boolean;
  /** What every total leaves out. */
  readonly uncounted: readonly FigureGap[];
  /** The money's basis, its split, the compared period's, what coverage found and what spend leaves out. */
  readonly spend: {
    readonly basis: SpendBasis;
    readonly amounts: BillingAmounts | null;
    readonly compared: PeriodSpend | null;
    readonly covered: Coverage | null;
    readonly gaps: readonly FigureGap[];
  };
}

/** Each figure's own lines beside its value. */
function figureNotesOf({
  spend,
  isCompared,
  uncounted,
}: FigureNotesInput): Record<FigureId, FigureNotes> {
  return {
    spend:
      spend.amounts === null
        ? // Empty while spend loads, so its pending figure keeps the note's line.
          { note: "", gaps: [...spend.gaps, ...uncounted] }
        : {
            // A basis without billing unknown names it in the note, short as a cell names it. A
            // change takes the value row, which leaves the note too little room beside the label,
            // so then the info button's split carries it alone.
            note:
              spend.amounts.unknown === 0 || isCompared || isBasisKind("unknown", spend.basis)
                ? null
                : `unknown ${formatCompactMoney(spend.amounts.unknown)}`,
            info: (
              <SpendInfo
                amounts={spend.amounts}
                previous={spend.compared}
                aborted={spend.covered === null ? null : abortedNote(spend.covered)}
              />
            ),
            gaps: [...spend.gaps, ...uncounted],
          },
    tokens: {
      note: null,
      info: "Output, uncached input and cache writes, including tokens from calls the transcript does not list. Only listed calls count toward Calls. Cache reads count in Cache hit. Grok Build SDK token counts appear by turn in Sessions.",
      gaps: uncounted,
    },
    calls: { note: null, gaps: uncounted },
    sessions: {
      note: null,
      info: "Every session with a model call in this range, each subagent counted on its own. The Sessions page lists top-level sessions that started in the range.",
      gaps: [],
    },
    hit: {
      note: null,
      info: "The share of input read from cache. The chart draws each bucket as 100% less the share of its input that missed the cache, so a bucket with no calls reads 100%.",
      gaps: [],
    },
  };
}

/**
 * The Usage page: its first row and figures over the selected figure's chart, then spend by model
 * as a chart over every model's row, then the range's most expensive sessions.
 */
export function UsagePage() {
  // The router needs the target in the first render to follow a quota link or restore a scroll.
  // Other visits can draw the sections past the first screen in a background render.
  const savedScroll = useElementScrollRestoration({ getElement: () => globalThis.window });
  const isQuotaTarget = useLocation({ select: (location) => location.hash === "quota" });
  const isRestShown = useDeferredValue(true, isQuotaTarget || (savedScroll?.scrollY ?? 0) > 0);
  const search = usageRoute.useSearch();
  const navigate = usageRoute.useNavigate();
  const selectedId = search.figure ?? "spend";
  // The model charts and their table follow a compatible figure until the reader picks their metric.
  const suggestedMetric = MODEL_METRIC_IDS.find((metric) => metric === selectedId) ?? "spend";
  const modelMetric = search.metric ?? suggestedMetric;
  const basis = useSpendBasis();
  // A pick is a view of this page, not a step to go Back through, so it replaces the entry.
  const setSearch = (next: z.input<typeof usageSearchSchema>) => {
    // A failed navigation renders in the route's error component.
    void navigate({ search: (previous) => ({ ...previous, ...next }), replace: true });
  };
  const timeWindow = useTimeWindow();
  const timeZone = useMetricTimeZone();
  // The instant the loader picked the chart bucket at, so the page reads the keys it prefetched.
  const { nowMs } = usageRoute.useLoaderData();
  const changeMarks = useChangeMarks(timeWindow, nowMs, {});

  const isPhone = useIsPhone();
  const figuresQuery = useUsageFigures(timeWindow, nowMs, timeZone, "usage");
  const coverageQuery = useQuery(metricTotalOptions(timeWindow, nowMs, "usage.coverage"));
  const uncountedQuery = useQuery(uncountedOptions(timeWindow, nowMs));
  const [isUncountedOpen, setIsUncountedOpen] = useState(false);
  // The sessions panel sits below the fold, so it reads once it shows.
  const [sessionsRef, hasSessionsShown] = useHasShown();
  const [quotaRef, hasQuotaShown] = useHasShown();
  const [extraRef, hasExtraShown] = useHasShown();
  const rankings = rankingWindow(figuresQuery, timeZone);
  const sessionsQuery = useQuery({
    ...costliestSessionsOptions(timeWindow, nowMs, basis, rankings),
    enabled: hasSessionsShown && rankings !== undefined,
  });
  const lastHourQuery = useQuery({
    ...metricTotalOptions(LAST_HOUR, nowMs, "usage.cost_estimated"),
    // The loader starts this read. Show its failure with Retry instead of repeating it on mount.
    retryOnMount: false,
  });
  const isRunningVisible = !useIsBelow("md");
  const runningQuery = useQuery({ ...runningSessionsOptions(), enabled: isRunningVisible });

  const { compare } = timeWindow;
  const isCompared = compare !== "off";
  const comparedName = isCompared ? COMPARE_NAMES[compare] : null;
  // Words for the range the top bar picked, in the zone its own label reads.
  const phraseZone = timeZone ?? browserTimeZone();
  const inRange = inRangePhrase(timeWindow.range, phraseZone);
  const emptyMessage = `No calls ${inRange}`;
  const at = { nowMs, timeZone: timeZone ?? null };

  // Each figure's answers, undefined until the figures load: Spend's money toward the basis,
  // Tokens' new tokens.
  const figuresData = figuresQuery.data?.data;
  const allTokensAnswer =
    figuresData === undefined ? undefined : figureAnswer(figuresData, "tokens");
  const undated = undatedLine(allTokensAnswer);
  const answerOf = (id: FigureId) => {
    if (figuresData === undefined) return undefined;
    const answer = figureAnswer(figuresData, id);
    if (id === "spend") return basisAnswer(answer, basis);
    return id === "tokens" ? newTokensAnswer(answer) : answer;
  };
  // Spend in every billing kind, for its split and the tables, which keep the kinds apart.
  const spendAnswer = figuresData === undefined ? undefined : figureAnswer(figuresData, "spend");
  const isComparisonPending =
    isCompared && figuresQuery.isPlaceholderData && spendAnswer?.compared === null;
  const modelAnswer = answerOf(modelMetric);
  const callsAnswer = answerOf("calls");
  // Only a sum reads as a running total.
  const modelFigure = figureMetric(modelMetric, basis);
  const modelCombine = modelFigure.combine;
  // Rank once for the chart and the table. Sorting rows must never reshuffle their colours.
  const theme = useChartTheme();
  const modelIds =
    modelAnswer === undefined
      ? []
      : rankedModelIds(splitAnswers(modelAnswer.current, "model", modelCombine).total);
  const colorIds = [...modelIds.map((id) => id ?? ""), OTHER_MODELS_ID];
  const shades = modelLineColors(colorIds, theme, "ranked");
  const modelColors = new Map(colorIds.map((id, i) => [id, shades[i] ?? theme.fg3]));
  const isModelRunningTotal = modelCombine === "sum";

  // What spend leaves out: unpriced calls, and aborted requests, which its info button names.
  const spendTotal = spendAnswer?.current.total;
  const spendAmounts = spendTotal === undefined ? null : billingAmounts(spendTotal);
  const comparedSpendTotal = spendAnswer?.compared?.total;
  const comparedSpend =
    comparedName === null || comparedSpendTotal === undefined
      ? null
      : { name: comparedName, amounts: billingAmounts(comparedSpendTotal) };
  const covered = coverageQuery.data === undefined ? null : coverage(coverageQuery.data.data);
  // Only a first load: a failed refresh keeps its coverage and joins the page's one error line.
  const coverageFailure = covered === null ? failureOf([coverageQuery]) : null;
  const unpricedTokens = figuresData?.figures.find(
    ({ metric }) => metric === "usage.unpriced_tokens",
  );
  const unpriced =
    covered === null
      ? []
      : [
          unpricedLine(covered),
          unpricedTokens === undefined
            ? null
            : unpricedRestLine(unpricedTokens.current.total, covered),
        ];
  const spendGaps = spendGapsOf(unpriced, coverageFailure);
  const hasCalls = (callsAnswer?.current.total.series.length ?? 0) > 0;
  // A range with calls may still hold nothing of one basis, such as plan value on an API key.
  const chartEmptyMessage = (id: FigureId) =>
    hasCalls && id === "spend" ? `${SPEND_BASIS_EMPTY_PHRASES[basis]} ${inRange}` : emptyMessage;
  const newLabel =
    figuresData === undefined
      ? null
      : noDataBeforeLabel(figuresData, timeZone ?? browserTimeZone());
  const figureContext: FigureContext = {
    isCompared,
    hasCalls,
    noCacheMessage: hasCalls ? `No cache reads reported ${inRange}` : emptyMessage,
    newLabel,
  };
  const uncounted = uncountedQuery.data?.data;
  const figureNotes = figureNotesOf({
    isCompared,
    uncounted: uncountedGapsOf(
      uncounted,
      uncounted === undefined ? failureOf([uncountedQuery]) : null,
      () => setIsUncountedOpen(true),
    ),
    spend: { basis, amounts: spendAmounts, compared: comparedSpend, covered, gaps: spendGaps },
  });
  const figures = FIGURE_IDS.map((id) =>
    figureOf(
      id,
      figureMetric(id, basis),
      answerOf(id),
      figuresQuery,
      figureNotes[id],
      figureContext,
    ),
  );

  const selectedMetric = figureMetric(selectedId, basis);
  const selectedFigure = figures.find((figure) => figure.id === selectedId);
  const split: HeroSplit =
    search.split === "total"
      ? "total"
      : (selectedMetric.splits.find((option) => option === search.split) ??
        DEFAULT_SPLIT[selectedId]);
  const measure = selectedId === "spend" && basis === "total" ? "Cost" : selectedMetric.label;
  const chartTitle =
    split === "total"
      ? `${selectedMetric.label} over time`
      : `${measure} by ${SPLIT_NAMES[split].token}`;
  const groupPicker = (
    <SplitToken
      title={chartTitle}
      split={split}
      splits={[...selectedMetric.splits, "total"]}
      onSplit={(next) => setSearch({ split: next })}
    />
  );
  const hero = heroState(selectedMetric, split, answerOf(selectedId), figuresQuery, comparedName);

  // The figures name a failed refresh once for the page, and its retry fetches every query whose
  // last good data still shows; a panel then only says when its data is from. A failed first load
  // names itself where its data would show, so it never hides a failed refresh.
  const shownQueries: QueryRead[] = [
    figuresQuery,
    coverageQuery,
    uncountedQuery,
    lastHourQuery,
    runningQuery,
    sessionsQuery,
  ].filter((query) => query.isEnabled && query.data !== undefined);
  const refreshFailure = failureOf(shownQueries);
  const isPageStale = refreshFailure !== null;

  const cacheHitTotal = answerOf("hit")?.current.total;
  // Every model's and harness's standing over the range against the compared period, if any.
  const boardStandings =
    figuresData === undefined ? { models: [], harnesses: [] } : standings(figuresData);
  const modelFailure = failureOf([figuresQuery]);
  const cacheCaveat =
    hasCalls && cacheHitTotal?.series.length === 0
      ? `No cache reads were reported ${inRange}, so the models' cache hit reads as missing.`
      : null;

  const boardState = queryPanelState(
    figuresQuery,
    figuresData !== undefined && boardStandings.harnesses.length === 0
      ? `No model calls ${inRange}`
      : null,
  );
  const running = runningQuery.data === undefined ? null : runningCountText(runningQuery.data.data);

  return (
    // The page's landmark; the shell's `#main` around it is the skip link's target.
    <main className="flex flex-col section-gap page-grid">
      <h1 className="sr-only">Usage</h1>
      {isUncountedOpen && uncountedQuery.data !== undefined && (
        <UncountedSheet
          params={uncountedQuery.data.params}
          list={uncountedQuery.data.data}
          onClose={() => setIsUncountedOpen(false)}
        />
      )}
      <HistoryImportNotice />
      <HeaderActions>
        <LiveLine query={lastHourQuery} running={running} isStale={isPageStale} isInHeader />
      </HeaderActions>
      <FigureTabs
        label="Usage figures"
        figures={figures}
        selectedId={selectedId}
        onSelect={(id) => {
          const figureId = FIGURE_IDS.find((candidate) => candidate === id);
          if (figureId === undefined) return;
          // Keep the reader's explicit choice as they move between compatible metrics.
          setSearch({ figure: figureId === "spend" ? undefined : figureId });
        }}
        {...(refreshFailure !== null && refreshFailure.lastGoodTime !== null
          ? {
              error: {
                message: `Refresh failed: ${refreshFailure.message}`,
                detail: refreshFailure.detail,
                lastGoodTime: refreshFailure.lastGoodTime,
                onRetry: refreshFailure.onRetry,
              },
            }
          : {})}
      >
        <ChartTitleRow
          title={isPhone ? groupPicker : chartTitle}
          controls={
            <>
              <ChangeMarksTip caveat={changeMarks.caveat} />
              {/* A phone's row keeps the spend alone; the running count needs the header bar's room. */}
              <LiveLine
                query={lastHourQuery}
                running={null}
                isStale={isPageStale}
                isInHeader={false}
              />
              {!isPhone && groupPicker}
            </>
          }
        >
          <TimeSeriesChart
            state={hero.state}
            label={chartTitle}
            emptyMessage={
              selectedFigure?.status === "uncovered"
                ? selectedFigure.gap
                : chartEmptyMessage(selectedId)
            }
            unit={selectedMetric.unit}
            moneyKind={selectedMetric.moneyKind}
            colorBy={COLOR_BY[split]}
            phoneKeyRows={PHONE_KEY_ROWS[split]}
            yTitle={hero.yTitle}
            events={changeMarks.events}
            size="hero"
          />
        </ChartTitleRow>
        {undated !== null && (
          <p className="pt-3 text-xs text-muted-foreground tabular-nums">{undated}</p>
        )}
        {/* The tokens' mix shows under the Tokens figure's chart only. */}
        {selectedId === "tokens" && (
          <TokenMixRow
            mix={
              allTokensAnswer === undefined ? undefined : tokenMix(allTokensAnswer.current.total)
            }
          />
        )}
      </FigureTabs>

      <Panel
        title="Models"
        sub={isModelRunningTotal ? "running total" : "per bucket"}
        subWidth="wide"
        // The metric switch is the panel context, so a phone gives it a line of its own.
        info={
          <>
            <InfoTip label="About the model charts">
              {/* A distinct count has no Other: a call on two of the rest would count twice. */}
              {modelCombine === "sum"
                ? "The top three models, the rest as Other,"
                : "The top three models"}{" "}
              on one shared scale
              {comparedName === null || isComparisonPending
                ? ""
                : `; dashed is the ${comparedName.toLowerCase()}`}
              .
            </InfoTip>
            {cacheCaveat !== null && <WarningTip message={cacheCaveat} />}
          </>
        }
        context={
          <ToggleGroup
            variant="segmented"
            size="sm"
            aria-label="Chart metric"
            value={[modelMetric]}
            onValueChange={([pressed]) => {
              const option = MODEL_METRIC_IDS.find((candidate) => candidate === pressed);
              if (option !== undefined)
                setSearch({ metric: option === suggestedMetric ? undefined : option });
            }}
          >
            {MODEL_METRIC_IDS.map((option) => (
              <ToggleGroupItem key={option} value={option}>
                {MODEL_METRIC_NAMES[option]}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
        }
        actions={
          <TipButton
            className="-mr-1.5"
            label="Export tokens and cost by day, harness and model as CSV"
            onClick={() =>
              downloadFile(
                getUsageCsvUrl({
                  ...apiSpan(rangeSpan(timeWindow.range, Date.now())),
                  ...(timeZone === undefined ? {} : { time_zone: timeZone }),
                }),
              )
            }
          >
            <DownloadIcon aria-hidden="true" />
          </TipButton>
        }
        body="flush"
        state={panelState(modelFailure, { isPageStale })}
      >
        <div className="px-5 py-(--section-head-gap)">
          <ModelMultiples
            modelIds={modelIds}
            colors={modelColors}
            answer={modelAnswer}
            combine={modelCombine}
            isRunningTotal={isModelRunningTotal}
            format={(value) =>
              modelFigure.moneyKind === undefined
                ? formatValue(value, modelFigure.unit)
                : moneyText(modelFigure.moneyKind, value)
            }
            label={`${MODEL_METRIC_NAMES[modelMetric]} by model, ${
              isModelRunningTotal ? "as a running total" : "per bucket"
            } over the range`}
            emptyMessage={chartEmptyMessage(modelMetric)}
          />
        </div>
        <ModelTable
          key={modelMetric}
          colors={modelColors}
          metric={modelMetric}
          rows={boardStandings.models}
          isPending={figuresData === undefined}
          isComparisonPending={isComparisonPending}
          comparedName={comparedName}
          newLabel={newLabel}
        />
      </Panel>

      {/* The sections past the first screen draw in a background render that input can interrupt, so
          opening the page paints its top at once. */}
      {isRestShown && (
        <>
          {/* Halves pair in order on wide screens: where the tokens went beside where the money went. */}
          <div data-width="half" className="flex min-w-0 flex-col">
            <TokenFlow timeWindow={timeWindow} nowMs={nowMs} />
          </div>
          <div data-width="half" className="flex min-w-0 flex-col">
            {/* Keyed by the basis, so a new basis opens on every repository. */}
            <SpendTreemap
              rankings={rankings}
              key={basis}
              timeWindow={timeWindow}
              nowMs={nowMs}
              rangeAmounts={spendAmounts}
            />
          </div>

          {/* Two lists of different lengths, so each takes the page's width rather than leaving one
          half ending far above the other. */}
          <div className="flex min-w-0 flex-col">
            <Panel
              ref={sessionsRef}
              title="Most expensive sessions"
              // The way to the full list sits in the title row, as Home's "All sessions" does.
              actions={
                <span className="flex items-center gap-4">
                  <Link
                    to="/sessions"
                    className="flex items-center text-xs whitespace-nowrap text-muted-foreground hover:text-foreground"
                  >
                    All sessions
                    <ChevronRightIcon aria-hidden="true" className="size-4" />
                  </Link>
                </span>
              }
              body="flush"
              state={panelState(failureOf([sessionsQuery]), { isPageStale })}
            >
              <SessionsTable
                rows={
                  sessionsQuery.data === undefined
                    ? []
                    : sessionRows(sessionsQuery.data.data, basis)
                }
                isPending={sessionsQuery.data === undefined}
                inRange={inRange}
              />
            </Panel>
          </div>
          {/* Home's quota block links here, to `/usage#quota`. */}
          <div ref={quotaRef} className="grid min-w-0 section-gap">
            <div id="quota" className="flex min-w-0 scroll-mt-top-bar flex-col">
              <QuotaNow isEnabled={isQuotaTarget || hasQuotaShown} />
            </div>
            <WindowHistory
              timeWindow={timeWindow}
              at={at}
              inRange={inRange}
              isPageStale={isPageStale}
            />
          </div>
          <div ref={extraRef} className="flex min-w-0 flex-col">
            <ExtraUsage
              at={at}
              timeZone={phraseZone}
              isPageStale={isPageStale}
              hasShown={hasExtraShown}
              isPageReady={figuresQuery.isSuccess && !figuresQuery.isPlaceholderData}
            />
          </div>
          {/* Two short lists of where the range went, so the pair ends level: by repository, then by
              harness. Narrow enough to share a row from 1,280px, before the page's halves pair. */}
          <div className="grid min-w-0 section-gap min-[1280px]:grid-cols-2">
            <div className="flex min-w-0 flex-col">
              <RepositoryCostsPanel
                rankings={rankings}
                timeWindow={timeWindow}
                nowMs={nowMs}
                inRange={inRange}
                isPageStale={isPageStale}
              />
            </div>
            <div className="flex min-w-0 flex-col">
              <HarnessShare
                harnesses={boardStandings.harnesses}
                state={boardState}
                comparedName={comparedName}
              />
            </div>
          </div>

          <ContextPeaksPanel
            timeWindow={timeWindow}
            nowMs={nowMs}
            emptyMessage={`No session's context window is known ${inRange}`}
            isPageStale={isPageStale}
          />
          {/* The two ways cache reads cost: how much is re-read, and how much the cache went cold. */}
          <div data-width="half" className="flex min-w-0 flex-col">
            <ReReadRatioPanel
              tokens={allTokensAnswer}
              state={panelState(modelFailure, { isPageStale })}
              emptyMessage={`No new tokens ${inRange}`}
            />
          </div>
          <div data-width="half" className="flex min-w-0 flex-col">
            <CacheWarmthPanel
              timeWindow={timeWindow}
              at={at}
              figures={figuresQuery}
              calls={
                callsAnswer === undefined ? undefined : groupingsOf(callsAnswer.current).overall
              }
              emptyMessage={emptyMessage}
              isPageStale={isPageStale}
            />
          </div>
          <ActivityByHour
            timeWindow={timeWindow}
            at={at}
            phraseZone={phraseZone}
            isPageStale={isPageStale}
          />
          <TokenCalendar
            timeWindow={timeWindow}
            at={at}
            phraseZone={phraseZone}
            isPageStale={isPageStale}
          />
        </>
      )}
    </main>
  );
}

/**
 * The range's tokens by kind as the shared waffle (web/DESIGN.md "Charts"), the same figure the
 * session page shows, under the Tokens chart: readable at rest by its note naming the largest kind
 * ("92% cache read"); its hover card reads each kind's tokens and share.
 */
function TokenMixRow({ mix }: { mix: TokenCounts | undefined }) {
  // Loading holds the loaded row's height, so the page doesn't move when the figures land.
  if (mix === undefined) {
    return (
      <div className="mt-3 flex h-4 items-center">
        <InlineSkeleton className="h-3 w-48" />
      </div>
    );
  }
  const tokens = {
    cacheRead: mix.cacheRead,
    cacheWrite: mix.cacheWrite,
    uncached: mix.inputUncached,
    output: mix.output,
  };
  const largest = largestKindNote(tokens);
  return (
    <div className="mt-3 flex items-center gap-3 text-xs text-muted-foreground">
      <span className="shrink-0">Tokens by kind</span>
      <span className="w-39.5 min-w-0">
        <TokenMix label="Tokens by kind" tokens={tokens} fill />
      </span>
      {largest !== null && <span className="shrink-0 tabular-nums">{largest}</span>}
    </div>
  );
}
