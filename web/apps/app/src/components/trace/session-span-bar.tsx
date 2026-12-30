import { cn } from "cn";
import { timeShare } from "#/lib/time-cursor";
import { TimeTrack } from "./time-track";
import type { SpanStyle } from "#/lib/css-var-style";

interface SessionSpanBarProps {
  /** The track's span: the range or tree it sits in. */
  startMs: number;
  endMs: number;
  /** The session's own span on it. */
  fromMs: number;
  toMs: number;
  isRunning?: boolean;
  isFailed?: boolean;
  className?: string;
}

/**
 * One session's span as a bar on a small track of a wider span, for a table's Span column: the
 * shared cursor crosses it, so a row lines up with every other timeline on the page.
 */
export function SessionSpanBar({
  startMs,
  endMs,
  fromMs,
  toMs,
  isRunning = false,
  isFailed = false,
  className,
}: SessionSpanBarProps) {
  const left = timeShare(fromMs, startMs, endMs);
  const right = timeShare(toMs, startMs, endMs);
  const style: SpanStyle = {
    "--x": `${String(left * 100)}%`,
    "--w": `${String((right - left) * 100)}%`,
  };
  return (
    <TimeTrack
      span={{ startMs, durationMs: endMs - startMs }}
      className={cn("h-4 w-full", className)}
    >
      <span aria-hidden="true" className="absolute inset-x-0 top-1/2 h-px bg-line" />
      <span
        aria-hidden="true"
        className={cn(
          "absolute top-1/2 left-(--x) h-2 w-(--w) min-w-0.75 -translate-y-1/2",
          isFailed ? "bg-critical" : "bg-span-llm",
          isRunning && "rounded-r-none bg-running",
        )}
        style={style}
      />
    </TimeTrack>
  );
}
