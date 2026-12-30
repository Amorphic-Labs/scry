import { cn } from "cn";
import { useEffect, useId, useRef } from "react";
import type { ReactNode } from "react";
import { getTimeCursor, onTimeCursor, setTimeCursor, timeShare } from "#/lib/time-cursor";
import type { TimeCursor } from "#/lib/time-cursor";
import type { TimeSpan } from "#/lib/time-range";

interface TimeTrackProps {
  /** The window the track spans: `startMs` plus `durationMs`, end excluded. */
  span: TimeSpan;
  className?: string;
  children?: ReactNode;
  /** Whether the track hides the cursor line, for a track that draws its own. */
  hideCursor?: boolean;
  /**
   * Classes for the cursor line, such as one that runs it past a short track to its table row's
   * edges, so stacked rows draw one unbroken line.
   */
  cursorClassName?: string;
}

/**
 * A strip of time over `span`: hovering it moves the page's shared cursor, and it
 * draws the cursor wherever it was set (web/DESIGN.md "Charts").
 */
export function TimeTrack({
  span,
  className,
  children,
  hideCursor,
  cursorClassName,
}: TimeTrackProps) {
  const { startMs, durationMs } = span;
  const source = useId();
  return (
    <div
      data-time-track
      className={cn("relative", className)}
      onPointerMove={(event) => {
        const box = event.currentTarget.getBoundingClientRect();
        if (box.width === 0) return;
        const share = (event.clientX - box.left) / box.width;
        setTimeCursor(startMs + share * durationMs, source);
      }}
      onPointerLeave={() => setTimeCursor(null, source)}
    >
      {children}
      {hideCursor !== true && (
        <CursorLine
          span={span}
          {...(cursorClassName === undefined ? {} : { className: cursorClassName })}
        />
      )}
    </div>
  );
}

interface CursorLineProps {
  /** The window the track spans: `startMs` plus `durationMs`, end excluded. */
  span: TimeSpan;
  className?: string;
}

/**
 * The shared cursor as a hairline across its positioned parent, when it falls in the span. It
 * moves itself once a frame (a `translateX` on whole pixels), so a fast pointer never re-renders
 * React (web/DESIGN.md "Interactions"). It stands on the pointer's exact time.
 */
export function CursorLine({ span, className }: CursorLineProps) {
  const { startMs } = span;
  const endMs = startMs + span.durationMs;
  const ref = useRef<HTMLSpanElement>(null);
  useEffect(() => {
    const parent = ref.current?.parentElement;
    if (parent === null || parent === undefined) return undefined;
    // The track's width, kept by an observer, so neither mounting nor drawing a frame reads layout:
    // the observer's first call, after layout, gives the starting width.
    let width = 0;
    let last: TimeCursor | null = getTimeCursor();
    const draw = (cursor: TimeCursor | null) => {
      last = cursor;
      const line = ref.current;
      if (line === null || width === 0) return;
      if (cursor === null || cursor.timeMs < startMs || cursor.timeMs > endMs) {
        line.style.visibility = "hidden";
        return;
      }
      line.style.transform = `translateX(${Math.round(timeShare(cursor.timeMs, startMs, endMs) * width)}px)`;
      line.style.visibility = "visible";
    };
    const observer = new ResizeObserver(([entry]) => {
      width = entry?.contentRect.width ?? 0;
      draw(last);
    });
    observer.observe(parent);
    const stop = onTimeCursor(draw);
    return () => {
      stop();
      observer.disconnect();
    };
  }, [startMs, endMs]);
  return (
    <span
      ref={ref}
      aria-hidden="true"
      data-cursor-line
      className={cn(
        "pointer-events-none invisible absolute inset-y-0 left-0 z-10 w-px bg-cursor/80",
        className,
      )}
    />
  );
}

interface TimeCursorColumnProps {
  /** The window the track spans: `startMs` plus `durationMs`, end excluded. */
  span: TimeSpan;
}

/**
 * One cursor line through every time track a section stacks, so it runs unbroken across the gaps
 * between them (web/DESIGN.md "Charts"). Place it in the stack's positioned container;
 * it spans the plot column, the shared gutter to the 20px right edge. The tracks inside pass
 * `hideCursor`.
 */
export function TimeCursorColumn({ span }: TimeCursorColumnProps) {
  return (
    <div
      aria-hidden="true"
      className="pointer-events-none absolute inset-y-0 right-5 left-(--spacing-gutter) z-10 max-sm:left-0"
    >
      <CursorLine span={span} />
    </div>
  );
}
