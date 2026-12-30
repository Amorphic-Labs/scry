import type { MetricResponseOutput } from "@scry/api/model";
import type { BucketedTimes, ChartEvent } from "#/components/charts/options";
import type { ChartSeries } from "#/components/charts/series";
import { HARNESSES, harnessName, isHarness } from "#/lib/harness";
import type { Harness } from "#/lib/harness";
import { dimensionOf, valuesOf } from "#/lib/metric-pages";
import { bucketedTimes } from "#/lib/metric-reads";
import { OUTCOME_NAMES, isOutcome } from "./record-accounting";
import type { Outcome } from "./record-accounting";

/** One harness, stream and harness version's records of one outcome. */
interface OutcomeHistory {
  /** The harness that sent them; null for a connector's records or records that name none. */
  readonly harness: Harness | null;
  readonly stream: string | null;
  readonly harnessVersion: string | null;
  readonly outcome: Outcome;
  /** Its records in each of the read's buckets. */
  readonly records: readonly number[];
}

/** `pipeline.record_outcomes` over chart buckets, by harness, stream, harness version and outcome. */
export interface OutcomeHistories extends BucketedTimes {
  readonly histories: readonly OutcomeHistory[];
}

/** The records over time in `response`, a read grouped by at least the dimensions they name. */
export function outcomeHistories(response: MetricResponseOutput): OutcomeHistories {
  return {
    ...bucketedTimes(response),
    histories: response.series.map((series) => {
      const outcome = dimensionOf(response, series, "outcome");
      if (!isOutcome(outcome)) throw new Error(`cannot read record outcome ${String(outcome)}`);
      // The metric names a connector's stream owner as its harness, such as `scry`.
      const harness = dimensionOf(response, series, "harness");
      return {
        harness: harness !== null && isHarness(harness) ? harness : null,
        stream: dimensionOf(response, series, "stream"),
        harnessVersion: dimensionOf(response, series, "harness_version"),
        outcome,
        // Record counts fill an empty bucket with 0, so a null is only a missing point.
        records: valuesOf(response, series, "records").map((count) => count ?? 0),
      };
    }),
  };
}

/**
 * The start of the newest bucket in which `stream`'s records of `harnessVersion` had `outcome`;
 * null when none did.
 */
export function lastBucketStartMs(
  { times, histories }: OutcomeHistories,
  want: { stream: string | null; harnessVersion: string | null; outcome: Outcome },
): number | null {
  const matching = histories.filter(
    ({ stream, harnessVersion, outcome }) =>
      stream === want.stream && harnessVersion === want.harnessVersion && outcome === want.outcome,
  );
  for (let index = times.length - 1; index >= 0; index -= 1) {
    if (matching.some(({ records }) => (records[index] ?? 0) > 0)) return times[index] ?? null;
  }
  return null;
}

/** The first bucket any of `histories` has records in; `Infinity` when none does. */
function firstBucketIndex(histories: readonly OutcomeHistory[]): number {
  const indexes = histories.map(({ records }) => records.findIndex((count) => count > 0));
  return Math.min(Infinity, ...indexes.filter((index) => index !== -1));
}

/**
 * The start of the first bucket in which `stream`'s records carry `harnessVersion`; null when that
 * is also the stream's first bucket with any, since the version may have begun before the range.
 */
export function versionSinceMs(
  { times, histories }: OutcomeHistories,
  { stream, harnessVersion }: { stream: string | null; harnessVersion: string },
): number | null {
  const ofStream = histories.filter((history) => history.stream === stream);
  const first = firstBucketIndex(
    ofStream.filter((history) => history.harnessVersion === harnessVersion),
  );
  return first > firstBucketIndex(ofStream) ? (times[first] ?? null) : null;
}

/** Where `harness` sorts: scry's harnesses in their order, then the connectors. */
function harnessRank(harness: Harness | null): number {
  return harness === null ? HARNESSES.length : HARNESSES.indexOf(harness);
}

/** Orders harnesses as the page lists them, the connectors (null) last. */
export function byHarness(a: Harness | null, b: Harness | null): number {
  return harnessRank(a) - harnessRank(b);
}

/** The figures of the Records chart, in the order its tabs show them. */
export const RECORD_FIGURES = ["received", "mapped", "skipped", "unmapped", "malformed"] as const;

/** One figure of the Records chart: every record received, or the records of one outcome. */
export type RecordFigure = (typeof RECORD_FIGURES)[number];

/** Each figure's label. */
export const RECORD_FIGURE_NAMES = {
  received: "Received",
  mapped: OUTCOME_NAMES.mapped,
  skipped: OUTCOME_NAMES.skipped,
  unmapped: OUTCOME_NAMES.unmapped,
  malformed: OUTCOME_NAMES.malformed,
} as const satisfies Record<RecordFigure, string>;

/** What the page calls the records of streams no harness owns. */
export const CONNECTORS_NAME = "Connectors";

/**
 * The records `figure` counts per bucket, plain sums of the buckets' outcomes, one series per
 * harness with records in the read, the connectors' together, in the page's harness order. Every
 * record counts as received.
 */
export function figureSeries(
  { times, histories }: OutcomeHistories,
  figure: RecordFigure,
): ChartSeries[] {
  const sums = new Map<Harness | null, number[]>();
  for (const history of histories) {
    const values = sums.get(history.harness) ?? times.map(() => 0);
    if (figure === "received" || figure === history.outcome) {
      for (const [index, count] of history.records.entries()) {
        values[index] = (values[index] ?? 0) + count;
      }
    }
    sums.set(history.harness, values);
  }
  const harnesses = [...sums.keys()];
  harnesses.sort(byHarness);
  return harnesses.map((harness) => ({
    id: harness ?? "connectors",
    name: harness === null ? CONNECTORS_NAME : harnessName(harness),
    values: sums.get(harness) ?? [],
  }));
}

/**
 * A mark at the bucket where each harness version first has records, labelled such as "Claude
 * Code 2.1.318", or "Codex 0.165.0 first stamped" when its harness's earlier records were
 * unstamped, since then scry may only have begun to stamp it. A version that already has records
 * in its harness's first bucket with any is left out, since it may have begun before the range.
 * Only streams stamped somewhere in the range are weighed: hook and quota records never are.
 */
export function versionMarks({ times, histories }: OutcomeHistories): ChartEvent[] {
  const stampedStreams = new Set(
    histories
      .filter((history) => history.harnessVersion !== null && history.records.some((n) => n > 0))
      .map((history) => history.stream),
  );
  const harnessFirst = new Map<string, number>();
  const harnessFirstStamped = new Map<string, number>();
  const versionFirst = new Map<string, { harness: string; version: string; index: number }>();
  for (const { harness, stream, harnessVersion, records } of histories) {
    const index = records.findIndex((count) => count > 0);
    if (harness === null || index === -1 || !stampedStreams.has(stream)) continue;
    harnessFirst.set(harness, Math.min(harnessFirst.get(harness) ?? index, index));
    if (harnessVersion === null) continue;
    harnessFirstStamped.set(harness, Math.min(harnessFirstStamped.get(harness) ?? index, index));
    const key = JSON.stringify([harness, harnessVersion]);
    const known = versionFirst.get(key);
    if (known === undefined || index < known.index) {
      versionFirst.set(key, { harness, version: harnessVersion, index });
    }
  }
  return [...versionFirst.values()].flatMap(({ harness, version, index }) => {
    const timeMs = times[index];
    return timeMs === undefined || index <= (harnessFirst.get(harness) ?? index)
      ? []
      : [
          {
            timeMs,
            label: `${harnessName(harness)} ${version}${index === harnessFirstStamped.get(harness) ? " first stamped" : ""}`,
          },
        ];
  });
}
