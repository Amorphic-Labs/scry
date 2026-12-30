import { Button } from "#/components/ui/button";

interface ReadFailureProps {
  /** What failed to load, at the start of a sentence. */
  subject: string;
  isPartial: boolean;
  onRetry: () => void;
}

/** A read that failed, with a retry; `isPartial` when the messages loaded before it still show. */
export function ReadFailure({ subject, isPartial, onRetry }: ReadFailureProps) {
  return (
    <p role="alert" className="px-5 py-3 text-xs text-critical">
      {subject} failed to load{isPartial ? "; showing messages already loaded" : ""}.{" "}
      <Button size="xs" onClick={onRetry}>
        Retry
      </Button>
    </p>
  );
}
