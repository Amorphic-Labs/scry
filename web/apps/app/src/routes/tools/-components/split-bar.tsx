import { cn } from "cn";
import type { CSSProperties } from "react";

/** The fills of the bars' parts and their keys: what each part of a bar stands for. */
export const SPLIT_FILL = {
  exitSuccess: "bg-line-3",
  failed: "bg-critical",
  refused: "bg-warning",
  cancelled: "bg-fg-1",
  exit: ["bg-fg-1", "bg-muted-foreground", "bg-fg-3"],
} as const;

/** One part of a split bar: what it is, its size, and its fill from `SPLIT_FILL`. */
interface SplitPart {
  readonly key: string;
  readonly size: number;
  readonly fill: string;
}

/** A part's inline style: its size as a custom property, which its `flex-(--part-size)` class reads. */
interface PartStyle extends CSSProperties {
  "--part-size": number;
}

interface SplitBarProps {
  parts: readonly SplitPart[];
  className?: string;
}

/**
 * A row's share bar: its parts side by side in proportion. Its cell's title spells the parts out,
 * since the bar alone names no value.
 */
export function SplitBar({ parts, className }: SplitBarProps) {
  // A 6px bar with no track of its own, then a 10px margin before the number it sits beside.
  return (
    <span
      aria-hidden="true"
      className={cn("mr-2.5 inline-flex h-1.5 w-12 gap-px overflow-hidden align-middle", className)}
    >
      {parts
        .filter((part) => part.size > 0)
        .map((part) => {
          const style: PartStyle = { "--part-size": part.size };
          return (
            <i
              key={part.key}
              className={cn("block h-full min-w-0.5 flex-(--part-size)", part.fill)}
              style={style}
            />
          );
        })}
    </span>
  );
}
