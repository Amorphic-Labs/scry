import { harnessLabel, isHarness } from "#/lib/harness";
import { HarnessLogo } from "./harness-logo";

interface HarnessMarkProps {
  /** The harness as the API names it, or null when no harness is recorded. */
  harness: string | null;
}

/**
 * A harness ahead of the text it qualifies: its logo, with its name for screen readers only, or
 * its name, muted, for a harness scry has no logo for.
 */
export function HarnessMark({ harness }: HarnessMarkProps) {
  const name = harnessLabel(harness);
  if (harness === null || !isHarness(harness)) {
    return <span className="shrink-0 text-xs text-muted-foreground">{name}</span>;
  }
  return (
    <>
      <HarnessLogo harness={harness} />
      <span className="sr-only">{name}: </span>
    </>
  );
}
