import type { CSSProperties } from "react";

/** A mark's width, which its `w-(--w)` class reads. */
export interface WidthStyle extends CSSProperties {
  "--w": string;
}

/** A mark's left edge, which its `left-(--x)` class reads. */
export interface PositionStyle extends CSSProperties {
  "--x": string;
}

/** A mark's place along a track, which its `left-(--x)` and `w-(--w)` classes read. */
export interface SpanStyle extends PositionStyle, WidthStyle {}
