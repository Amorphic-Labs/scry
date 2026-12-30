import type { UsageFigureOutput } from "@scry/api/model";
import { formatMonthDay, formatShare, formatTooltipTime } from "#/components/charts/format";
import { OTHER_MODELS_ID } from "#/components/charts/palette";
import { TruncatedText } from "#/components/ui/truncated-text";
import { SmallMultiples } from "#/components/report/small-multiples";
import { SmallMultiplesSkeleton } from "#/components/report/small-multiples-skeleton";
import { bucketedTimes } from "#/lib/metric-reads";
import { COMPARE_NAMES, pointEndMs, useTimeWindow } from "#/lib/time-range";
import { splitAnswers, splitSeries } from "./usage-data";
import type { Combine } from "./usage-data";

interface ModelMultiplesProps {
  modelIds: ReadonlyArray<string | null>;
  colors: ReadonlyMap<string, string>;
  /** The picked measure's answers, already toward one basis or as new tokens; undefined until they load. */
  answer: UsageFigureOutput | undefined;
  /** How the measure's parts combine: only a sum folds its smaller models into "Other". */
  combine: Combine;
  /** Whether each chart draws a running total (its end height the model's share) or its buckets. */
  isRunningTotal: boolean;
  format: (value: number) => string;
  label: string;
  /** What a range with nothing of the measure reads, such as "No money spent in the last 7 days". */
  emptyMessage: string;
}

/**
 * The picked measure per bucket, one small chart per model on a shared scale with the period
 * before dashed behind it, so each model's size, rhythm and change compare without a legend.
 */
export function ModelMultiples({
  modelIds,
  colors,
  answer,
  combine,
  isRunningTotal,
  format,
  label,
  emptyMessage,
}: ModelMultiplesProps) {
  const { compare } = useTimeWindow();
  if (answer === undefined) return <SmallMultiplesSkeleton count={combine === "sum" ? 4 : 3} />;
  const { current, compared } = answer;
  const times = bucketedTimes(current.buckets);
  // The top three models, the rest of a sum folded into one "Other" panel.
  const split = (period: typeof current) => {
    const { total, buckets } = splitAnswers(period, "model", combine);
    return splitSeries(buckets, {
      split: "model",
      combine,
      bucketCount: times.times.length,
      totals: total,
      modelIds: modelIds.slice(0, 3),
    });
  };
  // A running total's panel ends at its share and its dashed line at its change; buckets keep
  // each bucket's own value.
  const isCumulative = isRunningTotal;
  const running = (values: ReadonlyArray<number | null>) => {
    const totals: number[] = [];
    let sum = 0;
    for (const value of values) {
      sum += value ?? 0;
      totals.push(sum);
    }
    return totals;
  };
  const shaped = (values: ReadonlyArray<number | null>) =>
    isCumulative ? running(values) : values;
  const lines = split(current);
  const previous =
    compared === null
      ? null
      : new Map(split(compared).map((line) => [line.id, shaped(line.values)]));
  const sumOf = (values: ReadonlyArray<number | null>) =>
    values.reduce<number>((sum, value) => sum + (value ?? 0), 0);
  const total = lines.reduce((sum, line) => sum + sumOf(line.values), 0);
  const zone = times.bucket.time_zone;
  const spanMs = (times.times.at(-1) ?? 0) - (times.times[0] ?? 0);
  const bucketLabels = times.times.map((time, index) => {
    const when = formatTooltipTime(time, {
      bucket: times.bucket,
      spanMs,
      endMs: pointEndMs(times.times, index, times.bucket),
    });
    return isCumulative ? `Through ${when}` : when;
  });
  if (total === 0) {
    return <p className="py-6 text-center text-sm text-muted-foreground">{emptyMessage}</p>;
  }
  return (
    <SmallMultiples
      label={label}
      shape={isCumulative ? "step" : "area"}
      items={lines.map((line) => {
        const before = previous?.get(line.id);
        return {
          id: line.id,
          // The raw id stays in the title; the label is the model's name in words.
          label: (
            <TruncatedText tip={line.id === OTHER_MODELS_ID ? undefined : line.id}>
              {line.name}
            </TruncatedText>
          ),
          values: shaped(line.values),
          // A running total's hover also reads the bucket's own value.
          ...(isCumulative ? { bucketValues: line.values } : {}),
          ...(before === undefined ? {} : { previous: before }),
          color: colors.get(line.id) ?? "var(--fg-3)",
          total: format(sumOf(line.values)),
          ...(combine !== "sum" || total === 0
            ? {}
            : { note: formatShare(sumOf(line.values) / total) }),
        };
      })}
      startLabel={times.times[0] === undefined ? "" : formatMonthDay(times.times[0], zone)}
      endLabel={
        times.times.at(-1) === undefined ? "" : formatMonthDay(times.times.at(-1) ?? 0, zone)
      }
      bucketLabels={bucketLabels}
      previousName={COMPARE_NAMES[compare]}
      format={format}
    />
  );
}
