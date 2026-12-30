import type { PipelineLagOutput, StreamRoleOutput } from "@scry/api/model";
import type { UseQueryResult } from "@tanstack/react-query";
import { formatCount, formatSentenceDuration } from "#/components/charts/format";
import { sumOf } from "#/components/charts/series";
import { harnessName, isHarness } from "#/lib/harness";
import type { Harness } from "#/lib/harness";
import { MINUTE_MS } from "#/lib/time-range";
import { byHarness } from "./outcome-history";
import type { OutcomeHistories } from "./outcome-history";
import type { TabSummary } from "./pipeline-tab-bar";
import { SOURCES_RANGE_DAYS } from "./pipeline-queries";
import { isLost } from "./record-accounting";
import type { LookItem, LostOutcome } from "./record-accounting";

/** The Sources tab's range in words, such as "last 7 days". */
export const SOURCES_RANGE = `last ${SOURCES_RANGE_DAYS} days`;

/**
 * How far a stream's newest raw row may trail its harness's newest session log row before the
 * stream reads as not received in a while.
 */
const QUIET_AFTER_MS = 15 * MINUTE_MS;

/**
 * What a stream's check found over the read's range: records it lost from core, unmapped,
 * malformed or oversized; no row in a while, while its harness's session log had some, `behindMs`
 * after its own newest; no records yet; or working.
 */
export type StreamCheck =
  | LosingCheck
  | { readonly status: "quiet"; readonly behindMs: number }
  | { readonly status: "listening" }
  | { readonly status: "working" };

/** A stream's check that found records lost from core, with their count per outcome. */
interface LosingCheck extends Readonly<Record<LostOutcome, number>> {
  readonly status: "losing";
}

/** One stream a harness or connector sends, with its check, as a row of the Sources tab. */
export interface StreamRow {
  /** Its stream; null for records that name none. */
  readonly stream: string | null;
  readonly check: StreamCheck;
  /** When its newest raw row was written, in epoch milliseconds; null when the lag names none. */
  readonly newestMs: number | null;
  /** Its records over the range, whatever their outcome. */
  readonly records: number;
  /**
   * Its records on each calendar day the range touches in the read's zone, oldest first: 8 days
   * for a 7-day range that doesn't start at midnight, the first and last of them partial.
   */
  readonly dailyRecords: readonly number[];
  /** Counts in the original served time buckets, retaining activity detail for inline graphs. */
  readonly bucketRecords: readonly number[];
  /** The newest harness version with records, by its numbers; null with none. */
  readonly version: string | null;
}

/** A harness's streams, or with a null harness the connectors'. */
export interface StreamGroup {
  readonly harness: Harness | null;
  readonly streams: readonly StreamRow[];
}

/** A check in words, as its row and its light name it. */
export function checkLabel(check: StreamCheck): string {
  switch (check.status) {
    case "losing":
      return `${formatCount(check.unmapped)} unmapped, ${formatCount(check.malformed)} malformed${check.oversized > 0 ? `, ${formatCount(check.oversized)} oversized` : ""}`;
    case "quiet":
      return "Not received in a while";
    case "listening":
      return "Listening";
    case "working":
      return "Working";
    default: {
      const unknown: never = check;
      throw new Error(`cannot word stream check ${JSON.stringify(unknown)}`);
    }
  }
}

/** What a check found, in a sentence, for the stream of `harness` (null for a connector's). */
export function checkDetail(check: StreamCheck, harness: Harness | null): string {
  switch (check.status) {
    case "losing":
      return `Records arrived in the ${SOURCES_RANGE} that no rule maps, that don't parse or that were too large to collect, so their facts are lost from core; raw keeps the unmapped and malformed ones, and the unmapped ones map on replay once scry reads them`;
    case "quiet":
      return `Its newest record trails ${harness === null ? "its harness's" : `${harnessName(harness)}'s`} session log by ${formatSentenceDuration(check.behindMs)}`;
    case "listening":
      return `No record in the ${SOURCES_RANGE}; it reads Working once one arrives`;
    case "working":
      return `Records arrived in the ${SOURCES_RANGE}, and none was lost from core`;
    default: {
      const unknown: never = check;
      throw new Error(`cannot word stream check ${JSON.stringify(unknown)}`);
    }
  }
}

/** Whether a check needs a look: its stream loses records or hasn't been received in a while. */
export function isProblem(check: StreamCheck): boolean {
  return check.status === "losing" || check.status === "quiet";
}

/** A version's dot-separated numbers, and what follows its first `-`, or null without one. */
function versionParts(version: string): { numbers: number[]; prerelease: string | null } {
  const dash = version.indexOf("-");
  const core = dash === -1 ? version : version.slice(0, dash);
  return {
    numbers: core.split(".").map((part) => Number.parseInt(part, 10) || 0),
    prerelease: dash === -1 ? null : version.slice(dash + 1),
  };
}

/**
 * The newer of two harness versions as semver ranks them: by their numbers, so 2.1.318 is newer
 * than 2.1.99, then a release above its prereleases, so 0.166.0 is newer than 0.166.0-alpha.1.
 */
export function newerVersion(a: string | null, b: string | null): string | null {
  if (a === null) return b;
  if (b === null) return a;
  const partsA = versionParts(a);
  const partsB = versionParts(b);
  const length = Math.max(partsA.numbers.length, partsB.numbers.length);
  for (let index = 0; index < length; index += 1) {
    const difference = (partsA.numbers[index] ?? 0) - (partsB.numbers[index] ?? 0);
    if (difference !== 0) return difference > 0 ? a : b;
  }
  if (partsA.prerelease === null) return a;
  if (partsB.prerelease === null) return b;
  return partsA.prerelease.localeCompare(partsB.prerelease, undefined, { numeric: true }) >= 0
    ? a
    : b;
}

/**
 * Who sends `stream` by its id's owner prefix, such as `codex` for `codex.rollout`; null for
 * records that name no stream.
 */
export function streamOwner(stream: string | null): string | null {
  return stream?.split(".")[0] ?? null;
}

/** The harness that owns `stream` by its id's owner prefix, or null for a connector. */
function ownerHarness(stream: string | null): Harness | null {
  const owner = streamOwner(stream);
  return owner !== null && isHarness(owner) ? owner : null;
}

/**
 * Whether a stream of each role is judged against its harness's session log: a custom source
 * captures on its own schedule, so its stream never is.
 */
const IS_JUDGED = {
  session_log: true,
  otel: true,
  hooks: true,
  custom: false,
} as const satisfies Record<StreamRoleOutput, boolean>;

/** Each bucket's calendar day in `timeZone`, counted from 0 at the first bucket's. */
function dayIndexes(times: readonly number[], timeZone: string): number[] {
  const dateOf = new Intl.DateTimeFormat("en-CA", { timeZone, dateStyle: "short" });
  const days: number[] = [];
  let previousDate: string | null = null;
  for (const timeMs of times) {
    const date = dateOf.format(timeMs);
    days.push((days.at(-1) ?? -1) + (date === previousDate ? 0 : 1));
    previousDate = date;
  }
  return days;
}

/** One stream's records over the range, as its check and row read them. */
interface StreamTally extends Record<LostOutcome, number> {
  harness: Harness | null;
  records: number;
  dailyRecords: number[];
  bucketRecords: number[];
  version: string | null;
}

/** A stream's check from its records and how far its newest row trails `logNewestMs`. */
function checkOf(
  { unmapped, malformed, oversized, records }: StreamTally,
  newestMs: number | null,
  logNewestMs: number | null,
): StreamCheck {
  if (unmapped + malformed + oversized > 0) {
    return { status: "losing", unmapped, malformed, oversized };
  }
  if (newestMs !== null && logNewestMs !== null && logNewestMs - newestMs > QUIET_AFTER_MS) {
    return { status: "quiet", behindMs: logNewestMs - newestMs };
  }
  return records === 0 ? { status: "listening" } : { status: "working" };
}

/** Orders streams by id, records that name none last. */
function byStream(a: string | null, b: string | null): number {
  if (a === null || b === null) return Number(a === null) - Number(b === null);
  return a.localeCompare(b);
}

/**
 * Every stream the records or the lag's `freshness` names, under its harness in the page's order
 * and the connectors' last, each with its check. A stream takes its records' harness, or with none
 * its id's owner. Only the streams whose role in the lag is session_log, otel or hooks are judged,
 * against the newest row of their harness's session log, and only while every raw table read: only
 * the session log shows the harness's sessions working, each connector reads its own store at its
 * own pace, a custom source such as a quota poll captures on its own, a stream with no role may
 * come from a source since turned off, and a table whose read failed leaves its streams' rows
 * behind.
 */
export function streamGroups(
  { times, bucket, histories }: OutcomeHistories,
  { freshness, freshness_errors: freshnessErrors }: PipelineLagOutput,
): StreamGroup[] {
  // Each stream's records by outcome, day and version.
  const days = dayIndexes(times, bucket.time_zone);
  const dayCount = (days.at(-1) ?? -1) + 1;
  const emptyTally = (harness: Harness | null): StreamTally => ({
    harness,
    unmapped: 0,
    malformed: 0,
    oversized: 0,
    records: 0,
    dailyRecords: Array.from({ length: dayCount }, () => 0),
    bucketRecords: Array.from({ length: times.length }, () => 0),
    version: null,
  });
  const tallies = new Map<string | null, StreamTally>();
  for (const history of histories) {
    const tally = tallies.get(history.stream) ?? emptyTally(history.harness);
    const count = sumOf(history.records);
    tally.records += count;
    if (isLost(history.outcome)) tally[history.outcome] += count;
    for (const [index, records] of history.records.entries()) {
      tally.bucketRecords[index] = (tally.bucketRecords[index] ?? 0) + records;
      const day = days[index] ?? 0;
      tally.dailyRecords[day] = (tally.dailyRecords[day] ?? 0) + records;
    }
    if (count > 0) tally.version = newerVersion(tally.version, history.harnessVersion);
    tallies.set(history.stream, tally);
  }

  // Every stream named, under its harness.
  const newest = new Map<string | null, number>(
    freshness.map(({ stream, newest: newestRow }) => [stream, Date.parse(newestRow)]),
  );
  const streamsByHarness = new Map<Harness | null, Array<string | null>>();
  for (const stream of new Set([...tallies.keys(), ...newest.keys()])) {
    const harness = tallies.get(stream)?.harness ?? ownerHarness(stream);
    streamsByHarness.set(harness, [...(streamsByHarness.get(harness) ?? []), stream]);
  }
  const groupHarnesses = [...streamsByHarness.keys()];
  groupHarnesses.sort(byHarness);
  const roles = new Map<string | null, StreamRoleOutput>(
    freshness.flatMap(({ stream, role }) => (role === null ? [] : [[stream, role] as const])),
  );

  // The lag doesn't say which streams a failed table holds, so any stream's row may be behind.
  const isFreshnessWhole = freshnessErrors.length === 0;
  return groupHarnesses.map((harness) => {
    const streams = [...(streamsByHarness.get(harness) ?? [])];
    streams.sort(byStream);
    // Not the OTel stream, which a Codex process that starts without a session still writes to,
    // nor the hooks, which a session that keeps no log still runs, and whose SessionEnd can come
    // long after the session's last turn.
    const logTimes = streams
      .filter((stream) => roles.get(stream) === "session_log")
      .flatMap((stream) => newest.get(stream) ?? []);
    const logNewestMs =
      harness === null || logTimes.length === 0 || !isFreshnessWhole ? null : Math.max(...logTimes);
    return {
      harness,
      streams: streams.map((stream) => {
        const tally = tallies.get(stream) ?? emptyTally(harness);
        const newestMs = newest.get(stream) ?? null;
        const role = roles.get(stream);
        const isJudged = role !== undefined && IS_JUDGED[role];
        return {
          stream,
          check: checkOf(tally, newestMs, isJudged ? logNewestMs : null),
          newestMs,
          records: tally.records,
          dailyRecords: tally.dailyRecords,
          bucketRecords: tally.bucketRecords,
          version: tally.version,
        };
      }),
    };
  });
}

/**
 * The Sources tab's state in the bar: the streams with a problem of all streams, a warning when
 * any has one, once `groups` load; unknown when a read failed first or no stream exists.
 */
export function sourcesSummary(
  groups: readonly StreamGroup[] | null,
  queries: ReadonlyArray<Pick<UseQueryResult, "status">>,
): TabSummary {
  if (groups === null) {
    return queries.some((query) => query.status === "error")
      ? { status: "unknown" }
      : { status: "pending" };
  }
  const streams = groups.flatMap((group) => group.streams);
  if (streams.length === 0) return { status: "unknown" };
  const problemCount = streams.filter((row) => isProblem(row.check)).length;
  return {
    status: "known",
    level: problemCount > 0 ? "warning" : "healthy",
    figure: `${formatCount(problemCount)} of ${formatCount(streams.length)} sources`,
  };
}

/** A look item for each stream whose check found it not received in a while, opening its panel. */
export function quietLookItems(groups: readonly StreamGroup[]): LookItem[] {
  return groups.flatMap(({ harness, streams }) =>
    streams.flatMap(({ stream, check, newestMs }) =>
      check.status === "quiet" && stream !== null && newestMs !== null
        ? [
            {
              key: `quiet:${stream}`,
              severity: "gap",
              label: checkLabel(check),
              harness,
              source: stream,
              detail: checkDetail(check, harness),
              target: { opens: "source", stream },
              when: { occurrence: "last", ms: newestMs },
            } satisfies LookItem,
          ]
        : [],
    ),
  );
}
