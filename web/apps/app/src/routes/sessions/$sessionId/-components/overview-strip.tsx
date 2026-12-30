import type { TimelineStepOutput } from "@scry/api/model";
import { cn } from "cn";
import { formatDuration, formatValue } from "#/components/charts/format";
import { useState } from "react";
import type { CSSProperties, MouseEvent } from "react";
import { useTimeCursorSelect } from "#/lib/time-cursor";
import { PointerCard, cardAnchorAt } from "#/components/ui/hover-card";
import type { CardAnchor } from "#/components/ui/hover-card";
import { seriesColor } from "#/components/charts/palette";
import type { ChartTheme } from "#/components/charts/palette";
import { callModel, stepTiming } from "./session-steps";
import type { Span } from "./session-steps";
import { StepCard } from "./step-card";
import { stepBarClass } from "./step-icon";
import { LABEL_COLUMN, LANE_COLUMN, percent } from "./timeline-lane";
import type { LaneStyle } from "./timeline-lane";
import { OVERVIEW_COLUMNS, laneRuns, stepAt } from "./timeline-overview";
import type { LaneFill } from "./timeline-overview";

interface RunStyle extends CSSProperties {
  "--start": string;
  "--width": string;
  /** A model call's model color; empty where the run's class colors it. */
  "--fill": string;
}

/** What `step` draws in on the strip: a model call its model's creator colour, any other step its bar's class. */
function stepFill(step: TimelineStepOutput, theme: ChartTheme): LaneFill {
  const { detail } = step;
  return detail.kind === "llm_call" && step.status !== "error" && step.status !== "denied"
    ? { className: "bg-(--fill)", color: seriesColor("model", callModel(detail) ?? "", 0, theme) }
    : { className: stepBarClass(step), color: "" };
}

interface OverviewStripProps {
  /** Each lane's steps, the top of the tree first (`overviewLanes`). */
  lanes: ReadonlyArray<readonly TimelineStepOutput[]>;
  span: Span;
  runningUntilMs: number | null;
  /** Where the selected step starts, as a fraction of the span; null without a selection. */
  selectedAt: number | null;
  theme: ChartTheme;
  /** Jumps to the step a click on its lane lands on. */
  onJump: (step: TimelineStepOutput) => void;
  /** A step's name, as the waterfall's row shows it, for the hover tip. */
  label: (step: TimelineStepOutput) => string;
}

/**
 * The whole session at a glance over the waterfall: one lane per depth of the tree, each step drawn
 * where it sits in time, and the selected step's place marked. A click on a lane selects the step of
 * that lane under it; the waterfall's keys reach every step, so the strip is a pointer's shortcut.
 */
export function OverviewStrip({
  lanes,
  span,
  runningUntilMs,
  selectedAt,
  theme,
  onJump,
  label,
}: OverviewStripProps) {
  /** The step of the lane under the pointer at its place in time. */
  const stepUnder = (event: MouseEvent<HTMLDivElement>): TimelineStepOutput | undefined => {
    if (!(event.target instanceof Element)) return undefined;
    const lane = event.target.closest<HTMLElement>("[data-lane]");
    const steps = lanes[Number(lane?.dataset["lane"])];
    if (lane === null || steps === undefined) return undefined;
    const box = lane.getBoundingClientRect();
    const fraction = (event.clientX - box.left) / Math.max(1, box.width);
    const atMs = span.startMs + fraction * (span.endMs - span.startMs);
    return stepAt(steps, span, atMs, runningUntilMs);
  };
  const handleClick = (event: MouseEvent<HTMLDivElement>) => {
    const step = stepUnder(event);
    if (step !== undefined) onJump(step);
  };
  // The hovered step's exact times, while the shared cursor shows (it clears on every exit).
  const [tip, setTip] = useState<{ step: TimelineStepOutput; anchor: CardAnchor } | null>(null);
  // Re-renders only when the cursor shows or clears, never on a move.
  const isCursorShown = useTimeCursorSelect((cursor) => cursor !== null);
  const spanCount = lanes.reduce((total, lane) => total + lane.length, 0);
  const selectedStyle: LaneStyle | null =
    selectedAt === null ? null : { "--at": percent(selectedAt) };
  return (
    <div className="flex py-2 text-xs text-muted-foreground">
      <span className={cn(LABEL_COLUMN, "items-center px-5 text-xs/5 max-[1100px]:hidden")}>
        <span>
          <b className="font-medium text-foreground">{formatValue(spanCount, "count")}</b>{" "}
          {spanCount === 1 ? "span" : "spans"}{" "}
          {span.startMs === span.endMs ? (
            "at one timestamp"
          ) : (
            <>
              over{" "}
              <b className="font-medium text-foreground">
                {formatDuration(span.endMs - span.startMs)}
              </b>
            </>
          )}
        </span>
      </span>
      {/* A pointer's shortcut: the waterfall's own keys reach every step it can select. */}
      <div
        aria-hidden="true"
        className={cn(LANE_COLUMN, "flex flex-col gap-0.5 max-[1100px]:ml-5")}
        onClick={handleClick}
        onPointerMove={(event) => {
          const step = stepUnder(event);
          setTip(
            step === undefined
              ? null
              : { step, anchor: cardAnchorAt(event.clientX, event.clientY) },
          );
        }}
        onPointerLeave={() => setTip(null)}
      >
        {lanes.map((steps, index) => (
          // oxlint-disable-next-line react/no-array-index-key -- a lane is its depth, which never reorders
          <div key={index} data-lane={index} className="relative h-1.5 cursor-pointer">
            {laneRuns(steps, span, runningUntilMs, (step) => stepFill(step, theme)).map((run) => {
              const style: RunStyle = {
                "--start": percent(run.start / OVERVIEW_COLUMNS),
                "--width": percent((run.end - run.start) / OVERVIEW_COLUMNS),
                "--fill": run.fill.color,
              };
              return (
                <i
                  key={run.start}
                  style={style}
                  className={cn(
                    "absolute inset-y-0 left-(--start) w-(--width)",
                    run.fill.className,
                  )}
                />
              );
            })}
          </div>
        ))}
        {selectedStyle !== null && (
          // The mark lets a click through to the lane under it.
          <i
            style={selectedStyle}
            className="pointer-events-none absolute -inset-y-1 left-(--at) w-px bg-foreground"
          />
        )}
        {tip !== null && isCursorShown && (
          <PointerCard anchor={tip.anchor} onDismiss={() => setTip(null)}>
            <StepCard
              name={label(tip.step)}
              timing={stepTiming(tip.step, runningUntilMs)}
              originMs={span.startMs}
              isFailed={tip.step.status === "error"}
            />
          </PointerCard>
        )}
      </div>
    </div>
  );
}
