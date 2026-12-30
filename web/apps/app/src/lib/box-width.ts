import { useState } from "react";

interface BoxWidth {
  readonly width: number;
  readonly isPhone: boolean;
  readonly ref: (box: HTMLDivElement | null) => (() => void) | undefined;
}

/**
 * A box's width in whole pixels, such as a map's or a chart's, 0 until the box mounts and then
 * read on every resize, and whether the window is phone-wide. Returns the callback ref to put on
 * the box, so a replaced element is measured too.
 */
export function useBoxWidth(): BoxWidth {
  const [width, setWidth] = useState(0);
  const [isPhone, setIsPhone] = useState(false);
  // Measure in the ref's commit. Storing the node in state would render once more before measuring.
  const ref = (box: HTMLDivElement | null) => {
    if (box === null) return undefined;
    const measure = () => {
      setWidth(Math.floor(box.getBoundingClientRect().width));
      setIsPhone(globalThis.innerWidth < 640);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(box);
    return () => observer.disconnect();
  };
  return { ref, width, isPhone };
}
