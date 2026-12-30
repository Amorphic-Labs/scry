import { useNavigate } from "@tanstack/react-router";
import { cn } from "cn";
import { useEffect, useId, useRef, useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import { formatAxisMoment, formatAxisTime } from "#/components/charts/format";
import { timeTickValues } from "#/components/charts/options";
import { getTimeCursor, onTimeCursor, setTimeCursor, timeShare } from "#/lib/time-cursor";
import type { TimeCursor } from "#/lib/time-cursor";
import { rangeLabel, rangeSearchValue, rangeSpan, useTimeWindow } from "#/lib/time-range";
import type { TimeSpan } from "#/lib/time-range";
import { browserTimeZone } from "#/lib/time-zone";

interface TimeRulerProps {
  /** The window the ruler spans: `startMs` plus `durationMs`, end excluded. */
  span: TimeSpan;
  /** The gutter's text on the left, such as the range's name. */
  label?: ReactNode;
  /** Called with the span a drag across the ruler selected; omitted, the ruler doesn't brush. */
  onBrush?: (startMs: number, endMs: number) => void;
  /** Formats the cursor's flag; defaults to the day and clock time. */
  formatCursor?: (timeMs: number) => string;
  /** Sticks under the top bar as the page scrolls. */
  sticky?: boolean;
  className?: string | undefined;
}

/** A tick or the brush's place on the track, which its `left-(--x)` and `w-(--w)` classes read; a tick has no width. */
interface PlaceStyle extends CSSProperties {
  "--x": string;
  "--w"?: string;
}

// The fewest pixels a drag must cover before it reads as a brush rather than a click.
const BRUSH_MIN_PX = 6;
// The least room between two tick labels.
const LABEL_GAP_PX = 8;

/**
 * The page's ruler (web/DESIGN.md "Charts"): ticks over the timeline column, the shared
 * cursor's moment in a flag, and a drag that selects a span to zoom into. Every timeline below it
 * keeps the same gutter, so their spans line up under its ticks.
 */
export function TimeRuler({
  span,
  label,
  onBrush,
  formatCursor,
  sticky = true,
  className,
}: TimeRulerProps) {
  const source = useId();
  const trackRef = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  const [brush, setBrush] = useState<{ from: number; to: number } | null>(null);
  const lineRef = useRef<HTMLSpanElement>(null);
  const flagRef = useRef<HTMLSpanElement>(null);
  const { startMs, durationMs: spanMs } = span;
  const endMs = startMs + spanMs;

  // The cursor's line and flag move themselves once a frame, never through a render; a tick label
  // the flag would cover hides while it shows (web/DESIGN.md "Interactions").
  useEffect(() => {
    const format = formatCursor ?? ((time: number) => formatAxisMoment(time, spanMs));
    const track = trackRef.current;
    const flag = flagRef.current;
    if (track === null || flag === null) return undefined;
    // Observe the flag too. Its clock usually changes without changing width, so a sweep never
    // forces layout to read a width just after rewriting the clock.
    let flagWidth = 0;
    const trackWidth = track.clientWidth;
    let labels: Array<{ element: HTMLElement; left: number; right: number }> = [];
    const measure = () => {
      const origin = track.getBoundingClientRect().left;
      const elements = [...track.querySelectorAll<HTMLElement>("[data-tick-label]")];
      for (const element of elements) element.hidden = false;
      const measured = elements.map((element) => {
        const box = element.getBoundingClientRect();
        return { element, left: box.left - origin, right: box.right - origin };
      });
      // A label closer than the gap to the one kept before it, such as the last tick's written to its
      // left, hides; its tick line stays.
      labels = [];
      for (const entry of measured) {
        const previous = labels.at(-1);
        entry.element.hidden = previous !== undefined && entry.left < previous.right + LABEL_GAP_PX;
        if (!entry.element.hidden) labels.push(entry);
      }
    };
    let last: TimeCursor | null = getTimeCursor();
    const draw = (cursor: TimeCursor | null) => {
      last = cursor;
      const line = lineRef.current;
      if (line === null) return;
      if (cursor === null || cursor.timeMs < startMs || cursor.timeMs > endMs || trackWidth === 0) {
        line.style.visibility = "hidden";
        for (const { element } of labels) element.style.visibility = "";
        return;
      }
      const share = timeShare(cursor.timeMs, startMs, endMs);
      const x = Math.round(share * trackWidth);
      line.style.transform = `translateX(${x}px)`;
      line.style.visibility = "visible";
      const text = format(cursor.timeMs);
      if (text !== flag.textContent) flag.textContent = text;
      const isLeft = share > 0.8;
      flag.style.left = isLeft ? "auto" : "0";
      flag.style.right = isLeft ? "0" : "auto";
      const from = isLeft ? x + 1 - flagWidth : x;
      for (const { element, left, right } of labels) {
        element.style.visibility = left < from + flagWidth + 4 && right > from - 4 ? "hidden" : "";
      }
    };
    const observer = new ResizeObserver(() => {
      setWidth(track.clientWidth);
      flagWidth = flag.offsetWidth;
      draw(last);
    });
    observer.observe(track);
    observer.observe(flag);
    if (width > 0) measure();
    draw(last);
    const stop = onTimeCursor(draw);
    return () => {
      stop();
      observer.disconnect();
    };
  }, [startMs, endMs, spanMs, formatCursor, width]);

  const ticks = width > 0 && spanMs > 0 ? timeTickValues(startMs, endMs, width) : [];
  const brushStyle: PlaceStyle =
    brush === null
      ? { "--x": "0%", "--w": "0%" }
      : {
          "--x": `${String(timeShare(Math.min(brush.from, brush.to), startMs, endMs) * 100)}%`,
          "--w": `${String((Math.abs(brush.to - brush.from) / spanMs) * 100)}%`,
        };
  const timeAt = (clientX: number): number => {
    const box = trackRef.current?.getBoundingClientRect();
    if (box === undefined || box.width === 0) return startMs;
    const share = Math.min(1, Math.max(0, (clientX - box.left) / box.width));
    return startMs + share * spanMs;
  };
  return (
    <div
      className={cn(
        "grid h-8 grid-cols-gutter bg-card pr-5 text-2xs text-muted-foreground shadow-title-rule-bottom select-none",
        sticky && "sticky top-top-bar z-20",
        className,
      )}
    >
      {/* On the tick labels' line, as the cursor's flag is, so the row reads as one line of text. */}
      <div className="flex min-w-0 items-end truncate pr-3 pb-1 pl-5 max-sm:hidden">{label}</div>
      <div
        ref={trackRef}
        role="presentation"
        data-time-track
        className={cn(
          "relative h-full max-sm:col-span-full",
          onBrush !== undefined && "cursor-crosshair touch-none",
        )}
        onPointerMove={(event) => {
          const time = timeAt(event.clientX);
          setTimeCursor(time, source);
          if (brush !== null) setBrush({ ...brush, to: time });
        }}
        onPointerLeave={() => setTimeCursor(null, source)}
        // The browser took a touch drag for scrolling or the pointer was lost: drop the selection.
        onPointerCancel={() => setBrush(null)}
        onPointerDown={(event) => {
          if (onBrush === undefined || event.button !== 0) return;
          event.currentTarget.setPointerCapture(event.pointerId);
          const time = timeAt(event.clientX);
          setBrush({ from: time, to: time });
        }}
        onPointerUp={() => {
          if (brush === null || onBrush === undefined) return;
          const widthPx = (Math.abs(brush.to - brush.from) / spanMs) * width;
          setBrush(null);
          if (widthPx >= BRUSH_MIN_PX) {
            onBrush(Math.min(brush.from, brush.to), Math.max(brush.from, brush.to));
          }
        }}
      >
        {ticks.map((tick) => {
          const tickStyle: PlaceStyle = {
            "--x": `${String(timeShare(tick, startMs, endMs) * 100)}%`,
          };
          return (
            <span
              key={tick}
              className={cn(
                "absolute inset-y-0 left-(--x) flex items-end border-l border-axis pb-1 pl-1 whitespace-nowrap",
                // A tick within a label's width of the right edge writes its label to its left, so it
                // never runs past the plot's end.
                (1 - timeShare(tick, startMs, endMs)) * width < 56 &&
                  "-translate-x-full border-r border-l-0 pr-1 pl-0",
              )}
              style={tickStyle}
            >
              <span data-tick-label>{formatAxisTime(tick, spanMs)}</span>
            </span>
          );
        })}
        {brush !== null && (
          <span
            aria-hidden="true"
            className="absolute inset-y-0 left-(--x) w-(--w) bg-cursor/15 ring-1 ring-cursor/50 ring-inset"
            style={brushStyle}
          />
        )}
        <span
          ref={lineRef}
          aria-hidden="true"
          data-cursor-line
          className="pointer-events-none invisible absolute inset-y-0 left-0 z-10 w-px bg-cursor"
        >
          {/* On the tick labels' line, in the axis row: their text sits 4px off the row's foot. */}
          <span
            ref={flagRef}
            className="absolute bottom-0.5 left-0 flex h-5 items-center bg-cursor px-1.5 text-2xs font-medium whitespace-nowrap text-background"
          />
        </span>
      </div>
    </div>
  );
}

interface RangeRulerProps {
  className?: string;
  label?: ReactNode;
  /** The range's times as the page's charts read them, such as at their latest refetch. */
  span?: TimeSpan;
}

/**
 * The ruler over the global time range, as `span` resolves it or else as it stood at mount: its
 * gutter names the range, and a drag across it zooms the whole app to the span selected, as a
 * fixed range in the URL.
 */
export function RangeRuler({ className, label, span }: RangeRulerProps) {
  const navigate = useNavigate();
  const { range } = useTimeWindow();
  const mounted = useRangeSpan();
  return (
    <TimeRuler
      span={span ?? mounted}
      className={className}
      label={label ?? <span className="text-fg-1">{rangeLabel(range, browserTimeZone())}</span>}
      // A failed navigation renders in the route's error component.
      onBrush={(from, to) =>
        void navigate({
          to: ".",
          search: (previous) => ({
            ...previous,
            range: rangeSearchValue({
              kind: "absolute",
              startMs: Math.floor(from),
              durationMs: Math.max(60_000, Math.round(to - from)),
            }),
          }),
        })
      }
    />
  );
}

/** The global range as absolute times, read once per mount, for a page's timelines. */
function useRangeSpan(): TimeSpan {
  const { range } = useTimeWindow();
  const [nowMs] = useState(() => Date.now());
  return rangeSpan(range, nowMs);
}
