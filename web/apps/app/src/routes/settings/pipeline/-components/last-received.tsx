import { NO_VALUE } from "#/components/charts/format";

/** The units a short age counts in, largest first, with their length in ms. */
const SHORT_AGE_UNITS = [
  ["d", 86_400_000],
  ["h", 3_600_000],
  ["min", 60_000],
] as const;

/**
 * How long ago, from elapsed milliseconds, in the short form a table column reads: "2 s ago",
 * "4 min ago", "1 h ago"; a newest row stamped ahead of this clock reads "0 s ago".
 */
function shortAge(ms: number): string {
  const [unit, unitMs] = SHORT_AGE_UNITS.find((row) => ms >= row[1]) ?? (["s", 1000] as const);
  return `${Math.floor(Math.max(0, ms) / unitMs)} ${unit} ago`;
}

interface LastReceivedProps {
  /** When a stream's newest row was written, in epoch ms; null for none. */
  newestMs: number | null;
  /** The instant the age is measured at, in epoch ms. */
  nowMs: number;
}

/** How long ago a newest row was, measured at `nowMs`; a dash for none. */
export function LastReceived({ newestMs, nowMs }: LastReceivedProps) {
  return newestMs === null ? (
    <span className="text-muted-foreground">{NO_VALUE}</span>
  ) : (
    <time dateTime={new Date(newestMs).toISOString()}>{shortAge(nowMs - newestMs)}</time>
  );
}
