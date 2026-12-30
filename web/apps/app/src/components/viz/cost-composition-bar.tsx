import type { CSSProperties } from "react";
import { formatCompactMoney } from "#/components/charts/format";

interface CostCompositionBarProps {
  /** The session's own spend, in dollars. */
  own: number;
  /** Its child sessions' spend, in dollars. */
  children: number;
}

/** Each part's size, which its `flex-(--part-size)` class reads. */
interface PartStyle extends CSSProperties {
  "--part-size": number;
}

/** A session tree's spend as one bar: the root's own part, then its children's, in their span colors. */
export function CostCompositionBar({ own, children }: CostCompositionBarProps) {
  const ownStyle: PartStyle = { "--part-size": Math.max(0, own) };
  const childrenStyle: PartStyle = { "--part-size": Math.max(0, children) };
  return (
    <span className="flex h-2 w-full gap-px overflow-hidden">
      <span className="sr-only">
        Own {formatCompactMoney(own)}, child sessions {formatCompactMoney(children)}
      </span>
      <span
        aria-hidden="true"
        className="min-w-0 flex-(--part-size) bg-neutral-2"
        style={ownStyle}
      />
      <span
        aria-hidden="true"
        className="min-w-0 flex-(--part-size) bg-neutral-4"
        style={childrenStyle}
      />
    </span>
  );
}
