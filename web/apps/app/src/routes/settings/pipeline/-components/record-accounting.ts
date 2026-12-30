import type { MetricResponseOutput, MetricSeriesOutput } from "@scry/api/model";
import { formatCount } from "#/components/charts/format";
import { dimensionOf } from "#/lib/metric-pages";
import type { PipelineTab } from "./pipeline-queries";

/** What normalizing did with a record, in the order the page shows them. */
export const OUTCOMES = [
  "mapped",
  "duplicate",
  "skipped",
  "unmapped",
  "malformed",
  "oversized",
] as const;

/** What the page calls a stream the records don't name. */
export const UNKNOWN_STREAM = "Unknown stream";

/** What the page calls a kind that couldn't be read, as an oversized placeholder's. */
export const UNREADABLE_KIND = "unreadable";

/** One record's outcome. */
export type Outcome = (typeof OUTCOMES)[number];

/** Each outcome's name in a figure's label and a column's header. */
export const OUTCOME_NAMES = {
  mapped: "Mapped",
  duplicate: "Duplicate",
  skipped: "Skipped by rule",
  unmapped: "Unmapped",
  malformed: "Malformed",
  oversized: "Oversized",
} as const satisfies Record<Outcome, string>;

/**
 * The outcomes whose records' facts never reach core: unmapped and malformed records stay in raw,
 * and an oversized one reaches raw only as a placeholder, its content left in the harness's file.
 */
export const LOST_OUTCOMES = [
  "unmapped",
  "malformed",
  "oversized",
] as const satisfies readonly Outcome[];

/** An outcome whose records are lost from core. */
export type LostOutcome = (typeof LOST_OUTCOMES)[number];

/** Whether records of `outcome` are lost from core. */
export function isLost(outcome: Outcome): outcome is LostOutcome {
  return LOST_OUTCOMES.some((lost) => lost === outcome);
}

/** The records lost from core, whatever the outcome that lost them. */
export function lostCount(counts: Readonly<Record<LostOutcome, number>>): number {
  return LOST_OUTCOMES.reduce((sum, outcome) => sum + counts[outcome], 0);
}

/** The records of one record kind, per outcome. */
export interface KindCounts {
  /** What tells the kind apart from every other: its harness, stream, version and kind. */
  readonly key: string;
  readonly harness: string | null;
  readonly stream: string | null;
  readonly harnessVersion: string | null;
  /** Null where the kind couldn't be read, as for an oversized placeholder. */
  readonly recordKind: string | null;
  readonly counts: Readonly<Record<Outcome, number>>;
}

/** Whether `name`, a value of the `outcome` dimension, is an outcome this page knows. */
export function isOutcome(name: string | null): name is Outcome {
  return OUTCOMES.some((outcome) => outcome === name);
}

function noCounts(): Record<Outcome, number> {
  return { mapped: 0, duplicate: 0, skipped: 0, unmapped: 0, malformed: 0, oversized: 0 };
}

/** Count `name` of the one point a totals answer gives `series`, which is never a gap. */
function countOf(response: MetricResponseOutput, series: MetricSeriesOutput, name: string): number {
  const index = response.values.findIndex((value) => value.name === name);
  const count = series.points[0]?.values[index];
  if (count === undefined || count === null) {
    throw new Error(`cannot read count ${name} of metric ${response.metric}`);
  }
  return count;
}

/**
 * Each record kind's counts from `pipeline.record_outcomes` grouped by at least harness, stream,
 * harness version, record kind and outcome, in the answer's order of kinds.
 */
export function kindCounts(response: MetricResponseOutput): KindCounts[] {
  const kinds = new Map<
    string,
    { kind: Omit<KindCounts, "counts">; counts: Record<Outcome, number> }
  >();
  for (const series of response.series) {
    const harness = dimensionOf(response, series, "harness");
    const stream = dimensionOf(response, series, "stream");
    const harnessVersion = dimensionOf(response, series, "harness_version");
    const recordKind = dimensionOf(response, series, "record_kind");
    const outcome = dimensionOf(response, series, "outcome");
    if (!isOutcome(outcome)) throw new Error(`cannot read record outcome ${String(outcome)}`);
    const key = JSON.stringify([harness, stream, harnessVersion, recordKind]);
    const entry = kinds.get(key) ?? {
      kind: { key, harness, stream, harnessVersion, recordKind },
      counts: noCounts(),
    };
    entry.counts[outcome] += countOf(response, series, "records");
    kinds.set(key, entry);
  }
  return [...kinds.values()].map(({ kind, counts }) => ({ ...kind, counts }));
}

/** The records of every kind, per outcome. */
export function outcomeTotals(kinds: readonly KindCounts[]): Record<Outcome, number> {
  const totals = noCounts();
  for (const kind of kinds) {
    for (const outcome of OUTCOMES) totals[outcome] += kind.counts[outcome];
  }
  return totals;
}

/** Every record counted, whatever its outcome. */
export function receivedCount(counts: Readonly<Record<Outcome, number>>): number {
  return OUTCOMES.reduce((sum, outcome) => sum + counts[outcome], 0);
}

/** What opening a look item shows: a stream's source panel, or the tab that holds the item. */
export type LookTarget =
  | { readonly opens: "source"; readonly stream: string }
  | { readonly opens: "monitor"; readonly monitorId: string }
  | { readonly opens: "tab"; readonly tab: PipelineTab };

/**
 * When a look item last happened: at `ms`; across the whole range, for a check no moment sets; or
 * unknown, while the records over time that say it haven't loaded.
 */
export type LookOccurrence =
  | {
      readonly occurrence: "last";
      /** Epoch ms of the moment, or of the start of the chart bucket that holds it. */
      readonly ms: number;
    }
  | { readonly occurrence: "range" }
  | { readonly occurrence: "unknown" };

/** A loss or gap the page leads with, most severe first. */
export interface LookItem {
  readonly key: string;
  /** `loss` drops a record's facts from core; `gap` is a known limit or a check that found a stream quiet. */
  readonly severity: "loss" | "gap";
  readonly label: string;
  readonly harness: string | null;
  /** Where it happened, such as a stream. */
  readonly source: string;
  readonly detail: string;
  readonly target: LookTarget;
  readonly when: LookOccurrence;
}

/** Where the gaps and unlinked rows open: the Records tab, the nearest tab to the counts they follow. */
const RECORDS_TARGET = { opens: "tab", tab: "records" } as const satisfies LookTarget;

/** A gap that holds across the whole range. */
const RANGE_WIDE = { occurrence: "range" } as const satisfies LookOccurrence;

/** A kind's name in a sentence, such as `attachment records`. */
function recordsOf(kind: KindCounts): string {
  const version = kind.harnessVersion === null ? "" : ` from ${kind.harnessVersion}`;
  return `${kind.recordKind ?? UNREADABLE_KIND} records${version}`;
}

/**
 * The unmapped, malformed and oversized records of each kind, in that order, each opening its
 * stream's panel; `lastMsOf` says when a kind last had records of an outcome, null while unknown.
 */
export function recordLookItems(
  kinds: readonly KindCounts[],
  lastMsOf: (kind: KindCounts, outcome: LostOutcome) => number | null,
): LookItem[] {
  const item = (kind: KindCounts, outcome: LostOutcome, detail: string): LookItem => {
    const lastMs = lastMsOf(kind, outcome);
    return {
      key: `${outcome}:${kind.key}`,
      severity: "loss",
      label: OUTCOME_NAMES[outcome],
      harness: kind.harness,
      source: kind.stream ?? UNKNOWN_STREAM,
      detail,
      // Records that name no stream have no panel to open.
      target: kind.stream === null ? RECORDS_TARGET : { opens: "source", stream: kind.stream },
      when: lastMs === null ? { occurrence: "unknown" } : { occurrence: "last", ms: lastMs },
    };
  };
  return [
    ...kinds
      .filter((kind) => kind.counts.unmapped > 0)
      .map((kind) =>
        item(
          kind,
          "unmapped",
          `${formatCount(kind.counts.unmapped)} ${recordsOf(kind)} that no rule maps; raw keeps them, and they map on replay once scry reads them`,
        ),
      ),
    ...kinds
      .filter((kind) => kind.counts.malformed > 0)
      .map((kind) =>
        item(
          kind,
          "malformed",
          `${formatCount(kind.counts.malformed)} ${recordsOf(kind)} that don't parse; raw keeps them`,
        ),
      ),
    ...kinds
      .filter((kind) => kind.counts.oversized > 0)
      .map((kind) =>
        item(
          kind,
          "oversized",
          `${formatCount(kind.counts.oversized)} ${recordsOf(kind)} too large to collect; raw keeps only a placeholder, and their content stays in the harness's file`,
        ),
      ),
  ];
}

/**
 * A known gap per series of the count `value` of a metric grouped by harness, and by harness
 * version where the answer keeps it.
 */
export function gapLookItems(
  response: MetricResponseOutput,
  {
    value,
    label,
    source,
    detail,
  }: {
    value: string;
    label: string;
    source: string;
    detail: (count: number, harness: string | null) => string;
  },
): LookItem[] {
  const hasVersion = response.dimensions.includes("harness_version");
  return response.series
    .map((series) => ({
      harness: dimensionOf(response, series, "harness"),
      version: hasVersion ? dimensionOf(response, series, "harness_version") : null,
      count: countOf(response, series, value),
    }))
    .filter(({ count }) => count > 0)
    .map(({ harness, version, count }) => ({
      key: `${label}:${JSON.stringify([harness, version])}`,
      severity: "gap",
      label,
      harness,
      source: version === null ? source : `${source} ${version}`,
      detail: detail(count, harness),
      target: RECORDS_TARGET,
      when: RANGE_WIDE,
    }));
}

/** Why some rows of a link kind have no parent to link to, for the kinds that have such rows. */
const UNLINKABLE_REASONS: ReadonlyMap<string, string> = new Map([
  ["attempt_of", "some are abandoned requests, which no call follows"],
  ["span_of", "some are flagged spans, left unlinked on purpose"],
]);

/** A known gap per link kind of `pipeline.unlinked_rows` grouped by kind, with rows unlinked. */
export function unlinkedLookItems(response: MetricResponseOutput): LookItem[] {
  return response.series
    .map((series) => {
      const kind = dimensionOf(response, series, "kind");
      if (kind === null) throw new Error(`cannot read a link kind of metric ${response.metric}`);
      return { kind, count: countOf(response, series, "rows") };
    })
    .filter(({ count }) => count > 0)
    .map(({ kind, count }) => {
      const reason = UNLINKABLE_REASONS.get(kind);
      return {
        key: `Unlinked:${kind}`,
        severity: "gap",
        label: "Unlinked",
        harness: null,
        source: `${kind} links`,
        detail: `${formatCount(count)} rows with no current ${kind} link to a parent row, so the views that follow that link miss them; ${reason === undefined ? "" : `${reason}, and `}rows whose session or turn hasn't settled yet count until it does`,
        target: RECORDS_TARGET,
        when: RANGE_WIDE,
      };
    });
}
