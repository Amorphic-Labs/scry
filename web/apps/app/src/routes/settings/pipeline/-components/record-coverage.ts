import { formatCount } from "#/components/charts/format";
import { rangePhrase } from "#/lib/time-range";
import type { TimeRange } from "#/lib/time-range";
import type { TabSummary } from "./pipeline-tab-bar";
import { lostCount } from "./record-accounting";
import type { KindCounts } from "./record-accounting";

/**
 * How much of a range the record counts cover: none before scry has counted any; none when
 * counting began after the range, as `sincePhrase` words it; all of it when counting began before
 * the range; else the part `coveredPhrase` words, from counting's start.
 */
export type Coverage =
  | { readonly extent: "none" }
  | { readonly extent: "after"; readonly sincePhrase: string }
  | { readonly extent: "whole" }
  | { readonly extent: "partial"; readonly sincePhrase: string; readonly coveredPhrase: string };

/**
 * The coverage of `range`, which spans `fromMs` to `toMs`, when the counts reach back to
 * `countingStart`, the newest record time of the oldest row counted (null before any is counted),
 * in `timeZone`. A fixed range names both ends of its covered
 * part; one that runs to now names only its start.
 */
export function coverageOf(
  countingStart: string | null,
  { range, fromMs, toMs }: { range: TimeRange; fromMs: number; toMs: number },
  timeZone: string,
): Coverage {
  if (countingStart === null) return { extent: "none" };
  const startMs = Date.parse(countingStart);
  if (startMs <= fromMs) return { extent: "whole" };
  const sincePhrase = rangePhrase({ kind: "since", startMs }, timeZone);
  if (startMs >= toMs) return { extent: "after", sincePhrase };
  const coveredPhrase =
    range.kind === "absolute"
      ? `from ${rangePhrase({ kind: "absolute", startMs, durationMs: toMs - startMs }, timeZone)}`
      : sincePhrase;
  return { extent: "partial", sincePhrase, coveredPhrase };
}

const NOTHING_COUNTED = "scry hasn't counted any records yet.";

/** Records' empty state: what the counts cover holds no record, or they cover none of `range`. */
export function noRecords(coverage: Coverage, range: string): string {
  switch (coverage.extent) {
    case "none":
      return NOTHING_COUNTED;
    case "after":
      return `No records counted in the ${range}: records are counted only ${coverage.sincePhrase}`;
    case "whole":
      return `No records counted in the ${range}`;
    case "partial":
      return `No records counted ${coverage.coveredPhrase}`;
    default: {
      const unknown: never = coverage;
      throw new Error(`cannot word coverage ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * Needs a look's empty state over `range`: its forks, calls and unlinked rows cover the whole range,
 * while its records cover only what `coverage` says.
 */
export function nothingToLookAt(coverage: Coverage, range: string): string {
  const nothing = `Nothing needs a look in the ${range}`;
  switch (coverage.extent) {
    case "whole":
      return nothing;
    case "none":
      return `${nothing}, and ${NOTHING_COUNTED}`;
    case "after":
      return `${nothing}; records are counted only ${coverage.sincePhrase}`;
    case "partial":
      return `${nothing}; records are counted ${coverage.coveredPhrase}`;
    default: {
      const unknown: never = coverage;
      throw new Error(`cannot word coverage ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * The Records tab's state in the bar: the range's records lost from core, unmapped, malformed or
 * oversized, once its counts and counting's start load; unknown when counting covers none of the
 * range.
 */
export function recordsSummary(
  coverage: Coverage | null,
  totals: KindCounts["counts"],
  queries: ReadonlyArray<{ readonly status: string }>,
): TabSummary {
  if (coverage === null) {
    return queries.some((query) => query.status === "error")
      ? { status: "unknown" }
      : { status: "pending" };
  }
  if (coverage.extent === "none" || coverage.extent === "after") return { status: "unknown" };
  const lost = lostCount(totals);
  return {
    status: "known",
    level: lost > 0 ? "critical" : "healthy",
    figure: `${formatCount(lost)} not mapped`,
  };
}
