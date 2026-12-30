import type { SessionSummaryOutput } from "@scry/api/model";
import { NO_VALUE, formatDuration } from "#/components/charts/format";
import { DAY_MS, HOUR_MS, MINUTE_MS } from "#/lib/time-range";
import { TruncatedText } from "#/components/ui/truncated-text";

const dayTimeFormat = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});
const yearDayTimeFormat = new Intl.DateTimeFormat(undefined, {
  year: "numeric",
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});
const timeFormat = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});
const dayFormat = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });
const yearDayFormat = new Intl.DateTimeFormat(undefined, {
  year: "numeric",
  month: "short",
  day: "numeric",
});

type SessionTimes = Pick<SessionSummaryOutput, "start" | "end" | "last_activity_at">;

/** Where a session stands at the time the page read it. */
interface SpanContext {
  /** Whether the session still runs, so its span is open. */
  readonly isRunning: boolean;
  /** When the page read the session, which decides whether a moment names its year. */
  readonly nowMs: number;
}

function isSameYear(timeMs: number, nowMs: number): boolean {
  return new Date(timeMs).getFullYear() === new Date(nowMs).getFullYear();
}

/**
 * A moment's day and time in the reader's zone, "Nov 3, 5:20 PM", with its year when that isn't
 * `nowMs`'s year.
 */
export function momentText(timeMs: number, nowMs: number): string {
  return isSameYear(timeMs, nowMs)
    ? dayTimeFormat.format(timeMs)
    : yearDayTimeFormat.format(timeMs);
}

/**
 * How long before `nowMs` a session started, as the list's narrow column writes it: "just now",
 * "12 min ago" and "5 h ago" within a day, then its day, "Nov 3", with its year when that isn't
 * `nowMs`'s year. A start stamped ahead of `nowMs` reads "just now".
 */
export function startedText(startMs: number, nowMs: number): string {
  const ageMs = nowMs - startMs;
  if (ageMs < MINUTE_MS) return "just now";
  if (ageMs < HOUR_MS) return `${Math.floor(ageMs / MINUTE_MS)} min ago`;
  if (ageMs < DAY_MS) return `${Math.floor(ageMs / HOUR_MS)} h ago`;
  return isSameYear(startMs, nowMs) ? dayFormat.format(startMs) : yearDayFormat.format(startMs);
}

/**
 * A session's end as its time span writes it: its time alone on the start's day ("1:20 AM"), else
 * as `momentText` writes it; "now" while it runs with no end. A stopped session with no end reads
 * as done, so it names its last activity, "last active 1:20 AM", or a dash when none is recorded.
 */
export function spanEndText(session: SessionTimes, { isRunning, nowMs }: SpanContext): string {
  const startMs = Date.parse(session.start);
  const onSpan = (timeMs: number) =>
    new Date(startMs).toDateString() === new Date(timeMs).toDateString()
      ? timeFormat.format(timeMs)
      : momentText(timeMs, nowMs);
  if (session.end !== null) return onSpan(Date.parse(session.end));
  if (isRunning) return "now";
  return session.last_activity_at === null
    ? NO_VALUE
    : `last active ${onSpan(Date.parse(session.last_activity_at))}`;
}

/**
 * A session's own duration, child sessions aside: from its start to its end or, when activity
 * follows the end or no end is recorded, to its last activity; "so far" while it runs. A start
 * alone gives no duration, even when the last activity repeats that timestamp.
 */
export function spanDurationText(
  session: SessionTimes,
  { isRunning }: Pick<SpanContext, "isRunning">,
): string {
  const moments = [session.start, session.end, session.last_activity_at].flatMap((moment) =>
    moment === null ? [] : [Date.parse(moment)],
  );
  const elapsed = Math.max(...moments) - Date.parse(session.start);
  if (!isRunning && session.end === null && elapsed === 0) return NO_VALUE;
  const duration = formatDuration(elapsed);
  return isRunning ? `${duration} so far` : duration;
}

interface TreeDurationOptions {
  readonly end: SessionSummaryOutput["end"];
  /** The displayed status, which can change after the server reports the session as running. */
  readonly isRunning: boolean;
  readonly format?: (ms: number) => string;
}

/** The tree duration, or a dash for a stopped tree with only a start and no end. */
export function treeDurationText(
  durationMs: number,
  { end, isRunning, format = formatDuration }: TreeDurationOptions,
): string {
  if (durationMs === 0 && end === null && !isRunning) return NO_VALUE;
  return format(durationMs);
}

interface MomentProps {
  /** The moment as the API sends it, an ISO 8601 string, which shows whole on hover. */
  iso: string;
  /** The moment as the page writes it. */
  children: string;
}

/** A moment in the page's words, marked up as a `<time>` that holds its whole ISO value. */
export function Moment({ iso, children }: MomentProps) {
  return (
    <TruncatedText tip={iso} render={<time dateTime={iso} />} className="inline">
      {children}
    </TruncatedText>
  );
}
