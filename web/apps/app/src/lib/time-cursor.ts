import { useSyncExternalStore } from "react";

/**
 * The moment the pointer rests on, shared by every timeline on the page (web/DESIGN.md
 * "Charts"): the ruler, swimlanes, waterfalls, heat lanes and the ECharts time charts all draw it,
 * so hovering a moment anywhere lights it up everywhere.
 */
export interface TimeCursor {
  readonly timeMs: number;
  /** Who set it, so a chart that relays the cursor doesn't echo its own move back. */
  readonly source: string;
}

let current: TimeCursor | null = null;
let keyboardAnchor: { x: number; y: number } | undefined;
const listeners = new Set<() => void>();
const resetListeners = new Set<() => void>();

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

function notify(): void {
  for (const listener of listeners) listener();
}

// The newest move waits for the next frame, so however fast the pointer moves, every line, flag and
// chart draws once a frame from one value (web/DESIGN.md "Interactions").
let next: TimeCursor | null | undefined;
let frame = 0;
// A leave waits one frame more before it clears, so crossing the gap between two linked charts
// moves the cursor from one to the next without clearing it in between.
let pendingClear = 0;

function flush(): void {
  frame = 0;
  if (next === undefined) return;
  const value = next;
  next = undefined;
  if (value?.timeMs === current?.timeMs && value?.source === current?.source) return;
  current = value;
  notify();
}

/**
 * Moves the shared cursor to `timeMs`, the pointer's exact time, or clears it with null for the
 * chart named `source`; a clear from any other chart is ignored.
 */
export function setTimeCursor(timeMs: number | null, source: string): void {
  // The cursor moves on the next frame. Each chart snaps only its own readout (dots, values, a
  // highlighted bar) to its own bucket, so a coarse chart never limits what a finer neighbour shows.
  if (timeMs === null) {
    // A clear waits a frame more and is dropped if a move follows.
    const owner = next === undefined ? current : next;
    if (owner === null || owner.source !== source) return;
    cancelAnimationFrame(pendingClear);
    pendingClear = requestAnimationFrame(() => {
      pendingClear = 0;
      const latest = next === undefined ? current : next;
      if (latest?.source !== source) return;
      next = null;
      if (frame === 0) frame = requestAnimationFrame(flush);
    });
    return;
  }
  cancelAnimationFrame(pendingClear);
  pendingClear = 0;
  next = { timeMs, source };
  if (frame === 0) frame = requestAnimationFrame(flush);
}

/** A blurring chart can release its cursor after a tap has opened a different card. */
export function clearTimeCursor({ source }: { source?: string } = {}): void {
  if (source !== undefined && (next ?? current)?.source !== source) return;
  cancelAnimationFrame(pendingClear);
  cancelAnimationFrame(frame);
  pendingClear = 0;
  frame = 0;
  // A chart can already have drawn a point that its neighbours will receive next frame.
  // Escape or a scroll in that same frame must erase the point as well.
  const hasCursor = current !== null || next !== undefined;
  next = undefined;
  if (!hasCursor) return;
  current = null;
  notify();
}

/** Remember the viewport where the arrow key opened a card, after focus scrolled the chart into view. */
export function anchorKeyboardCard(): void {
  keyboardAnchor = { x: globalThis.scrollX, y: globalThis.scrollY };
}

/** Navigation, Escape and viewport changes invalidate every card, including those off the time axis. */
export function resetTimeCursor(): void {
  keyboardAnchor = undefined;
  clearTimeCursor();
  for (const listener of resetListeners) listener();
}

if (typeof document !== "undefined") {
  const clear = () => resetTimeCursor();
  globalThis.addEventListener("blur", clear);
  globalThis.addEventListener("resize", clear);
  globalThis.addEventListener(
    "scroll",
    (event) => {
      // Focus moves the viewport synchronously, but its scroll event can arrive after
      // the first arrow key. The card is already positioned for that viewport.
      const anchor = keyboardAnchor;
      keyboardAnchor = undefined;
      if (
        event.target === document &&
        anchor?.x === globalThis.scrollX &&
        anchor.y === globalThis.scrollY
      )
        return;
      clear();
    },
    { capture: true, passive: true },
  );
  document.addEventListener("visibilitychange", clear);
  globalThis.addEventListener("keydown", (event) => {
    if (event.key === "Escape") clear();
  });
}

/**
 * Subscribes outside React, for what draws the cursor itself (lines, flags, canvas charts): called
 * at most once a frame, inside that frame's animation callbacks, so it writes the DOM directly.
 */
export function onTimeCursor(listener: (cursor: TimeCursor | null) => void): () => void {
  return subscribe(() => listener(current));
}

/** A card off the time axis still loses its anchor on scroll, navigation or Escape. */
export function onTimeCursorReset(listener: () => void): () => void {
  resetListeners.add(listener);
  return () => resetListeners.delete(listener);
}

/** The shared cursor now, for a drawer that mounts while it is set. */
export function getTimeCursor(): TimeCursor | null {
  return current;
}

/**
 * What a component reads of the shared cursor, such as the bucket it falls in: it re-renders only
 * when that changes, never on every move. `select` returns a primitive or null.
 */
export function useTimeCursorSelect<T extends string | number | boolean | null>(
  select: (cursor: TimeCursor | null) => T,
): T {
  return useSyncExternalStore(
    subscribe,
    () => select(current),
    () => select(null),
  );
}

/** A linear scale from a span of time to a share of a track's width, clamped to it. */
export function timeShare(timeMs: number, startMs: number, endMs: number): number {
  if (endMs <= startMs) return 0;
  return Math.min(1, Math.max(0, (timeMs - startMs) / (endMs - startMs)));
}
