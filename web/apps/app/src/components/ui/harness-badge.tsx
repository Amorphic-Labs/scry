import { cn } from "cn";
import { HARNESS_NAMES } from "#/lib/harness";
import type { Harness } from "#/lib/harness";
import { HarnessLogo } from "./harness-logo";

interface HarnessBadgeProps {
  /** The harness to name. */
  harness: Harness;
  className?: string;
}

/**
 * A harness's logo followed by its name, such as "Claude Code". The name sits on the line's
 * baseline, so in a table row it lines up with the numbers beside it; the logo centres on it.
 */
export function HarnessBadge({ harness, className }: HarnessBadgeProps) {
  // The name stays in the text color (web/DESIGN.md "Colour").
  return (
    <span className={cn("inline-flex items-baseline gap-1.5 whitespace-nowrap", className)}>
      <HarnessLogo harness={harness} className="self-center" />
      {HARNESS_NAMES[harness]}
    </span>
  );
}
