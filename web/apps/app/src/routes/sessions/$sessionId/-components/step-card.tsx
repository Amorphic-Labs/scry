import { formatDuration } from "#/components/charts/format";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { stepDurationText } from "./session-steps";
import type { StepTiming } from "./session-steps";

interface StepCardProps {
  name: string;
  /** A model call's raw model id; null for any other step. */
  model?: string | null;
  timing: StepTiming;
  originMs: number;
  isFailed: boolean;
}

/**
 * A step's exact times in a `PointerCard`: its name, its offset from `originMs` and its duration,
 * and whether it failed.
 */
export function StepCard({ name, model = null, timing, originMs, isFailed }: StepCardProps) {
  return (
    <>
      <CardTitle>{name}</CardTitle>
      {model !== null && <CardRow name="Model">{model}</CardRow>}
      <CardRow name={timing.anchor === "completion" ? "Completed" : "Start"}>
        +{formatDuration(timing.atMs - originMs)}
      </CardRow>
      <CardRow name="Duration">{stepDurationText(timing, formatDuration)}</CardRow>
      {isFailed && (
        <CardRow name="Status">
          <span className="text-critical">Failed</span>
        </CardRow>
      )}
    </>
  );
}
