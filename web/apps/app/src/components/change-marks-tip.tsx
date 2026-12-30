import { Button } from "#/components/ui/button";
import { WarningTip } from "#/components/ui/info-tip";
import type { ChangeMarksCaveat } from "#/lib/change-marks";

interface ChangeMarksTipProps {
  caveat: ChangeMarksCaveat | null;
}

/** A hero chart's warning when its change marks are incomplete; nothing when they are whole. */
export function ChangeMarksTip({ caveat }: ChangeMarksTipProps) {
  if (caveat === null) return null;
  switch (caveat.status) {
    case "failed":
      return (
        <WarningTip
          message={`The change markers couldn't load (${caveat.failure.message}), so the chart marks no version or model changes.`}
          action={
            <Button size="xs" onClick={caveat.failure.onRetry}>
              Retry
            </Button>
          }
        />
      );
    case "truncated":
      return (
        <WarningTip
          message={`The range holds more version and model changes than the chart marks, so it marks the latest ${caveat.markedCount}.`}
        />
      );
    default: {
      const unknown: never = caveat;
      throw new Error(`cannot warn of change marks ${JSON.stringify(unknown)}`);
    }
  }
}
