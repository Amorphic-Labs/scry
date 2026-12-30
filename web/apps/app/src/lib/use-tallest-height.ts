import { useState } from "react";
import type { CSSProperties } from "react";

/** A box's minimum height, which its `min-h-(--h)` class reads. */
export interface MinHeightStyle extends CSSProperties {
  "--h": string;
}

/**
 * A box that never shrinks below the tallest it has been, through a ref callback that measures it:
 * a switch that swaps shorter content into it moves nothing after it.
 */
export function useTallestHeight(): [
  (element: HTMLElement | null) => (() => void) | undefined,
  number,
] {
  const [height, setHeight] = useState(0);
  const ref = (element: HTMLElement | null) => {
    if (element === null) return undefined;
    const observer = new ResizeObserver(([entry]) => {
      const next = entry?.borderBoxSize[0]?.blockSize ?? 0;
      setHeight((previous) => Math.max(previous, next));
    });
    observer.observe(element);
    return () => observer.disconnect();
  };
  return [ref, height];
}
