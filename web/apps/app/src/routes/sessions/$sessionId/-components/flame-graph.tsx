import { cn } from "cn";
import { useEffect, useEffectEvent, useId, useState } from "react";
import type { CSSProperties, KeyboardEvent as ReactKeyboardEvent } from "react";
import { formatCompactDuration, formatDuration } from "#/components/charts/format";
import { CursorLine } from "#/components/trace/time-track";
import { anchorKeyboardCard, setTimeCursor, timeShare } from "#/lib/time-cursor";
import { CardRow, CardTitle, PointerCard, cardAnchorAt } from "#/components/ui/hover-card";
import type { CardAnchor } from "#/components/ui/hover-card";
import { PointerReadout } from "./pointer-readout";
import { stepDurationText, stepSpanMs } from "./session-steps";
import type { Span, StepTiming } from "./session-steps";
import { LABEL_COLUMN, LANE_COLUMN } from "./timeline-lane";
import type { LaneFill } from "./timeline-overview";

/** One frame of a flame graph: a span of time at a depth of the tree. */
export interface FlameFrame extends StepTiming {
  readonly id: string;
  readonly parentId: string | null;
  readonly name: string;
  readonly depth: number;
  /** The frame's fill: its kind's span colour or its heat step, or a model call's creator colour. */
  readonly fill: LaneFill;
  readonly isFailed: boolean;
}

interface FlameZoom extends Span {
  readonly zoom: readonly FlameFrame[];
  readonly onZoom: (path: readonly FlameFrame[]) => void;
}

interface FlameGraphProps extends FlameZoom {
  frames: ReadonlyMap<string, FlameFrame>;
  /** The session's start, which the zoomed axis counts its offsets from. */
  sessionStartMs: number;
  selectedId: string | null;
  /** Called with the frame picked, or null when the selected frame is clicked again. */
  onSelect: (id: string | null) => void;
}

// Each depth's row, and the frame inside it.
const ROW_PX = 22;

/** A tick's place, which its `left-(--x)` class reads. */
interface TickStyle extends CSSProperties {
  "--x": string;
}

/** The lane's height, which its `h-(--h)` class reads. */
interface LaneStyle extends CSSProperties {
  "--h": string;
}

/** A frame's box, which its `left-(--x)`, `w-(--w)` and `top-(--y)` classes read, and its fill. */
interface FrameStyle extends CSSProperties {
  "--x": string;
  "--w": string;
  "--y": string;
  "--fill"?: string | undefined;
}
// The narrowest frame that carries its name.
const LABEL_MIN_PX = 48;

function frameEndMs(frame: FlameFrame): number {
  return frame.atMs + stepSpanMs(frame);
}

/** The graph and its tracks share the latest span of the last zoomed frame. Null frames leave the graph. */
export function useFlameZoom(
  frames: ReadonlyMap<string, FlameFrame> | null,
  span: Span,
): FlameZoom {
  const [ids, setIds] = useState<readonly string[]>([]);
  const zoom: FlameFrame[] = [];
  for (const id of ids) {
    const frame = frames?.get(id);
    if (frame !== undefined && stepSpanMs(frame) > 0) zoom.push(frame);
  }
  const onZoom = (path: readonly FlameFrame[]) => setIds(path.map((frame) => frame.id));
  // Discard lost spans so a later update or a return from the waterfall cannot restore stale zoom.
  if (zoom.length !== ids.length) onZoom(zoom);
  const focus = zoom.at(-1);
  return {
    startMs: focus?.atMs ?? span.startMs,
    endMs: focus === undefined ? span.endMs : frameEndMs(focus),
    zoom,
    onZoom,
  };
}

/** A point belongs to either edge. A positive span starting at the right edge belongs beyond it. */
function startsInside(frame: FlameFrame, startMs: number, endMs: number): boolean {
  return (
    frame.atMs >= startMs &&
    (frame.atMs < endMs || (frame.atMs === endMs && stepSpanMs(frame) === 0))
  );
}

/**
 * A flame graph of a trace, as a profiler draws one: every step a
 * frame at its depth, from its start to its end on the session's ruler, so what ran inside what
 * reads top to bottom. Each frame is a button that selects its step, and a second click clears it;
 * hovering moves the shared cursor and shows the frame's exact times. The frames are one tab stop:
 * the arrows step to the frame beside, above or below.
 */
export function FlameGraph({
  frames,
  startMs,
  endMs: windowEndMs,
  sessionStartMs,
  zoom,
  onZoom,
  selectedId,
  onSelect,
}: FlameGraphProps) {
  const source = useId();
  const [widthPx, setWidthPx] = useState(0);
  const [focusedId, setFocusedId] = useState<string | null>(null);
  const [tip, setTip] = useState<CardAnchor | null>(null);
  // The lane, which the pointer's hover card listens to itself, so a move re-renders only the card.
  const [lane, setLane] = useState<HTMLDivElement | null>(null);
  const endMs = Math.max(windowEndMs, startMs + 1);
  const zoomOut = useEffectEvent(() => onZoom(zoom.slice(0, -1)));
  useEffect(() => {
    if (zoom.length === 0) return undefined;
    // Esc zooms out one level before the inspector's own Esc closes the selection. While a popup
    // is open, the Esc is the popup's, since its listener runs after this one: a tooltip, a
    // popover or a menu, whose trigger the kit marks `data-popup-open`, and a dialog or menu the
    // shell opens without a trigger, such as the command palette.
    const handleKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) return;
      if (
        document.querySelector(
          '[data-popup-open], [role="dialog"], [role="menu"], [data-slot="popover-content"]',
        ) !== null
      )
        return;
      event.preventDefault();
      zoomOut();
    };
    globalThis.addEventListener("keydown", handleKey, { capture: true });
    return () => globalThis.removeEventListener("keydown", handleKey, { capture: true });
  }, [zoom.length]);
  const zoomTo = (frame: FlameFrame) => {
    if (zoom.at(-1)?.id === frame.id) return;
    // A frame inside the current one goes deeper; any other starts a path of its own.
    onZoom([...zoom.filter((outer) => outer.depth < frame.depth), frame]);
  };
  useEffect(() => {
    if (lane === null) return undefined;
    const observer = new ResizeObserver(() => setWidthPx(lane.clientWidth));
    observer.observe(lane);
    return () => observer.disconnect();
  }, [lane]);
  // One pass rather than spreading every frame into `Math.max`, which overflows the call stack on a
  // session of a hundred thousand steps.
  let depthCount = 1;
  const drawn: FlameFrame[] = [];
  const visibleIds = zoom.length > 0 ? new Set<string>() : null;
  const intersects = (frame: FlameFrame) =>
    frame.atMs < startMs ? frameEndMs(frame) > startMs : startsInside(frame, startMs, windowEndMs);
  for (const frame of frames.values()) {
    depthCount = Math.max(depthCount, frame.depth + 1);
    if (!intersects(frame)) continue;
    // Parents come first. A point at a zoom boundary stays with its branch, even when
    // several generations share the same timestamp.
    if (
      visibleIds !== null &&
      frame.parentId !== null &&
      stepSpanMs(frame) === 0 &&
      !visibleIds.has(frame.parentId)
    )
      continue;
    visibleIds?.add(frame.id);
    drawn.push(frame);
  }
  const ticks = offsetTicks(endMs - startMs, widthPx);
  const focused = focusedId === null ? undefined : frames.get(focusedId);
  const shown = focused ?? (selectedId === null ? undefined : frames.get(selectedId));
  const laneStyle: LaneStyle = { "--h": `${String(depthCount * ROW_PX)}px` };
  // The one tab stop: the selected frame, else the first.
  const stopId = drawn.some((frame) => frame.id === selectedId) ? selectedId : drawn[0]?.id;
  const focusFrame = (frame: FlameFrame | undefined) => {
    if (frame === undefined) return;
    lane?.querySelector<HTMLElement>(`[data-frame-id="${CSS.escape(frame.id)}"]`)?.focus();
  };
  // The arrows step along a level by start, or to the frame above or inside this one.
  const handleKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    const id = event.target instanceof HTMLElement ? event.target.dataset["frameId"] : undefined;
    const current = drawn.find((frame) => frame.id === id);
    if (current === undefined) return;
    const level = (depth: number) =>
      drawn
        .filter((frame) => frame.depth === depth)
        .toSorted((a, b) => a.atMs - b.atMs || a.id.localeCompare(b.id));
    const row = level(current.depth);
    const at = row.indexOf(current);
    let next: FlameFrame | undefined;
    if (event.key === "ArrowRight") next = row[at + 1];
    else if (event.key === "ArrowLeft") next = row[at - 1];
    else if (event.key === "ArrowUp") next = drawn.find((frame) => frame.id === current.parentId);
    else if (event.key === "ArrowDown")
      next = level(current.depth + 1).find(
        (frame) =>
          frame.parentId === current.id &&
          (current.durationMs === null || startsInside(frame, current.atMs, frameEndMs(current))),
      );
    else return;
    event.preventDefault();
    focusFrame(next);
  };

  return (
    <div data-tab-scroll className="min-h-0 flex-1 overflow-auto border-t border-line">
      <div className="flex min-h-full">
        <div
          className={cn(LABEL_COLUMN, "flex-col items-start gap-1 self-start px-5 py-3 text-xs")}
        >
          {shown === undefined ? (
            <p className="text-muted-foreground">
              {frames.size} spans over {depthCount} levels
            </p>
          ) : (
            <>
              <p className="w-full truncate font-medium text-foreground">{shown.name}</p>
              <p className="text-muted-foreground">
                {stepDurationText(shown, formatCompactDuration)} · level {shown.depth + 1}
                {shown.isFailed && <span className="text-critical"> · failed</span>}
              </p>
            </>
          )}
        </div>
        {/* Its own axis, which a frame's click zooms: its cursor is its own, not the overview's. */}
        <div data-own-axis className={cn(LANE_COLUMN, "flex flex-col gap-1 pt-2 pb-4")}>
          <nav
            aria-label="Flame graph zoom"
            className="flex h-6 min-w-0 items-center gap-1.5 text-xs"
          >
            <button
              type="button"
              className={cn(
                "shrink-0 rounded-sm px-1 hover:bg-accent",
                zoom.length === 0 ? "text-foreground" : "text-primary",
              )}
              onClick={() => onZoom([])}
            >
              Whole session
            </button>
            {zoom.map((frame, index) => (
              <span key={frame.id} className="flex min-w-0 items-center gap-1">
                <span aria-hidden="true" className="text-fg-3">
                  ›
                </span>
                <button
                  type="button"
                  aria-current={index === zoom.length - 1 ? "location" : undefined}
                  className="max-w-48 truncate rounded-sm px-1 text-primary hover:bg-accent aria-[current=location]:text-foreground"
                  onClick={() => onZoom(zoom.slice(0, index + 1))}
                >
                  {frame.name}
                </button>
              </span>
            ))}
            <span className="ml-auto shrink-0 text-2xs text-muted-foreground">
              {zoom.length === 0 ? "Click a frame to zoom" : "Esc zooms out"}
            </span>
          </nav>
          <div
            aria-hidden="true"
            className="relative h-4 border-b border-axis text-2xs text-muted-foreground"
          >
            {ticks.map((tick) => {
              const tickStyle: TickStyle = {
                "--x": `${String((tick / (endMs - startMs)) * 100)}%`,
              };
              return (
                <span
                  key={tick}
                  className={cn(
                    "absolute bottom-0 left-(--x) border-l border-axis pl-1 whitespace-nowrap",
                    // A label with no room before the right edge writes to its tick's left, so it isn't cut.
                    (1 - tick / (endMs - startMs)) * widthPx < 72 &&
                      "-translate-x-full border-r border-l-0 pr-1 pl-0",
                  )}
                  style={tickStyle}
                >
                  +{formatCompactDuration(tick + (startMs - sessionStartMs))}
                </span>
              );
            })}
          </div>
          {/* oxlint-disable-next-line jsx-a11y/no-static-element-interactions -- the arrows delegate from the frames, which take the focus */}
          <div
            ref={setLane}
            className="relative mt-1 h-(--h) overflow-hidden"
            style={laneStyle}
            onKeyDown={handleKeyDown}
            onPointerMove={(event) => {
              const box = event.currentTarget.getBoundingClientRect();
              if (box.width === 0) return;
              setTimeCursor(
                startMs + ((event.clientX - box.left) / box.width) * (endMs - startMs),
                source,
              );
            }}
            onPointerLeave={() => setTimeCursor(null, source)}
          >
            {drawn.map((frame) => {
              const left = timeShare(frame.atMs, startMs, endMs);
              const width = timeShare(frameEndMs(frame), startMs, endMs) - left;
              const isSelected = frame.id === selectedId;
              const frameStyle: FrameStyle = {
                "--x": `${String(left * 100)}%`,
                "--w": `${String(width * 100)}%`,
                "--y": `${String(frame.depth * ROW_PX)}px`,
                "--fill": frame.fill.color === "" ? undefined : frame.fill.color,
              };
              return (
                <button
                  key={frame.id}
                  type="button"
                  data-frame-id={frame.id}
                  tabIndex={frame.id === stopId ? 0 : -1}
                  aria-label={`${frame.name}, ${stepDurationText(frame, formatCompactDuration)}${frame.isFailed ? ", failed" : ""}`}
                  aria-pressed={isSelected}
                  className={cn(
                    "absolute top-(--y) left-(--x) h-5 w-(--w) min-w-px overflow-hidden px-1 text-left text-2xs/5 font-medium whitespace-nowrap text-background hover:z-1 hover:brightness-125 focus-visible:z-2 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-ring",
                    frame.fill.className,
                    left === 1 && "-translate-x-full",
                    frame.isFailed && "ring-1 ring-critical ring-inset",
                    isSelected && "z-1 outline-2 outline-offset-1 outline-foreground",
                  )}
                  style={frameStyle}
                  onClick={() => {
                    if (isSelected) {
                      onSelect(null);
                      return;
                    }
                    onSelect(frame.id);
                    if (stepSpanMs(frame) > 0) zoomTo(frame);
                  }}
                  onFocus={(event) => {
                    setFocusedId(frame.id);
                    if (!event.currentTarget.matches(":focus-visible")) return;
                    anchorKeyboardCard();
                    const box = event.currentTarget.getBoundingClientRect();
                    setTip(cardAnchorAt(box.left, box.bottom - 8));
                  }}
                  onBlur={() => {
                    setFocusedId(null);
                    setTip(null);
                  }}
                >
                  {width * widthPx >= LABEL_MIN_PX && frame.name}
                </button>
              );
            })}
            <CursorLine span={{ startMs, durationMs: endMs - startMs }} />
          </div>
          {/* The pointer's card listens to the lane itself; a focused frame's shows at its box. */}
          <PointerReadout
            target={lane}
            read={(event) => {
              const id =
                event.target instanceof HTMLElement ? event.target.dataset["frameId"] : undefined;
              return id === undefined ? null : (frames.get(id) ?? null);
            }}
          >
            {(frame) => <FrameCard frame={frame} sessionStartMs={sessionStartMs} />}
          </PointerReadout>
          {tip !== null && focused !== undefined && (
            <PointerCard anchor={tip} onDismiss={() => setTip(null)}>
              <FrameCard frame={focused} sessionStartMs={sessionStartMs} />
            </PointerCard>
          )}
        </div>
      </div>
    </div>
  );
}

// The tick steps the zoomed axis picks from, finest first.
const TICK_STEPS_MS = [
  100, 200, 500, 1000, 2000, 5000, 10_000, 15_000, 30_000, 60_000, 120_000, 300_000, 600_000,
  900_000, 1_800_000, 3_600_000,
];

/** Offsets from the window's start for its ticks, about one per 96px. */
function offsetTicks(spanMs: number, widthPx: number): number[] {
  if (widthPx <= 0 || spanMs <= 0) return [];
  const most = Math.max(2, Math.floor(widthPx / 96));
  const step = TICK_STEPS_MS.find((candidate) => spanMs / candidate <= most) ?? spanMs / most;
  return Array.from({ length: Math.floor(spanMs / step) }, (_, index) => (index + 1) * step);
}

/** A frame's exact times in a hover card. */
function FrameCard({ frame, sessionStartMs }: { frame: FlameFrame; sessionStartMs: number }) {
  return (
    <>
      <CardTitle>{frame.name}</CardTitle>
      <CardRow name={frame.anchor === "completion" ? "Completed" : "Start"}>
        +{formatDuration(frame.atMs - sessionStartMs)}
      </CardRow>
      <CardRow name="Duration">{stepDurationText(frame, formatDuration)}</CardRow>
      <CardRow name="Level">{frame.depth + 1}</CardRow>
      {frame.isFailed && (
        <CardRow name="Status">
          <span className="text-critical">Failed</span>
        </CardRow>
      )}
    </>
  );
}
