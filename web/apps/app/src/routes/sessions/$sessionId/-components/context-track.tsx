import type { TimelineStepOutput } from "@scry/api/model";
import { cn } from "cn";
import GaugeIcon from "lucide-react/icons/gauge";
import { useState } from "react";
import type { CSSProperties } from "react";
import { countOf, formatDuration, formatShare, formatValue } from "#/components/charts/format";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { PointerReadout } from "./pointer-readout";
import { spanFraction } from "./session-steps";
import type { ContextPoint, Span } from "./session-steps";
import { percent } from "./timeline-lane";
import type { LaneStyle } from "./timeline-lane";
import { TrackRow } from "./track-row";

interface ContextTrackProps {
  points: readonly ContextPoint[];
  /** The session's compactions, marked where they ran. */
  compactions: readonly TimelineStepOutput[];
  /** The context window of the model at the session's peak, in tokens; null when unknown. */
  windowTokens: number | null;
  modelColor: string;
  /** The session's span, which a call's time counts from. */
  span: Span;
  /** The part of `span` the lane draws: all of it, or the flame graph's zoom. */
  drawn: Span;
}

const exactCount = new Intl.NumberFormat();

// The track's drawing box: its width in units of a thousandth of the lane, and its height.
const TRACK_WIDTH = 1000;
const TRACK_HEIGHT = 36;

interface LevelStyle extends CSSProperties {
  /** How far down the track a level sits, as a CSS percentage. */
  "--level": string;
}

/**
 * The context the agent sent with each model call over the session, against its model's window,
 * drawn as a dashed line, with each compaction marked where the context dropped.
 */
export function ContextTrack({
  points,
  compactions,
  windowTokens,
  modelColor,
  span,
  drawn,
}: ContextTrackProps) {
  // One pass rather than spreading every call into `Math.max`, which overflows the call stack on a
  // session of a hundred thousand calls.
  let peak = 0;
  for (const point of points) peak = Math.max(peak, point.tokens);
  const scale = Math.max(1, windowTokens ?? 0, peak);
  // The plot, which the hover card listens to itself, so a move re-renders only the card.
  const [plot, setPlot] = useState<HTMLSpanElement | null>(null);
  const x = (ms: number) => spanFraction(drawn, ms) * TRACK_WIDTH;
  const y = (tokens: number) => TRACK_HEIGHT - (tokens / scale) * TRACK_HEIGHT;
  // Each unit of the track's width takes the highest call over it, so the path holds at most
  // TRACK_WIDTH levels however many calls the session made.
  const levels = Array.from<number | undefined>({ length: TRACK_WIDTH });
  const column = (ms: number) => Math.min(TRACK_WIDTH - 1, Math.max(0, Math.floor(x(ms))));
  let first = TRACK_WIDTH;
  let last = -1;
  for (const point of points) {
    // A call outside the drawn part would pile onto its edge.
    if (point.endMs < drawn.startMs || point.startMs > drawn.endMs) continue;
    first = Math.min(first, column(point.startMs));
    last = Math.max(last, column(point.endMs));
    for (let at = column(point.startMs); at <= column(point.endMs); at++) {
      levels[at] = Math.max(levels[at] ?? 0, point.tokens);
    }
  }
  const outline = levels
    .flatMap((tokens, at) =>
      tokens === undefined ? [] : [`L${String(at)},${y(tokens)} L${String(at + 1)},${y(tokens)}`],
    )
    .join(" ");
  const path =
    last === -1
      ? ""
      : `M${String(first)},${TRACK_HEIGHT} ${outline} L${String(last + 1)},${TRACK_HEIGHT} Z`;
  const share = windowTokens === null ? "" : ` of ${formatValue(windowTokens, "count")}`;
  // The scale tops out at the window, or at a peak past it, which puts the window's line lower.
  const windowStyle: LevelStyle | null =
    windowTokens === null ? null : { "--level": percent(1 - windowTokens / scale) };
  return (
    <TrackRow
      icon={<GaugeIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />}
      name="Context window"
      height="chart"
      meta={points.length === 0 ? "" : `peak ${formatValue(peak, "count")}${share}`}
    >
      {points.length === 0 ? (
        <span className="absolute inset-y-0 flex items-center text-muted-foreground">
          No model calls yet
        </span>
      ) : (
        <span aria-hidden="true" ref={setPlot} className="absolute inset-x-0 top-2 bottom-1.5">
          {windowStyle !== null && (
            <i
              data-testid="context-window-line"
              style={windowStyle}
              className="absolute inset-x-0 top-(--level) border-t border-dashed border-fg-3"
            />
          )}
          <svg
            aria-hidden="true"
            viewBox={`0 0 ${String(TRACK_WIDTH)} ${String(TRACK_HEIGHT)}`}
            preserveAspectRatio="none"
            className="absolute inset-0 size-full overflow-visible"
          >
            <path
              d={path}
              fill={modelColor}
              fillOpacity={0.18}
              stroke={modelColor}
              strokeWidth={1.25}
              vectorEffect="non-scaling-stroke"
            />
          </svg>
          {compactions.map((compaction) => (
            <CompactionMark key={compaction.id} compaction={compaction} drawn={drawn} />
          ))}
          {/* The call under the pointer, read off the plot's box. */}
          <PointerReadout
            target={plot}
            read={(event) => {
              const box = plot?.getBoundingClientRect();
              if (box === undefined) return null;
              const atMs =
                drawn.startMs +
                ((event.clientX - box.left) / Math.max(1, box.width)) *
                  (drawn.endMs - drawn.startMs);
              const point = points.findLast((candidate) => candidate.startMs <= atMs);
              return point === undefined || point.endMs < atMs ? null : point;
            }}
          >
            {(point) => (
              <>
                <CardTitle>Context</CardTitle>
                <CardRow name="Tokens">{exactCount.format(point.tokens)}</CardRow>
                {windowTokens !== null && (
                  <CardRow name="Of the window">{formatShare(point.tokens / windowTokens)}</CardRow>
                )}
                <CardRow name="Call at">+{formatDuration(point.startMs - span.startMs)}</CardRow>
              </>
            )}
          </PointerReadout>
        </span>
      )}
      {points.length > 0 && (
        <span className="sr-only">
          The context sent with each model call, against the model's window, with{" "}
          {countOf(compactions.length, "compaction")}
        </span>
      )}
    </TrackRow>
  );
}

function CompactionMark({ compaction, drawn }: { compaction: TimelineStepOutput; drawn: Span }) {
  const at = spanFraction(drawn, Date.parse(compaction.start));
  if (at < 0 || at > 1) return null;
  const { detail } = compaction;
  const label =
    detail.kind === "compaction" && detail.tokens_before !== null && detail.tokens_after !== null
      ? `compacted ${formatValue(detail.tokens_before, "count")} → ${formatValue(detail.tokens_after, "count")}`
      : "compacted";
  const style: LaneStyle = { "--at": percent(at) };
  return (
    <i style={style} className="absolute -top-1 -bottom-0.5 left-(--at) w-px bg-fg-1">
      {/* The label runs right of the mark, or left of it near the lane's end. */}
      <span
        className={cn(
          // Readable at the mark: "compacted 396.0K → 71.3K".
          "absolute -top-0.5 z-1 bg-card px-1 text-2xs/4 whitespace-nowrap text-fg-1 not-italic tabular-nums",
          at < 0.7 ? "left-1" : "right-1",
        )}
      >
        {label}
      </span>
    </i>
  );
}
