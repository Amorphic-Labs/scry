import type { SessionListItemOutput } from "@scry/api/model";
import { Link } from "@tanstack/react-router";
import { cn } from "cn";
import type { CSSProperties } from "react";
import {
  formatAxisMoment,
  formatClockTime,
  formatMonthDay,
  formatValue,
  formatWeekdayDay,
} from "#/components/charts/format";
import { PanelError } from "#/components/ui/panel-error";
import { Skeleton } from "#/components/ui/skeleton";
import { InlineTip } from "#/components/ui/inline-tip";
import { HARNESSES, harnessName, isHarness } from "#/lib/harness";
import type { Harness } from "#/lib/harness";
import { failedPanel } from "#/lib/refresh-failure";
import {
  DAY_MS,
  bucketPhrase,
  chartBucket,
  nominalSpanMs,
  rangeSearchValue,
  rangeSpan,
} from "#/lib/time-range";
import type { BucketSpan, TimeSpan, TimeWindow } from "#/lib/time-range";
import { browserTimeZone } from "#/lib/time-zone";
import { startBuckets } from "./session-list";
import type { StartBucket } from "./session-list";
import type { ListQuery } from "./session-queries";
import { CardRow, CardTitle } from "#/components/ui/hover-card";

const HARNESS_CLASSES = {
  "claude-code": "bg-claude",
  codex: "bg-codex",
  antigravity: "bg-antigravity",
  "grok-build": "bg-grok-build",
} as const satisfies Record<Harness, string>;

/** The axis names at most this many moments, so its labels never crowd a phone. */
const TICK_COUNT = 4;

interface BarStyle extends CSSProperties {
  "--bar-height": string;
}

interface CoverageStyle extends CSSProperties {
  "--w": string;
}

interface SegmentStyle extends CSSProperties {
  "--segment-count": number;
}

interface TickStyle extends CSSProperties {
  "--tick-left": string;
}

interface SessionStartStripProps {
  /** The read of the range's newest root sessions the filters keep, for the strip alone. */
  starts: ListQuery;
  timeWindow: TimeWindow;
  /** When the window resolves, from the route's loader, which picks the strip's bucket. */
  nowMs: number;
  /** The list under it failed too, so its one error row names and retries both. */
  isListFailed: boolean;
}

/**
 * The calm strip of sessions started over the range, from the newest roots one read returns: one
 * short bar per chart bucket, stacked by harness in the harness colours, over an axis that names a
 * few moments and, where the range reaches now, a "now" marker; the toolbar above names the running
 * count. Hovering a bar names its span and counts, and clicking it narrows the range to that
 * bucket, which the list below then lists. An info tip names the gap when the range holds more
 * sessions than the read returns, and a failure of its read shows with a retry, over the bars a
 * failed refresh keeps.
 */
export function SessionStartStrip({
  starts,
  timeWindow,
  nowMs,
  isListFailed,
}: SessionStartStripProps) {
  const startsPage = starts.data?.data;
  // The list below carries its own reads' failures; this names the strip's alone.
  const failure = starts.status === "error" && !isListFailed ? failedPanel(starts) : null;
  return (
    <div className="shrink-0">
      {failure !== null && <PanelError {...failure} />}
      {startsPage !== undefined ? (
        <div className="px-5 py-(--section-head-gap)">
          <StartBars
            sessions={startsPage.items}
            // The read resolved its range when it ran, at about the time its answer arrived; while
            // a new read is pending, the bars are the last read's, which the loader's `nowMs` stands
            // for, as a never-answered query has no answer time.
            span={rangeSpan(
              timeWindow.range,
              starts.isPlaceholderData ? nowMs : starts.dataUpdatedAt,
            )}
            bucketSpan={chartBucket(timeWindow.range, nowMs)}
            // An absolute range ends in the past, so only the others reach now.
            reachesNow={timeWindow.range.kind !== "absolute"}
            isCapped={startsPage.next_page_token !== null}
          />
        </div>
      ) : (
        failure === null &&
        starts.status === "pending" && (
          <div className="px-5 py-(--section-head-gap)">
            <Skeleton className="h-11.5 w-full" />
          </div>
        )
      )}
    </div>
  );
}

/** One part of a bar: the sessions of one harness in a bucket. */
interface BarSegment {
  readonly key: string;
  readonly count: number;
  readonly className: string;
  /** The sessions' name after their count, such as "Claude Code". */
  readonly name: string;
}

/**
 * One bar per bucket of `span`, each `bucketSpan` wide, its height its sessions against the peak's,
 * over the axis; with `reachesNow`, the "now" marker at the end.
 */
function StartBars({
  sessions,
  span,
  bucketSpan,
  reachesNow,
  isCapped,
}: {
  sessions: readonly SessionListItemOutput[];
  span: TimeSpan;
  bucketSpan: BucketSpan;
  reachesNow: boolean;
  /** The read stopped at its limit, so the bars count only the newest sessions. */
  isCapped: boolean;
}) {
  const bucketMs = nominalSpanMs(bucketSpan);
  const spanEndMs = span.startMs + span.durationMs;
  const buckets = startBuckets(sessions, span, bucketMs);
  const bars = buckets.map((bucket) => ({ bucket, segments: bucketSegments(bucket) }));
  const peak = Math.max(1, ...bars.map(({ segments }) => segmentTotal(segments)));
  // When the read is capped, the range before the oldest start read is shaded as not read.
  const notReadEndMs =
    isCapped && sessions.length > 0
      ? Math.min(...sessions.map((item) => Date.parse(item.session.start)))
      : null;
  const coverageStyle: CoverageStyle = {
    "--w": `${String(
      Math.min(1, Math.max(0, ((notReadEndMs ?? span.startMs) - span.startMs) / span.durationMs)) *
        100,
    )}%`,
  };
  return (
    <figure aria-label={`Sessions started ${bucketPhrase(bucketSpan)}`}>
      {/* 4px of headroom over the tallest bar. */}
      <div className="relative flex h-7 items-end gap-px pt-1">
        {bars.map(({ bucket, segments }) => {
          // The last bucket ends where the span does.
          const endMs = Math.min(bucket.startMs + bucketMs, spanEndMs);
          const when = barSpanText(bucket.startMs, endMs, {
            unit: bucketSpan.unit,
            rangeMs: span.durationMs,
          });
          // An empty bar inside the shade holds sessions nobody read, not none.
          const label = `${when}: ${
            notReadEndMs !== null && endMs <= notReadEndMs
              ? `not read, older than the ${formatValue(sessions.length, "count")} newest sessions`
              : countsText(segments, bucket.failedCount)
          }`;
          return (
            <Bar
              key={bucket.startMs}
              label={label}
              when={when}
              failedCount={bucket.failedCount}
              segments={segments}
              heightShare={segmentTotal(segments) / peak}
              range={rangeSearchValue({
                kind: "absolute",
                startMs: bucket.startMs,
                durationMs: endMs - bucket.startMs,
              })}
            />
          );
        })}
        {reachesNow && (
          <span aria-hidden="true" className="absolute inset-y-0 -right-px w-px bg-primary/60" />
        )}
        {/* As Home's sessions chart: the range before the oldest start read, shaded as not read;
            the warning sits in the section's title row. */}
        {notReadEndMs !== null && (
          <span
            aria-hidden="true"
            className="pointer-events-none absolute inset-y-0 left-0 z-1 w-(--w) coverage-shade"
            style={coverageStyle}
          />
        )}
      </div>
      <Axis
        ticksMs={tickStartsMs(buckets, { byDay: span.durationMs > DAY_MS })}
        span={span}
        reachesNow={reachesNow}
      />
    </figure>
  );
}

/**
 * One bucket's bar: a link that narrows the range to the bucket, named by `label` and showing it on
 * hover; a bucket with no sessions is a faint baseline with only a name.
 */
function Bar({
  label,
  when,
  failedCount,
  segments,
  heightShare,
  range,
}: {
  label: string;
  /** The bucket's span, the hover card's title. */
  when: string;
  failedCount: number;
  segments: readonly BarSegment[];
  heightShare: number;
  /** The range search value of the bucket's span. */
  range: string;
}) {
  if (segments.length === 0) {
    return (
      // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- a bar drawn in divs has no source for an <img>; role=img makes it one picture with a name
      <div role="img" aria-label={label} className="flex h-full min-w-0 flex-1 items-end">
        <div className="h-px w-full bg-line" />
      </div>
    );
  }
  const barStyle: BarStyle = { "--bar-height": `${Math.max(heightShare * 100, 12)}%` };
  return (
    <InlineTip
      tip={
        <>
          <CardTitle>{when}</CardTitle>
          {segments.map((segment) => (
            <CardRow
              key={segment.key}
              name={segment.name}
              swatch={<i aria-hidden="true" className={cn("size-2 shrink-0", segment.className)} />}
            >
              {formatValue(segment.count, "count")}
            </CardRow>
          ))}
          {failedCount > 0 && (
            <CardRow name="Failed">
              <span className="text-critical">{formatValue(failedCount, "count")}</span>
            </CardRow>
          )}
        </>
      }
    >
      <Link
        // Sweeping the chart shouldn't start a sessions query for every bucket crossed.
        preload={false}
        from="/sessions/"
        to="/sessions"
        search={(previous) => ({ ...previous, range })}
        aria-label={label}
        className="group flex h-full min-w-0 flex-1 items-end justify-center focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
      >
        <div
          className="flex h-(--bar-height) w-14/25 flex-col-reverse gap-px overflow-hidden opacity-80 group-hover:opacity-100 group-focus-visible:opacity-100"
          style={barStyle}
        >
          {segments.map((segment) => (
            <Segment key={segment.key} count={segment.count} className={segment.className} />
          ))}
        </div>
      </Link>
    </InlineTip>
  );
}

/** One part of a bar, its share of the bar's height its `count` among the bar's parts. */
function Segment({ count, className }: { count: number; className: string }) {
  const segmentStyle: SegmentStyle = { "--segment-count": count };
  return <div className={cn("grow-(--segment-count)", className)} style={segmentStyle} />;
}

/**
 * The axis under the bars: a few bucket starts at their place, as clock times for a range of a day
 * or less and as days past that; at the end, "now" with `reachesNow`.
 */
function Axis({
  ticksMs,
  span,
  reachesNow,
}: {
  ticksMs: readonly number[];
  span: TimeSpan;
  reachesNow: boolean;
}) {
  const timeZone = browserTimeZone();
  return (
    <div className="relative mt-0.5 h-4 text-3xs leading-4 text-muted-foreground tabular-nums">
      <div aria-hidden="true">
        {ticksMs.map((timeMs, index) => {
          const style: TickStyle = {
            "--tick-left": `${((timeMs - span.startMs) / span.durationMs) * 100}%`,
          };
          return (
            <span
              key={timeMs}
              // Every other tick leaves a phone, which has room for two beside "now".
              className={cn("absolute left-(--tick-left)", index % 2 === 1 && "max-sm:hidden")}
              style={style}
            >
              {tickLabel(timeMs, span.durationMs, timeZone)}
            </span>
          );
        })}
      </div>
      <span className="absolute right-0 flex items-center gap-1">
        {reachesNow && <span aria-hidden="true">now</span>}
      </span>
    </div>
  );
}

/** A tick's name as the shared axes give one: a clock time, a weekday and day, or a month and day. */
function tickLabel(timeMs: number, spanMs: number, timeZone: string): string {
  if (spanMs <= DAY_MS) return formatClockTime(timeMs);
  return spanMs <= 14 * DAY_MS
    ? formatWeekdayDay(timeMs, timeZone)
    : formatMonthDay(timeMs, timeZone);
}

/**
 * The bucket starts the axis names: at most `TICK_COUNT`, evenly spaced from the first, and none in
 * the last fifth of the span, where "now" sits; labelled `byDay`, a start on the same day as the
 * one before it drops, so no day is named twice.
 */
export function tickStartsMs(
  buckets: readonly StartBucket[],
  { byDay }: { byDay: boolean },
): number[] {
  const step = Math.max(1, Math.ceil(buckets.length / TICK_COUNT));
  const lastIndex = Math.floor(buckets.length * 0.8);
  const starts = buckets
    .map((bucket) => bucket.startMs)
    .filter((_, index) => index % step === 0 && index < lastIndex);
  if (!byDay) return starts;
  return starts.filter((startMs, index) => {
    const previousMs = starts[index - 1];
    return (
      previousMs === undefined ||
      new Date(previousMs).toDateString() !== new Date(startMs).toDateString()
    );
  });
}

/** A bucket's parts from the bottom of its bar up: the harnesses scry knows in order, then any other. */
function bucketSegments(bucket: StartBucket): BarSegment[] {
  return [
    ...HARNESSES.map((harness) => ({
      key: harness,
      count: bucket.harnessCounts.get(harness) ?? 0,
      className: HARNESS_CLASSES[harness],
      name: harnessName(harness),
    })),
    // A harness scry doesn't know stays grey, as a chart's unknown series does.
    ...[...bucket.harnessCounts]
      .filter(([harness]) => !isHarness(harness))
      .map(([harness, count]) => ({
        key: harness,
        count,
        className: "bg-fg-3",
        name: harnessName(harness),
      })),
  ].filter((segment) => segment.count > 0);
}

function segmentTotal(segments: readonly BarSegment[]): number {
  return segments.reduce((sum, segment) => sum + segment.count, 0);
}

/** A bar's counts, "2 Claude Code, 1 Codex, 1 failed", or "no sessions". */
function countsText(segments: readonly BarSegment[], failedCount: number): string {
  if (segments.length === 0) return "no sessions";
  const parts = segments.map(({ count, name }) => `${formatValue(count, "count")} ${name}`);
  return [
    ...parts,
    ...(failedCount > 0 ? [`${formatValue(failedCount, "count")} failed`] : []),
  ].join(", ");
}

/**
 * A bar's span from `startMs` to `endMs`, its moments named as a chart's axis over `rangeMs` names
 * them: "29 Thu, 08:00–12:00" for a bar under a day, and both ends' days, "Oct 3, 14:23–Oct 4,
 * 14:23", for a day or week bar, whose buckets start at the range's start rather than midnight.
 */
function barSpanText(
  startMs: number,
  endMs: number,
  { unit, rangeMs }: { unit: BucketSpan["unit"]; rangeMs: number },
): string {
  switch (unit) {
    case "minute":
    case "hour":
      return `${formatAxisMoment(startMs, rangeMs)}–${formatClockTime(endMs)}`;
    case "day":
    case "week":
      return `${formatAxisMoment(startMs, rangeMs)}–${formatAxisMoment(endMs, rangeMs)}`;
    default: {
      const unknown: never = unit;
      throw new Error(`cannot name a bucket of unit ${String(unknown)}`);
    }
  }
}
