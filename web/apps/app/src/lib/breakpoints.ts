import { useSyncExternalStore } from "react";

// Narrower than each of Tailwind's breakpoints (a phone's layout below `sm`), in the range syntax
// its `max-*` variants use, so the two agree exactly, fractional widths included.
const BELOW_QUERIES = {
  sm: "(width < 40rem)",
  md: "(width < 48rem)",
  lg: "(width < 64rem)",
} as const;

/** The breakpoint at navigation time, before `useIsBelow` takes over in the component. */
export function isBelow(breakpoint: keyof typeof BELOW_QUERIES): boolean {
  return (
    typeof globalThis.matchMedia === "function" &&
    globalThis.matchMedia(BELOW_QUERIES[breakpoint]).matches
  );
}

/** Whether to request a phone's chart resolution when the route first loads. */
export function isPhoneViewport(): boolean {
  return isBelow("sm");
}

/**
 * Whether the viewport is narrower than Tailwind's `breakpoint`, for what CSS can't move or hide,
 * such as the text a canvas chart draws; it re-renders as the viewport crosses the breakpoint.
 */
export function useIsBelow(breakpoint: keyof typeof BELOW_QUERIES): boolean {
  const query = BELOW_QUERIES[breakpoint];
  return useSyncExternalStore(
    (onChange) => {
      const list = globalThis.matchMedia(query);
      list.addEventListener("change", onChange);
      return () => {
        list.removeEventListener("change", onChange);
      };
    },
    () => isBelow(breakpoint),
    () => false,
  );
}

/** Whether the viewport is a phone's, narrower than Tailwind's `sm` breakpoint. */
export function useIsPhone(): boolean {
  return useIsBelow("sm");
}
