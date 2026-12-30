import { Button } from "#/components/ui/button";
import { WarningTip } from "#/components/ui/info-tip";

/** A failed read whose last good data still shows, as `failureOf` and `failedPanel` give one. */
interface RefreshFailure {
  readonly message: string;
  readonly lastGoodTime: string | null;
  readonly onRetry: () => void;
}

/**
 * A failed refresh under data still shown, as the caveat it is (web/DESIGN.md "Hover cards"): the
 * warning icon after a title or label, its card saying what failed, how old the data is, and Retry.
 * `means` adds what the failure means for the figures, such as "a failed last run reads OK".
 */
export function RefreshWarning({ failure, means }: { failure: RefreshFailure; means?: string }) {
  const age = failure.lastGoodTime === null ? "" : ` These show data from ${failure.lastGoodTime}.`;
  return (
    <WarningTip
      message={`${failure.message}${age}${means === undefined ? "" : ` ${means}`}`}
      action={
        <Button size="sm" className="mt-1.5" onClick={failure.onRetry}>
          Retry
        </Button>
      }
    />
  );
}
