import { useLayoutEffect, useRef } from "react";

/** A tile's box in the map, in pixels from its top left. */
export interface TileRect {
  readonly id: string;
  readonly x: number;
  readonly y: number;
  readonly w: number;
  readonly h: number;
}

/** How long a zoom animation runs, in milliseconds. */
export const ZOOM_MS = 260;
/** The easing every zoom animation uses. */
export const EASE_OUT = "cubic-bezier(0.23, 1, 0.32, 1)";

/**
 * The map's one motion: when the focus moves down the path, the
 * new view starts at the box its region had and grows to fill the map; when it moves up, the new
 * view starts magnified so the old region fills the map, and settles. Returns the ref of the layer
 * that moves. Reduced motion jumps.
 */
export function useZoomMotion(
  focusPath: readonly string[],
  rects: readonly TileRect[],
  width: number,
  height: number,
) {
  const layerRef = useRef<HTMLDivElement>(null);
  const previous = useRef<{ path: readonly string[]; rects: readonly TileRect[] } | null>(null);
  const key = focusPath.join("/");
  useLayoutEffect(() => {
    const before = previous.current;
    previous.current = { path: focusPath, rects };
    const layer = layerRef.current;
    if (before === null || layer === null || width === 0) return;
    if (globalThis.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const isIn =
      focusPath.length > before.path.length &&
      before.path.every((id, index) => focusPath[index] === id);
    const isOut =
      focusPath.length < before.path.length &&
      focusPath.every((id, index) => before.path[index] === id);
    let from: string | null = null;
    if (isIn) {
      const target = before.rects.find((rect) => rect.id === focusPath.at(-1));
      if (target !== undefined) {
        from = `translate(${target.x}px, ${target.y}px) scale(${target.w / width}, ${target.h / height})`;
      }
    } else if (isOut) {
      const childId = before.path[focusPath.length];
      const target = rects.find((rect) => rect.id === childId);
      if (target !== undefined && target.w > 0 && target.h > 0) {
        from = `scale(${width / target.w}, ${height / target.h}) translate(${-target.x}px, ${-target.y}px)`;
      }
    }
    if (from !== null) {
      layer.animate(
        [
          { transform: from, opacity: 0.6 },
          { transform: "none", opacity: 1 },
        ],
        {
          duration: ZOOM_MS,
          easing: EASE_OUT,
        },
      );
    }
    // Only a change of focus moves the layer; a resize or new data redraws in place.
  }, [key]);
  // Keep the latest layout, so the next zoom starts from the boxes on screen.
  useLayoutEffect(() => {
    if (previous.current !== null && previous.current.path.join("/") === key) {
      previous.current = { path: focusPath, rects };
    }
  });
  return layerRef;
}
