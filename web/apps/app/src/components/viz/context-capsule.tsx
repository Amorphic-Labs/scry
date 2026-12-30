import { cn } from "cn";
import type { CSSProperties } from "react";
import { formatShare } from "#/components/charts/format";

interface ContextCapsuleProps {
  /** How full the context window is, 0–100. */
  fillPercent: number;
  /** What the fill measures, such as "Context peak"; the capsule's accessible name. */
  label: string;
}

/** The fill's width, which the `w-(--fill)` class reads. */
interface CapsuleStyle extends CSSProperties {
  "--fill": string;
}

/** A fill this full nears the window's end. */
const NEAR_FULL_PERCENT = 80;

function clamp(percent: number): number {
  return Math.min(100, Math.max(0, percent));
}

/** A context window's fill as a small capsule with its percent. */
export function ContextCapsule({ fillPercent, label }: ContextCapsuleProps) {
  const isNearFull = fillPercent >= NEAR_FULL_PERCENT;
  const style: CapsuleStyle = { "--fill": `${clamp(fillPercent)}%` };
  return (
    <span className="inline-flex shrink-0 items-center gap-1.5" style={style}>
      <meter
        className="sr-only"
        aria-label={label}
        min={0}
        max={100}
        value={clamp(fillPercent)}
        aria-valuetext={`${formatShare(fillPercent / 100)} of the context window`}
      />
      <span aria-hidden="true" className="relative h-1.5 w-14 overflow-hidden bg-bg-3">
        <span
          className={cn(
            "absolute inset-y-0 left-0 w-(--fill)",
            isNearFull ? "bg-warning" : "bg-neutral-2",
          )}
        />
      </span>
      <span
        aria-hidden="true"
        className={cn(
          "w-8 text-right text-xs tabular-nums",
          isNearFull ? "text-warning" : "text-foreground",
        )}
      >
        {formatShare(fillPercent / 100)}
      </span>
    </span>
  );
}
