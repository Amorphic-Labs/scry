import { useState } from "react";

// A pair, not { ref, hasShown }: React Compiler reads an object with a ref field as a ref and flags
// reading its other field during render.
/**
 * An element's ref, and whether any of the element has shown on screen since it mounted, which
 * stays true so scrolling past it never stops its reads.
 */
type HasShown = readonly [
  ref: (element: Element | null) => (() => void) | undefined,
  hasShown: boolean,
];

/**
 * The ref of an element, and whether the element has shown on screen, so a panel below the fold
 * reads only once the reader scrolls to it.
 */
export function useHasShown(): HasShown {
  const [hasShown, setHasShown] = useState(false);
  const ref = (element: Element | null) => {
    if (element === null || hasShown) return undefined;
    const observer = new IntersectionObserver((entries) => {
      if (entries.some((entry) => entry.isIntersecting)) setHasShown(true);
    });
    observer.observe(element);
    return () => {
      observer.disconnect();
    };
  };
  return [ref, hasShown];
}
