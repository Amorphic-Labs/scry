/**
 * How a popover, menu, select, tooltip or dialog enters and leaves (web/DESIGN.md
 * "Motion"): a fade and a scale from 0.97 over 150ms, out in 100ms. Transitions, not keyframes,
 * so reopening during an exit picks up from where it is. Base UI's `data-instant` (a keyboard open,
 * Escape, a hop between neighbouring tooltips) and reduced motion skip it.
 */
export const POPUP_MOTION =
  "transition-[opacity,scale] duration-150 ease-out data-starting-style:scale-97 data-starting-style:opacity-0 data-ending-style:scale-97 data-ending-style:opacity-0 data-ending-style:duration-100 data-instant:transition-none motion-reduce:transition-none";

/** A backdrop's fade, in step with its dialog's `POPUP_MOTION`. */
export const BACKDROP_MOTION =
  "transition-opacity duration-150 ease-out data-starting-style:opacity-0 data-ending-style:opacity-0 data-ending-style:duration-100 motion-reduce:transition-none";
