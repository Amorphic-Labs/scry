import { cn } from "cn";
import type { CSSProperties } from "react";

/** The colour its `bg-(--swatch)` class reads. */
interface SwatchStyle extends CSSProperties {
  "--swatch": string;
}

/** A legend or key mark: an 8px square of `color`, a CSS colour or variable. */
export function Swatch({ color, className }: { color: string; className?: string }) {
  const style: SwatchStyle = { "--swatch": color };
  return (
    <span
      aria-hidden="true"
      className={cn("size-2 shrink-0 rounded-[2px] bg-(--swatch)", className)}
      style={style}
    />
  );
}
