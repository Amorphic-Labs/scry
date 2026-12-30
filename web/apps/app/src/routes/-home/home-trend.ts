import { speedLabel } from "./composition-data";
import type { UsageFigurePeriodOutput } from "@scry/api/model";
import type { ChartSeries } from "#/components/charts/series";
import { dimensionOf } from "#/lib/metric-pages";
import { seriesTotal } from "#/lib/metric-reads";
import {
  bucketValues,
  rankedModelIds,
  seriesBy,
  splitSeries,
} from "#/routes/usage/-components/usage-data";

export const HOME_METRIC_KEYS = ["spend", "tokens"] as const;
export type HomeMetric = (typeof HOME_METRIC_KEYS)[number];
export const HOME_GROUP_KEYS = [
  "model",
  "harness",
  "speed",
  "billing",
  "surface",
  "started_by",
] as const;
export type HomeGroup = (typeof HOME_GROUP_KEYS)[number];
export const HOME_GROUPS = {
  model: "Model",
  harness: "Harness",
  speed: "Speed",
  billing: "Billing",
  surface: "Surface",
  started_by: "Turn starter",
} as const satisfies Record<HomeGroup, string>;

const STARTER_LABELS = new Map([
  ["person", "Person"],
  ["harness", "Harness"],
  ["", "Not recorded"],
]);

/** Speed and starter are additive splits of the same cached lines as model and harness. */
function dimensionLines(
  period: UsageFigurePeriodOutput,
  dimension: "started_by" | "speed",
  bucketCount: number,
): ChartSeries[] {
  const buckets = seriesBy(period.buckets, dimension);
  return [...seriesBy(period.total, dimension)].map(([id, series]) => ({
    id: id ?? "",
    name:
      dimension === "speed"
        ? speedLabel(id ?? "")
        : (STARTER_LABELS.get(id ?? "") ?? id ?? "Not recorded"),
    overall: seriesTotal(period.total, series),
    values: bucketValues(period.buckets, buckets.get(id) ?? [], bucketCount),
  }));
}

/** Rank over the whole range. The cursor only changes the readout, never the order. */
export function homeLines(
  period: UsageFigurePeriodOutput,
  group: Exclude<HomeGroup, "surface">,
  bucketCount: number,
  { isExpanded }: { isExpanded: boolean },
): ChartSeries[] {
  const { total, buckets } = period;
  if (!total.dimensions.includes(group === "billing" ? "billing_kind" : group)) return [];
  if (group === "started_by" || group === "speed")
    return dimensionLines(period, group, bucketCount);
  return splitSeries(buckets, {
    split: group,
    combine: "sum",
    totals: total,
    bucketCount,
    modelIds:
      group === "model" ? rankedModelIds(total, isExpanded ? total.series.length : 4) : null,
  });
}

/** A session can use several models. Read distinct counts for each, never their sum. */
export function sessionCounts(
  period: UsageFigurePeriodOutput | undefined,
  group: HomeGroup,
): Map<string, number> {
  const response =
    group === "model" || group === "harness" ? period?.groupings?.[group].total : undefined;
  return new Map(
    response?.series.map((series) => [
      dimensionOf(response, series, group) ?? "",
      seriesTotal(response, [series]),
    ]),
  );
}
