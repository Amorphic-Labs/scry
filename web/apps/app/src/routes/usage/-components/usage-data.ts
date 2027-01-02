import { OTHER_MODELS_ID } from "#/components/charts/palette";
import type {
  CostliestSessionsOutput,
  MetricResponseOutput,
  UsageFigureGroupingOutput,
  UsageFigureGroupingsOutput,
  UsageFigureOutput,
  UsageFigurePeriodOutput,
} from "@scry/api/model";
import { countOf } from "#/components/charts/format";
import type { TimeSeriesData, TimeSeriesLine } from "#/components/charts/options";
import { foldedSeries, sumOf } from "#/components/charts/series";
import {
  BILLING_NAMES,
  BILLING_UNKNOWN_REASON,
  MONEY_KIND_OF,
  NO_BILLING_AMOUNTS,
  basisAmount,
  billingKindOf,
  billingSplit,
  dollarAmounts,
  isBasisKind,
  isBillingKind,
  presentBillingKinds,
} from "#/lib/billing";
import type { BillingAmounts, SpendBasis } from "#/lib/billing";
import { harnessName } from "#/lib/harness";
import { modelName } from "#/lib/model-name";
import { rankedName } from "#/lib/session-name";
import { dimensionOf } from "#/lib/metric-pages";
import {
  bucketedTimes,
  displayValue,
  firstPointValue,
  metricValue,
  seriesTotal,
} from "#/lib/metric-reads";
import type { Split } from "./usage-queries";
import type { MetricSeries } from "#/lib/metric-reads";

// Pure transforms from the usage metrics' answers to what the Usage page draws. Every value leaves
// here in the unit the kit formats: dollars for `nano_usd`, 0–100 for a `ratio`, counts as they are.

/**
 * How a metric's values combine across series: `sum` adds (spend, tokens); `distinct` counts
 * distinct calls or sessions, which never add across models; `ratio` never combines at all.
 */
export type Combine = "sum" | "distinct" | "ratio";

/**
 * A model chart draws this many models, the largest first, so a split by model stays readable; a
 * sum folds the rest into "Other".
 */
export const CHART_MODEL_COUNT = 5;

// The API never sends an empty dimension value, so a split keys an unknown one (null) as the empty
// string, since a chart series' id is a string.
const UNKNOWN_SERIES_ID = "";

/** The id of the series that draws the dimension value `value`, null for an unknown one. */
function seriesId(value: string | null): string {
  return value ?? UNKNOWN_SERIES_ID;
}

/** The dimension value the series `id` draws, null for an unknown one: `seriesId`'s inverse. */
function seriesDimension(id: string): string | null {
  return id === UNKNOWN_SERIES_ID ? null : id;
}

/** The money of `seriesList` per billing kind, in dollars. */
function seriesAmounts(
  response: MetricResponseOutput,
  seriesList: readonly MetricSeries[],
): BillingAmounts {
  const amounts = { ...NO_BILLING_AMOUNTS };
  for (const series of seriesList) {
    amounts[billingKindOf(response, series)] += seriesTotal(response, [series]);
  }
  return amounts;
}

/** A money metric's spend per billing kind, in dollars, over every series. */
export function billingAmounts(response: MetricResponseOutput): BillingAmounts {
  return seriesAmounts(response, response.series);
}

/**
 * The sum of `seriesList` per bucket, `bucketCount` of them counted from `response`'s first, so a
 * compared period's buckets line up with the current one's by position; a total is one bucket. A
 * bucket no series answers is what the metric's value is when empty: zero for an amount, where
 * nothing happened, null for a ratio.
 */
export function bucketValues(
  response: MetricResponseOutput,
  seriesList: readonly MetricSeries[],
  bucketCount: number,
): Array<number | null> {
  const values: Array<number | null> = Array.from({ length: bucketCount }, () => null);
  for (const series of seriesList) {
    for (let index = 0; index < bucketCount; index++) {
      const point = series.points[index];
      if (point === undefined) break;
      const value = firstPointValue(response, point);
      if (value !== null) {
        values[index] = (values[index] ?? 0) + displayValue(response, value);
      }
    }
  }
  const empty = emptyValue(response);
  return values.map((value) => value ?? empty);
}

/**
 * The sum of `response`'s series at each of `times`, bucket starts in milliseconds, matching each
 * point by its start, so a read fetched apart from the one `times` came from lines up bucket by
 * bucket, whichever side of a bucket boundary each was fetched on. A time no point starts at holds
 * what the metric's value is when empty, as `bucketValues`.
 */
function valuesAt(response: MetricResponseOutput, times: readonly number[]): Array<number | null> {
  const positions = new Map(times.map((time, position) => [time, position]));
  const values: Array<number | null> = times.map(() => null);
  for (const series of response.series) {
    for (const point of series.points) {
      const position = positions.get(Date.parse(point.start));
      const value = firstPointValue(response, point);
      if (position !== undefined && value !== null) {
        values[position] = (values[position] ?? 0) + displayValue(response, value);
      }
    }
  }
  const empty = emptyValue(response);
  return values.map((value) => value ?? empty);
}

/** The cache hit rate's metric, whose idle bucket missed nothing. */
const CACHE_HIT_METRIC = "usage.cache_read_share";

/**
 * What a bucket no series answers holds: zero for an amount, null for a ratio, and 100 for the
 * cache hit rate, which a chart draws as 100% less the bucket's missed share, so an idle bucket
 * keeps the line continuous.
 */
function emptyValue(response: MetricResponseOutput): number | null {
  const { empty_bucket: emptyBucket } = metricValue(response);
  switch (emptyBucket) {
    case "zero":
      return 0;
    case "gap":
      return response.metric === CACHE_HIT_METRIC ? 100 : null;
    default: {
      const unknown: never = emptyBucket;
      throw new Error(`cannot read empty bucket ${String(unknown)}`);
    }
  }
}

/** `response`'s series grouped by the value of the dimension `name`, in first-seen order. */
export function seriesBy(
  response: MetricResponseOutput,
  name: string,
): Map<string | null, readonly MetricSeries[]> {
  return groupedBy(response, (answer, series) => dimensionOf(answer, series, name));
}

/** What a split chart draws, besides the answer it splits. */
interface SplitOptions {
  readonly split: Split;
  readonly combine: Combine;
  readonly bucketCount: number;
  /**
   * The same metric over the same period with no buckets, which gives each series its total and
   * its spend's split: a total is its own query, never a sum of buckets.
   */
  readonly totals: MetricResponseOutput;
  /**
   * The models to draw on a model split, null for an unknown one, as the current period's totals
   * rank them, so a compared period draws the same ones; null to rank `totals`' own.
   */
  readonly modelIds: ReadonlyArray<string | null> | null;
  /** Names each bucket's split by billing kind under a spend's part in a line chart's tooltip. */
  readonly hasBucketSplits?: boolean;
}

/** The one line of `response`, an answer over every call, in its first `bucketCount` buckets. */
export function overallValues(
  response: MetricResponseOutput,
  bucketCount: number,
): Array<number | null> {
  return bucketValues(response, response.series, bucketCount);
}

/**
 * `response` split by billing kind, harness or model, one value per bucket position, each spend
 * naming its split by billing kind on hover. A model split keeps the `CHART_MODEL_COUNT` largest,
 * with the rest summed into "Other" only for a sum: a distinct count or ratio has no correct
 * "Other". A distinct count's or ratio's part shows only when one series answers for it, and is
 * null otherwise, since its series never add.
 */
export function splitSeries(
  response: MetricResponseOutput,
  { split, combine, bucketCount, totals, modelIds, hasBucketSplits = false }: SplitOptions,
): TimeSeriesLine[] {
  // Only a model split draws a ranked few, and only its totals keep the model.
  const kept = split === "model" ? (modelIds ?? rankedModelIds(totals)) : [];
  // The main chart keeps five models, the smaller charts three. Count the rest once per model
  // across buckets, totals, harnesses and billing kinds so each key explains its own subtotal.
  const otherModels = new Set<string | null>();
  const keyOf = (answer: MetricResponseOutput, series: MetricSeries): string => {
    switch (split) {
      case "billing":
        return seriesId(dimensionOf(answer, series, "billing_kind"));
      case "harness":
        return seriesId(dimensionOf(answer, series, "harness"));
      case "model": {
        const model = dimensionOf(answer, series, "model");
        if (kept.includes(model)) return seriesId(model);
        otherModels.add(model);
        return OTHER_MODELS_ID;
      }
      default: {
        const unknown: never = split;
        throw new Error(`cannot split by ${String(unknown)}`);
      }
    }
  };
  const bucketGroups = groupedBy(response, keyOf);
  const totalGroups = groupedBy(totals, keyOf);

  const ids = splitIds(split, {
    totals,
    keys: new Set([...totalGroups.keys(), ...bucketGroups.keys()]),
    kept,
    hasOther: combine === "sum",
  });

  const isAddable = combine === "sum";
  const isMoney = metricValue(response).unit === "nano_usd";
  // A spend's part, a harness or a model, spans billing kinds, so it names its split per bucket.
  const hasSplits = hasBucketSplits && split !== "billing" && isMoney;
  return ids.map((id) => {
    const bucketMembers = bucketGroups.get(id) ?? [];
    const totalMembers = totalGroups.get(id) ?? [];
    const values =
      isAddable || bucketMembers.length <= 1
        ? bucketValues(response, bucketMembers, bucketCount)
        : Array.from({ length: bucketCount }, () => null);
    const detail = seriesDetail(split, id, totals, totalMembers);
    // No overall for a distinct count or rate that several series answer for, or a rate with none.
    const overall = partTotal(totals, totalMembers, combine);
    // A billing kind's part of a spend carries that kind's own prefix, as a money split's rows do.
    const isKindOfMoney = isMoney && split === "billing" && isBillingKind(id);
    return {
      id,
      name: seriesName(split, id, otherModels),
      values,
      ...(isKindOfMoney ? { moneyKind: MONEY_KIND_OF[id] } : {}),
      ...(overall === null ? {} : { overall }),
      ...(detail === undefined ? {} : { detail }),
      ...(hasSplits ? { bucketDetails: bucketSplits(response, bucketMembers, bucketCount) } : {}),
    };
  });
}

/**
 * A figure's answers over one period keeping fewer dimensions, which the API answers for a figure
 * whose value doesn't add (a distinct count or a rate); throws for one without, a broken API
 * contract.
 */
export function groupingsOf(period: UsageFigurePeriodOutput): UsageFigureGroupingsOutput {
  if (period.groupings === null) {
    throw new Error(`cannot find the groupings of figure ${period.total.metric}`);
  }
  return period.groupings;
}

/**
 * A figure's line over every call in `period`, as one answer: a sum's series, which add into it, or
 * a distinct count's or a rate's own line (`groupingsOf`), which its series never add up to.
 */
export function wholeSeries(
  period: UsageFigurePeriodOutput,
  combine: Combine,
): MetricResponseOutput {
  return combine === "sum" ? period.buckets : groupingsOf(period).overall;
}

/**
 * The totals and series a figure's chart splits by `split` over `period`: its own for a sum or a
 * billing split, else a distinct count's or a rate's answers grouped by that dimension alone
 * (`groupingsOf`), since its series split each part further, by billing kind, account and the rest,
 * into series that never add.
 */
export function splitAnswers(
  period: UsageFigurePeriodOutput,
  split: Split,
  combine: Combine,
): UsageFigureGroupingOutput {
  return combine === "sum" || split === "billing" ? period : groupingsOf(period)[split];
}

/**
 * A figure chart's parts over `period`: its answers for the split (`splitAnswers`) split as
 * `splitSeries` splits them. A model split draws the models those answers' totals rank largest.
 */
export function figureParts(
  period: UsageFigurePeriodOutput,
  options: Omit<SplitOptions, "totals" | "modelIds">,
): TimeSeriesLine[] {
  const { total, buckets } = splitAnswers(period, options.split, options.combine);
  return splitSeries(buckets, { ...options, totals: total, modelIds: null });
}

/** Each of the first `bucketCount` buckets' spend of `seriesList` split by billing kind; null where it's zero. */
function bucketSplits(
  response: MetricResponseOutput,
  seriesList: readonly MetricSeries[],
  bucketCount: number,
): Array<string | null> {
  // Read each series once. Copying it for every hour makes opening a model breakdown expensive.
  const buckets = Array.from({ length: bucketCount }, () => ({ ...NO_BILLING_AMOUNTS }));
  for (const series of seriesList) {
    const kind = billingKindOf(response, series);
    for (const [index, point] of series.points.entries()) {
      const amounts = buckets[index];
      if (amounts === undefined) break;
      const value = firstPointValue(response, point);
      if (value !== null) amounts[kind] += displayValue(response, value);
    }
  }
  return buckets.map((amounts) =>
    presentBillingKinds(amounts).length === 0 ? null : billingSplit(amounts),
  );
}

/**
 * A split part's total from its `members` in the answer with no buckets: their sum for a sum; for
 * a distinct count or ratio its one series' value, zero for a count without series, else null.
 */
function partTotal(
  totals: MetricResponseOutput,
  members: readonly MetricSeries[],
  combine: Combine,
): number | null {
  if (combine === "sum" || members.length === 1) return seriesTotal(totals, members);
  return combine === "distinct" && members.length === 0 ? 0 : null;
}

/**
 * What a split series' total is made of, on hover: a spend's split by billing kind, or for "Billing
 * unknown" why it's unknown; undefined for a series that isn't money.
 */
function seriesDetail(
  split: Split,
  id: string,
  totals: MetricResponseOutput,
  members: readonly MetricSeries[],
): string | undefined {
  if (split === "billing" && id === "unknown") return BILLING_UNKNOWN_REASON;
  return metricValue(totals).unit === "nano_usd"
    ? billingSplit(seriesAmounts(totals, members))
    : undefined;
}

/**
 * The series a split draws, in its order: the billing kinds with spend in `totals`, every harness
 * in `keys`, or the `kept` models and, when `hasOther`, "Other" if anything falls in it.
 */
function splitIds(
  split: Split,
  {
    totals,
    keys,
    kept,
    hasOther,
  }: {
    totals: MetricResponseOutput;
    keys: ReadonlySet<string>;
    kept: ReadonlyArray<string | null>;
    hasOther: boolean;
  },
): string[] {
  switch (split) {
    case "billing":
      return presentBillingKinds(billingAmounts(totals));
    case "harness":
      return [...keys];
    case "model": {
      const ids = kept.map(seriesId);
      return hasOther && keys.has(OTHER_MODELS_ID) ? [...ids, OTHER_MODELS_ID] : ids;
    }
    default: {
      const unknown: never = split;
      throw new Error(`cannot split by ${String(unknown)}`);
    }
  }
}

/** A split series' name: a billing kind's, a harness's or a model's, or "Other". */
function seriesName(split: Split, id: string, otherModels: ReadonlySet<string | null>): string {
  switch (split) {
    case "billing":
      return isBillingKind(id) ? BILLING_NAMES[id] : id;
    case "harness":
      return harnessName(id);
    case "model":
      if (id === OTHER_MODELS_ID && otherModels.size > 0) {
        // An unknown model can stand for several different models.
        return otherModels.has(null) ? "Other" : countOf(otherModels.size, "other model");
      }
      return modelName(seriesDimension(id));
    default: {
      const unknown: never = split;
      throw new Error(`cannot name a series split by ${String(unknown)}`);
    }
  }
}

/** `response`'s series grouped by `keyOf`, in first-seen order. */
function groupedBy<TKey>(
  response: MetricResponseOutput,
  keyOf: (answer: MetricResponseOutput, series: MetricSeries) => TKey,
): Map<TKey, readonly MetricSeries[]> {
  const groups = new Map<TKey, MetricSeries[]>();
  for (const series of response.series) {
    const key = keyOf(response, series);
    const members = groups.get(key);
    if (members === undefined) groups.set(key, [series]);
    else members.push(series);
  }
  return groups;
}

/**
 * The models a model split draws, largest total first, ties by id; null stands
 * for a model the API doesn't know.
 */
export function rankedModelIds(
  totals: MetricResponseOutput,
  limit = CHART_MODEL_COUNT,
): Array<string | null> {
  const perModel = [...seriesBy(totals, "model")].map(([model, members]) => ({
    id: seriesId(model),
    name: modelName(model),
    values: [seriesTotal(totals, members)],
  }));
  // foldedSeries ranks as every chart does; its "Other" falls past the kept count.
  return foldedSeries(perModel, limit)
    .slice(0, limit)
    .map((folded) => seriesDimension(folded.id));
}

/**
 * A spend's series toward `basis`: every billing kind for the total, API and Extra usage for money
 * spent, Plan value for plan value.
 */
export function basisResponse(
  response: MetricResponseOutput,
  basis: SpendBasis,
): MetricResponseOutput {
  return {
    ...response,
    series: response.series.filter((series) => {
      const kind = dimensionOf(response, series, "billing_kind");
      return kind !== null && isBillingKind(kind) && isBasisKind(kind, basis);
    }),
  };
}

/**
 * The spend figure's answers toward `basis` (`basisResponse`): every billing kind for the total,
 * money spent, or plan value.
 */
export function basisAnswer(answer: UsageFigureOutput, basis: SpendBasis): UsageFigureOutput {
  const ofBasis = (period: UsageFigureOutput["current"]): UsageFigureOutput["current"] => ({
    total: basisResponse(period.total, basis),
    buckets: basisResponse(period.buckets, basis),
    headline: basisResponse(period.headline, basis),
    groupings: period.groupings,
  });
  return {
    ...answer,
    current: ofBasis(answer.current),
    compared: answer.compared === null ? null : ofBasis(answer.compared),
  };
}

function tokenCount(count: number): string {
  return `${count.toLocaleString("en-US")} ${count === 1 ? "token" : "tokens"}`;
}

/** All processed tokens, including cache reads, in totals but missing from charts over time. */
export function undatedLine(tokens: UsageFigureOutput | undefined): string | null {
  if (tokens === undefined) return null;
  const count = (period: UsageFigurePeriodOutput) =>
    period.buckets.series.reduce((sum, series) => sum + (series.undated?.values[0] ?? 0), 0);
  const current = count(tokens.current);
  const compared = tokens.compared === null ? 0 : count(tokens.compared);
  const parts = [
    current === 0 ? null : tokenCount(current),
    compared === 0 ? null : `${tokenCount(compared)} of the comparison`,
  ].filter((part) => part !== null);
  if (parts.length === 0) return null;
  return `Charts over time leave out ${parts.join(" and ")} whose time isn’t known. The totals include them.`;
}

/** `response` without its cache-read series: what `scry.tokens` counts as new tokens. */
function withoutCacheReads(response: MetricResponseOutput): MetricResponseOutput {
  return {
    ...response,
    series: response.series.filter(
      (series) => dimensionOf(response, series, "kind") !== "cache_read",
    ),
  };
}

/**
 * The Tokens figure's answers as new tokens: output, uncached input and cache writes, without
 * cache reads, which track context length rather than work and show through Cache hit. Tokens add,
 * so the headline is the filtered total.
 */
export function newTokensAnswer(answer: UsageFigureOutput): UsageFigureOutput {
  const newTokens = (period: UsageFigureOutput["current"]): UsageFigureOutput["current"] => {
    const total = withoutCacheReads(period.total);
    return {
      total,
      buckets: withoutCacheReads(period.buckets),
      headline: total,
      groupings: period.groupings,
    };
  };
  return {
    ...answer,
    current: newTokens(answer.current),
    compared: answer.compared === null ? null : newTokens(answer.compared),
  };
}

/** The range's tokens per kind, as the token-mix bar shows them. */
export interface TokenCounts {
  readonly cacheRead: number;
  readonly cacheWrite: number;
  readonly inputUncached: number;
  readonly output: number;
}

/** `total`, a `scry.tokens` answer with no time buckets, summed by kind across cache lifetimes. */
export function tokenMix(total: MetricResponseOutput): TokenCounts {
  const byKind = seriesBy(total, "kind");
  const kindTotal = (...kinds: string[]) =>
    seriesTotal(
      total,
      kinds.flatMap((kind) => byKind.get(kind) ?? []),
    );
  return {
    cacheRead: kindTotal("cache_read"),
    cacheWrite: kindTotal("cache_write_5m", "cache_write_1h", "cache_write_unspecified"),
    inputUncached: kindTotal("input_uncached"),
    output: kindTotal("output"),
  };
}

/** One model's row in the "Spend by model" table, over the range: a model under one harness. */
export interface ModelRow {
  /** The row's key: its harness and model, unique per row. */
  readonly id: string;
  /** The model's id, or null when the API knows none. */
  readonly model: string | null;
  /** The harness that ran it, by the API's id, or null when the API knows none. */
  readonly harness: string | null;
  /** Exact: a model's series split its calls, which have one harness, account and person each. */
  readonly calls: number;
  readonly tokens: number;
  /** The share of input read from cache, 0–100, or null when no single series answers for it. */
  readonly cacheHit: number | null;
  /** Spend by billing kind in dollars, or null without a priced line. */
  readonly amounts: BillingAmounts | null;
}

/** The totals the model table reads, each an answer with no buckets. */
interface ModelTotals {
  readonly spend: MetricResponseOutput;
  readonly calls: MetricResponseOutput;
  readonly tokens: MetricResponseOutput;
  readonly cacheHit: MetricResponseOutput;
}

// Model and harness ids hold no NUL, so it joins them into one row key.
const ROW_KEY_SEPARATOR = "\u0000";

/**
 * A model row's key: its harness and model, since two harnesses can run one model id, such as the
 * unknown model of calls that name none. An unknown id keys as the series of a split do.
 */
function modelRowKey(response: MetricResponseOutput, series: MetricSeries): string {
  return [dimensionOf(response, series, "harness"), dimensionOf(response, series, "model")]
    .map(seriesId)
    .join(ROW_KEY_SEPARATOR);
}

/** Every model with spend, calls or tokens in the range, one row per model and harness. */
export function modelRows(totals: ModelTotals): ModelRow[] {
  const spend = groupedBy(totals.spend, modelRowKey);
  const calls = groupedBy(totals.calls, modelRowKey);
  const tokens = groupedBy(totals.tokens, modelRowKey);
  const cacheHit = groupedBy(totals.cacheHit, modelRowKey);
  const keys = new Set([...spend.keys(), ...calls.keys(), ...tokens.keys()]);
  return [...keys].map((key) => {
    const [harness = UNKNOWN_SERIES_ID, model = UNKNOWN_SERIES_ID] = key.split(ROW_KEY_SEPARATOR);
    const priced = spend.get(key);
    const ownCache = cacheHit.get(key) ?? [];
    return {
      id: key,
      model: seriesDimension(model),
      harness: seriesDimension(harness),
      calls: seriesTotal(totals.calls, calls.get(key) ?? []),
      tokens: seriesTotal(totals.tokens, tokens.get(key) ?? []),
      cacheHit: ownCache.length === 1 ? seriesTotal(totals.cacheHit, ownCache) : null,
      amounts: priced === undefined ? null : seriesAmounts(totals.spend, priced),
    };
  });
}

/** One of the range's most expensive sessions, as its table row shows it. */
export interface SessionRow {
  readonly id: string;
  /**
   * Its title, else its first prompt's line, else its harness and the first 8 hex digits of its id;
   * "Deleted session" for a deleted one.
   */
  readonly title: string;
  /** Whether only its usage was kept, so it has no page to open. */
  readonly isDeleted: boolean;
  /** Whether the title is its first prompt's line. */
  readonly isPrompt: boolean;
  readonly harness: string;
  /** The model it spent the most on, or null when the API knows none. */
  readonly model: string | null;
  /** Its working folder, or null when unknown. */
  readonly cwd: string | null;
  readonly turns: number;
  /** Its new tokens: output, uncached input and cache writes, without cache reads. */
  readonly tokens: number;
  readonly amounts: BillingAmounts;
  /** Its spend toward the ranking's basis (`basisAmount`), which the table sorts by. */
  readonly spend: number;
  /** Its call lines with no price in force, which `amounts` leaves out. */
  readonly unpricedLines: number;
}

/** The costliest sessions' rows, ranked by `basis`, in the API's order. */
export function sessionRows(sessions: CostliestSessionsOutput, basis: SpendBasis): SessionRow[] {
  return sessions.items.map((session) => {
    const amounts = dollarAmounts(session.cost_estimated_nano_usd);
    const shortId = session.session_id.replaceAll(/[^0-9a-f]/giu, "").slice(0, 8);
    return {
      id: session.session_id,
      title: rankedName(session) ?? `${harnessName(session.harness)} ${shortId}`,
      isDeleted: session.is_deleted,
      isPrompt: session.first_prompt !== null,
      harness: session.harness,
      // The costliest sessions' API sends an unknown model as the empty string.
      model: session.model === "" ? null : session.model,
      cwd: session.cwd,
      turns: session.turn_count,
      tokens: session.new_token_count,
      amounts,
      spend: basisAmount(amounts, basis),
      unpricedLines: session.unpriced_line_count,
    };
  });
}

/**
 * What a range's spend leaves out: calls missing a price, by the models that lack one, and requests
 * aborted at a cost no surface reports.
 */
export interface Coverage {
  readonly unpricedCalls: number;
  /** The display names of the models lacking a price, sorted. */
  readonly unpricedModels: readonly string[];
  readonly abortedCalls: number;
}

/** `usage.coverage`'s answer, summed by status. */
export function coverage(response: MetricResponseOutput): Coverage {
  const byStatus = seriesBy(response, "status");
  const unpriced = byStatus.get("unpriced") ?? [];
  // An unpriced call names every model it lacks a price for, comma-joined, with an empty item for
  // a line of no model id; a call with no model id names none (null).
  const models = new Set(
    unpriced.flatMap((series) => {
      const names = dimensionOf(response, series, "model");
      return names === null
        ? [modelName(null)]
        : names.split(",").map((name) => {
            const model = name.trim();
            return modelName(model === "" ? null : model);
          });
    }),
  );
  const sortedModels = [...models];
  sortedModels.sort();
  return {
    unpricedCalls: seriesTotal(response, unpriced),
    unpricedModels: sortedModels,
    abortedCalls: seriesTotal(response, byStatus.get("aborted") ?? []),
  };
}

/**
 * What spend leaves out, in plain words for the Spent tile's warning, such as "12 gpt-reserve calls
 * have no price, so Spent leaves them out", or null when spend covers every call.
 */
export function unpricedLine(covered: Coverage): string | null {
  if (covered.unpricedCalls === 0) return null;
  const count = covered.unpricedCalls.toLocaleString("en-US");
  const models = covered.unpricedModels.join(", ");
  return covered.unpricedCalls === 1
    ? `1 ${models} call has no price, so Spent leaves it out.`
    : `${count} ${models} calls have no price, so Spent leaves them out.`;
}

/**
 * What spend leaves out past the calls `covered` counts, from `usage.unpriced_tokens`' answer: the
 * tokens of a model that only a running total names, such as "7 tokens of gpt-reserve have no price,
 * so Spent leaves them out."; null without any.
 */
export function unpricedRestLine(tokens: MetricResponseOutput, covered: Coverage): string | null {
  const rest = [...seriesBy(tokens, "model")].filter(
    ([model]) => !covered.unpricedModels.includes(modelName(model)),
  );
  const count = seriesTotal(
    tokens,
    rest.flatMap(([, series]) => series),
  );
  if (count === 0) return null;
  const models = rest.map(([model]) => modelName(model));
  models.sort();
  return count === 1
    ? `1 token of ${models.join(", ")} has no price, so Spent leaves it out.`
    : `${count.toLocaleString("en-US")} tokens of ${models.join(", ")} have no price, so Spent leaves them out.`;
}

/**
 * Aborted requests, counted beside spend rather than as $0: "2 aborted calls of unknown cost
 * aren't in spend."; null when none aborted.
 */
export function abortedNote(covered: Coverage): string | null {
  if (covered.abortedCalls === 0) return null;
  const calls =
    covered.abortedCalls === 1 ? "call of unknown cost isn't" : "calls of unknown cost aren't";
  return `${covered.abortedCalls.toLocaleString("en-US")} aborted ${calls} in spend.`;
}

/** Whether `series` of a `scry.tokens` answer counts cache reads. */
function isCacheRead(response: MetricResponseOutput, series: MetricSeries): boolean {
  return dimensionOf(response, series, "kind") === "cache_read";
}

/** Cache reads per new token over a period: its whole and per bucket. */
export interface ReReadRatio {
  /** Over the whole period; null without a new token. */
  readonly overall: number | null;
  /** Each bucket's ratio, null for a bucket without a new token. */
  readonly chart: TimeSeriesData;
}

/** Cache reads over new tokens; null without a new token. */
function readsPerNewToken(reads: number, fresh: number): number | null {
  return fresh === 0 ? null : reads / fresh;
}

/**
 * How many times a period's context was read again for each new token, from its `scry.tokens`
 * answers by kind, cache reads included: cache reads over output, uncached input and cache writes.
 */
export function reReadRatio(
  period: Pick<UsageFigureOutput["current"], "buckets" | "total">,
): ReReadRatio {
  const { buckets, total } = period;
  const bucketed = bucketedTimes(buckets);
  const reads = buckets.series.filter((series) => isCacheRead(buckets, series));
  const fresh = buckets.series.filter((series) => !isCacheRead(buckets, series));
  const readValues = bucketValues(buckets, reads, bucketed.times.length);
  const freshValues = bucketValues(buckets, fresh, bucketed.times.length);
  return {
    overall: readsPerNewToken(
      seriesTotal(
        total,
        total.series.filter((series) => isCacheRead(total, series)),
      ),
      seriesTotal(
        total,
        total.series.filter((series) => !isCacheRead(total, series)),
      ),
    ),
    chart: {
      ...bucketed,
      series: [
        {
          id: "ratio",
          name: "Cache reads per new token",
          values: readValues.map((read, index) =>
            readsPerNewToken(read ?? 0, freshValues[index] ?? 0),
          ),
        },
      ],
    },
  };
}

/** How often calls arrived after their session's cache went cold, over the range. */
export interface CacheWarmth {
  readonly coldCalls: number;
  readonly calls: number;
  /** Each bucket's cold calls as a share of its calls, 0–100; null for a bucket without a call. */
  readonly chart: TimeSeriesData;
}

/**
 * `usage.cache_misses_after_idle` against `usage.calls` over every call, both per bucket, each read
 * on its own, so their points line up by start (`valuesAt`).
 */
export function cacheWarmth(cold: MetricResponseOutput, calls: MetricResponseOutput): CacheWarmth {
  // A range without a cold call may answer no series, so the calls give the buckets then.
  const bucketed = bucketedTimes(cold.series.length === 0 ? calls : cold);
  const coldValues = valuesAt(cold, bucketed.times);
  const callValues = valuesAt(calls, bucketed.times);
  return {
    coldCalls: sumOf(coldValues),
    calls: sumOf(callValues),
    chart: {
      ...bucketed,
      series: [
        {
          id: "cold",
          name: "Calls after the cache went cold",
          values: coldValues.map((value, index) => {
            const bucketCalls = callValues[index] ?? 0;
            return bucketCalls === 0 ? null : ((value ?? 0) / bucketCalls) * 100;
          }),
        },
      ],
    },
  };
}

/** A count of sessions from one page of the fullest, which may stop short of every session. */
export interface SessionCount {
  readonly count: number;
  /** The page ended before the count did, so there are at least `count`. */
  readonly isAtLeast: boolean;
}

/** One session's largest share of its context window. */
interface ContextPeak {
  readonly sessionId: string;
  /** 0–100. */
  readonly sharePercent: number;
}

/** The range's sessions that came near their context window. */
export interface ContextPeaks {
  /** The fullest sessions, fullest first. */
  readonly sessions: readonly ContextPeak[];
  readonly pastNinety: SessionCount;
  readonly pastThreeQuarters: SessionCount;
}

/** How many of the fullest sessions list. */
const CONTEXT_PEAK_ROWS = 8;

/**
 * The fullest sessions of `peaks`, a page of `usage.context_window_share` by session fullest first,
 * and how many passed 90% and 75% of their window; a count reaching the page's end is a floor when
 * the API has more pages.
 */
export function contextPeaks(peaks: MetricResponseOutput): ContextPeaks {
  const sessions = peaks.series.flatMap((series) => {
    const sessionId = dimensionOf(peaks, series, "session_id");
    const [point] = series.points;
    const share = point === undefined ? null : firstPointValue(peaks, point);
    return sessionId === null || share === null
      ? []
      : [{ sessionId, sharePercent: displayValue(peaks, share) }];
  });
  const last = sessions.at(-1);
  const hasMore = peaks.next_page_token !== null;
  const countPast = (percent: number): SessionCount => ({
    count: sessions.filter((session) => session.sharePercent >= percent).length,
    isAtLeast: hasMore && last !== undefined && last.sharePercent >= percent,
  });
  return {
    sessions: sessions.slice(0, CONTEXT_PEAK_ROWS),
    pastNinety: countPast(90),
    pastThreeQuarters: countPast(75),
  };
}
