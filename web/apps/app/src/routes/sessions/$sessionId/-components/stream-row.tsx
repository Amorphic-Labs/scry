import { cn } from "cn";

/** A log-like stream's row height, the waterfall's span row's, which the virtual lists measure by. */
export const STREAM_ROW_PX = 28;

interface StreamRowStyle {
  isSelected?: boolean;
  /** A failed step's row: tinted under the pointer and when selected, its name carrying the failure. */
  isFailed?: boolean;
}

/** The classes of a stream row, for a row that is a button and so can't be a `StreamRow`. */
export function streamRowClass({ isSelected = false, isFailed = false }: StreamRowStyle): string {
  return cn(
    "flex h-7 cursor-default items-center text-xs tabular-nums hover:bg-accent",
    isSelected && "bg-active",
    isFailed && "hover:bg-critical-tint",
    isFailed && isSelected && "bg-critical-tint",
  );
}

/**
 * One row of a log-like stream, the live tail's events and the waterfall's spans (web/DESIGN.md
 * "Interactions"): 28px, compact under the ordinary tables' 32px, 12px type in tabular figures, the
 * pointer's and the selection's backgrounds. The caller lays its columns out inside it, from the
 * page's content edge. A row that is a button takes `streamRowClass` on its own element.
 */
export function StreamRow({
  isSelected = false,
  isFailed = false,
  className,
  ...props
}: StreamRowStyle & React.ComponentProps<"div">) {
  return (
    <div
      // Marks the row for the layout checks: its columns read as a table row's, so a figure at
      // the right edge is a column, not a gap.
      data-slot="stream-row"
      className={cn(streamRowClass({ isSelected, isFailed }), className)}
      {...props}
    />
  );
}
