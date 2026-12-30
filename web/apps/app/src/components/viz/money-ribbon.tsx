import { cn } from "cn";
import { useState } from "react";
import type { CSSProperties } from "react";
import { formatShare } from "#/components/charts/format";
import { compactMoneyText } from "#/lib/billing";
import type { MoneyKind } from "#/lib/billing";

/** One part of a spend the ribbon draws. */
export interface MoneyRibbonSegment {
  /** Unique among the segments. */
  readonly key: string;
  readonly label: string;
  /** In dollars. */
  readonly amount: number;
  /** `muted` draws a remainder, such as "Other", in the faintest grey. */
  readonly tone?: "muted";
}

interface MoneyRibbonProps {
  /** What the parts split the spend by, such as "By agent", named before the bar. */
  label?: string;
  /** The parts of one spend, in the order they draw, left to right. */
  segments: readonly MoneyRibbonSegment[];
  /** The kind of money the spend is, whose prefix each amount carries (`MONEY_SYMBOLS`). */
  moneyKind: MoneyKind;
}

/** A segment's amount, which its `flex-(--part-size)` class reads. */
interface PartStyle extends CSSProperties {
  "--part-size": number;
}

// Static class strings, so Tailwind sees every one: the neutral ramp, so a split never reuses a series
// colour. The largest part starts mid-ramp; the strongest step, which reads as the monochrome
// harness mark, goes to the fourth part.
const STEPS = ["bg-neutral-2", "bg-neutral-3", "bg-neutral-4", "bg-neutral-1"] as const;

function stepClass(index: number, tone: MoneyRibbonSegment["tone"]): string {
  if (tone === "muted") return "bg-fg-3";
  return STEPS[Math.min(index, STEPS.length - 1)] ?? "bg-fg-3";
}

/**
 * One spend as a single 100% bar of its parts, each part's amount and share listed under it, which
 * is also the bar's text.
 */
export function MoneyRibbon({ label, segments, moneyKind }: MoneyRibbonProps) {
  // The part whose key the pointer is on; the bar dims the others, so the key finds its part.
  const [focused, setFocused] = useState<string | null>(null);
  const dim = (key: string) => focused !== null && focused !== key && "opacity-30";
  const total = segments.reduce((sum, segment) => sum + Math.max(0, segment.amount), 0);
  const shareOf = (amount: number) => (total > 0 ? Math.max(0, amount) / total : 0);
  return (
    <figure className="flex flex-col gap-2">
      {label !== undefined && <span className="text-xs text-muted-foreground">{label}</span>}
      <div aria-hidden="true" className="flex h-3 gap-px overflow-hidden">
        {segments.map((segment, index) => {
          const style: PartStyle = { "--part-size": Math.max(0, segment.amount) };
          return (
            <div
              key={segment.key}
              className={cn(
                "min-w-0 flex-(--part-size)",
                stepClass(index, segment.tone),
                dim(segment.key),
              )}
              style={style}
            />
          );
        })}
      </div>
      <figcaption>
        <ul className="flex flex-wrap gap-x-5 gap-y-1 text-xs">
          {segments.map((segment, index) => (
            <li
              key={segment.key}
              className="flex items-center gap-1.5"
              onPointerEnter={() => setFocused(segment.key)}
              onPointerLeave={() => setFocused(null)}
            >
              <span
                aria-hidden="true"
                className={cn("size-2 shrink-0", stepClass(index, segment.tone))}
              />
              <span className="text-muted-foreground">{segment.label}</span>
              <span className="tabular-nums">{compactMoneyText(moneyKind, segment.amount)}</span>
              <span className="text-muted-foreground tabular-nums">
                {formatShare(shareOf(segment.amount))}
              </span>
            </li>
          ))}
        </ul>
      </figcaption>
    </figure>
  );
}
