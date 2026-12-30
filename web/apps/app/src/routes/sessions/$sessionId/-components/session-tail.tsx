import type { TimelineStepOutput } from "@scry/api/model";
import { useHotkey } from "@tanstack/react-hotkeys";
import { cn } from "cn";
import ArrowDownIcon from "lucide-react/icons/arrow-down";
import PauseIcon from "lucide-react/icons/pause";
import PlayIcon from "lucide-react/icons/play";
import { useLayoutEffect, useRef, useState } from "react";
import type { CSSProperties, Dispatch, SetStateAction } from "react";
import {
  NO_VALUE,
  countOf,
  formatClockSeconds,
  formatClockTime,
  formatCompactDuration,
} from "#/components/charts/format";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import { Button } from "#/components/ui/button";
import { Skeleton } from "#/components/ui/skeleton";
import { Panel } from "#/components/ui/panel";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { momentText } from "#/routes/sessions/-components/session-time";
import { CardRow, CardTitle, PointerCard, cardAnchorAt } from "#/components/ui/hover-card";
import type { CardAnchor } from "#/components/ui/hover-card";
import { useRowWindow } from "./row-window";
import { STREAM_ROW_PX, streamRowClass } from "./stream-row";
import { wholeTimelineState, wholeTimelineSteps } from "./session-queries";
import type { TimelineQuery } from "./session-queries";
import {
  STEP_FILTER_LABELS,
  firstModelColor,
  stepTiming,
  stepLabel,
  stepName,
} from "./session-steps";
import type { Span, StepContext, StepFilter } from "./session-steps";
import {
  TAIL_FILTERS,
  activityBuckets,
  bucketLengthMs,
  bucketTotal,
  stepKindName,
  stepLine,
  tailSteps,
} from "./tail-steps";
import { TruncatedText } from "#/components/ui/truncated-text";
import { useAppearance } from "#/lib/appearance";
import { useSpendBasis } from "#/lib/billing";

// The log's virtual measurements and rendered rows share the stream rows' height.
const ROW_HEIGHT_PX = STREAM_ROW_PX;

// How many stretches the activity strip counts the session's steps into.
const STRIP_BUCKETS = 60;

// How near the list's bottom, in pixels, still counts as following it.
const LIVE_EDGE_PX = 40;

interface SessionTailProps {
  timeline: TimelineQuery;
  context: StepContext;
  /** Until when a step with no recorded end runs; null while the session isn't running (`stepEndMs`). */
  runningUntilMs: number | null;
  /** When the session ended, as the API writes it; null when it has no end recorded. */
  endedAt: string | null;
  /** The session's last activity, as the API writes it; null when none is recorded. */
  lastActiveAt: string | null;
  /** When the page read the session's facts, in milliseconds. */
  readAtMs: number;
  /** Opens a step in the Timeline tab. */
  onOpenStep: (stepId: string) => void;
}

interface FillStyle extends CSSProperties {
  /** The color a model call takes: its model's. */
  "--fill": string;
}

/**
 * The session's steps as a log, the newest last, on rows TanStack Virtual draws, with an activity
 * strip over them. A running session's list grows as the page reads it again, following its end
 * unless the reader scrolls up or pauses it. A session that isn't running shows its steps and no
 * live state.
 */
export function SessionTail(props: SessionTailProps) {
  const [filter, setFilter] = useState<StepFilter>("all");
  // A pause belongs to one run of the session, so the panel starts again, unpaused, when the
  // session ends or runs again.
  return (
    <TailPanel
      key={String(props.runningUntilMs !== null)}
      {...props}
      filter={filter}
      onFilterChange={setFilter}
    />
  );
}

interface TailPanelProps extends SessionTailProps {
  filter: StepFilter;
  onFilterChange: Dispatch<SetStateAction<StepFilter>>;
}

function TailPanel({
  timeline,
  context,
  runningUntilMs,
  endedAt,
  lastActiveAt,
  readAtMs,
  onOpenStep,
  filter,
  onFilterChange,
}: TailPanelProps) {
  // The newest start the list shows once paused, so later steps are held back; null when live.
  const [pausedAtMs, setPausedAtMs] = useState<number | null>(null);
  const isRunning = runningUntilMs !== null;
  // Space is a single-key shortcut, so the Appearance switch stops it as it stops the rest; the
  // hotkey's own `enabled` replaces the provider's default that carries the switch, so it repeats it.
  const { hasSingleKeyShortcuts } = useAppearance();

  const steps = wholeTimelineSteps(timeline);
  const allSteps = steps === undefined ? [] : tailSteps(steps, "all");
  const kept = steps === undefined ? [] : tailSteps(steps, filter);
  const listed =
    pausedAtMs === null ? kept : kept.filter((step) => Date.parse(step.start) <= pausedAtMs);
  const togglePause = () => setPausedAtMs(pausedAtMs === null ? newestStartMs(allSteps) : null);
  useHotkey(
    "Space",
    (event) => {
      if (event.defaultPrevented) return;
      const target = document.activeElement;
      if (
        target instanceof HTMLElement &&
        target.closest(
          'button, a, input, textarea, select, [contenteditable="true"], [role="dialog"], [role="menu"]',
        ) !== null
      )
        return;
      togglePause();
      event.preventDefault();
    },
    {
      enabled: isRunning && hasSingleKeyShortcuts,
      preventDefault: false,
      meta: { name: "Pause or resume live tail" },
    },
  );

  const sub = tailSub({
    phase: tailPhase({ isRunning, isPaused: pausedAtMs !== null }),
    endedAt,
    lastActiveAt,
    readAtMs,
    heldCount: kept.length - listed.length,
  });
  return (
    <Panel
      title="Events"
      layout="fill"
      {...(sub === undefined ? {} : { sub })}
      body="flush"
      state={wholeTimelineState(timeline)}
      skeleton={<TailSkeleton />}
      actions={
        <div className="flex flex-wrap items-center gap-2">
          <ToggleGroup
            variant="segmented"
            aria-label="Show"
            value={[filter]}
            onValueChange={([pressed]) => {
              const next = TAIL_FILTERS.find((candidate) => candidate === pressed);
              if (next !== undefined) onFilterChange(next);
            }}
          >
            {TAIL_FILTERS.map((option) => (
              <ToggleGroupItem key={option} value={option}>
                {STEP_FILTER_LABELS[option]}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
          {isRunning && (
            <Button
              onClick={togglePause}
              aria-keyshortcuts={hasSingleKeyShortcuts ? "Space" : undefined}
            >
              {pausedAtMs === null ? (
                <PauseIcon aria-hidden="true" data-icon="inline-start" />
              ) : (
                <PlayIcon aria-hidden="true" data-icon="inline-start" />
              )}
              {pausedAtMs === null ? "Pause" : "Resume"}
            </Button>
          )}
        </div>
      }
    >
      {steps !== undefined && (
        // A new filter lists other steps, so the list starts again at its end.
        <TailLog
          key={filter}
          allSteps={allSteps}
          listed={listed}
          context={context}
          runningUntilMs={runningUntilMs}
          onOpenStep={onOpenStep}
        />
      )}
    </Panel>
  );
}

interface TailLogProps {
  /** Every step the tail lists, which the activity strip counts. */
  allSteps: readonly TimelineStepOutput[];
  /** The steps the list shows, the newest last. */
  listed: readonly TimelineStepOutput[];
  context: StepContext;
  runningUntilMs: number | null;
  onOpenStep: (stepId: string) => void;
}

interface LogStyle extends FillStyle {
  /** The list's height: every row's, though only those in view are drawn. */
  "--total": string;
}

/**
 * The activity strip over the list of `listed` steps. The list follows its end: it shows the
 * newest step when it opens and as steps arrive, until the reader scrolls up, when "Jump to live"
 * returns.
 */
function TailLog({ allSteps, listed, context, runningUntilMs, onOpenStep }: TailLogProps) {
  // How many steps the list held when the reader scrolled up from its end; null while at the end.
  const [listedCountWhenLeftEnd, setListedCountWhenLeftEnd] = useState<number | null>(null);
  const scrollRef = useRef<HTMLElement>(null);
  const rowWindow = useRowWindow(listed.length, scrollRef, ROW_HEIGHT_PX);
  // Model calls take their model's creator colour, as the waterfall draws them.
  const theme = useChartTheme();
  const modelColor = firstModelColor(allSteps, theme);
  const logStyle: LogStyle = {
    "--total": `${String(rowWindow.totalSize)}px`,
    "--fill": modelColor,
  };
  const firstStep = allSteps[0];
  const lastStep = allSteps.at(-1);
  const span =
    firstStep === undefined || lastStep === undefined
      ? null
      : { startMs: Date.parse(firstStep.start), endMs: Date.parse(lastStep.start) };
  const unseenCount =
    listedCountWhenLeftEnd === null ? 0 : Math.max(0, listed.length - listedCountWhenLeftEnd);

  useLayoutEffect(() => {
    if (listedCountWhenLeftEnd === null && listed.length > 0)
      rowWindow.scrollToIndex(listed.length - 1);
  }, [listed.length, listedCountWhenLeftEnd, rowWindow]);

  const handleScroll = () => {
    const box = scrollRef.current;
    if (box === null) return;
    const isAtEnd = box.scrollHeight - box.scrollTop - box.clientHeight < LIVE_EDGE_PX;
    setListedCountWhenLeftEnd((previous) => (isAtEnd ? null : (previous ?? listed.length)));
  };

  return (
    <>
      {span !== null && <ActivityStrip steps={allSteps} span={span} style={logStyle} />}
      {/* The list's focus frame stays put while it scrolls. */}
      <div className="focus-frame relative min-h-0 flex-1">
        <section
          data-scroll-frame
          data-tab-scroll
          ref={scrollRef}
          aria-label="Live tail events"
          // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a scrolling region must take focus to scroll by keyboard
          tabIndex={0}
          onScroll={handleScroll}
          className="relative h-full overflow-auto pb-1"
        >
          {listed.length === 0 ? (
            <p className="px-5 py-6 text-center text-muted-foreground">
              No event matches this filter
            </p>
          ) : (
            <ul aria-label="Events" style={logStyle} className="relative h-(--total) w-full">
              {rowWindow.items.map((item) => {
                const step = listed[item.index];
                if (step === undefined) return null;
                return (
                  <TailRow
                    key={step.id}
                    step={step}
                    offsetPx={item.start}
                    posInSet={item.index + 1}
                    setSize={listed.length}
                    context={context}
                    runningUntilMs={runningUntilMs}
                    onOpenStep={onOpenStep}
                  />
                );
              })}
            </ul>
          )}
        </section>
        {listedCountWhenLeftEnd !== null && (
          <Button
            variant="floating"
            size="sm"
            className="absolute bottom-4 left-1/2 -translate-x-1/2"
            onClick={() => {
              rowWindow.scrollToIndex(listed.length - 1);
              setListedCountWhenLeftEnd(null);
            }}
          >
            <ArrowDownIcon aria-hidden="true" data-icon="inline-start" />
            {unseenCount > 0 && `${String(unseenCount)} new · `}Jump to live
          </Button>
        )}
      </div>
    </>
  );
}

type TailPhase = "running" | "paused" | "ended";

/** Where the tail stands: paused (only a running session pauses), running, or ended. */
function tailPhase({ isRunning, isPaused }: { isRunning: boolean; isPaused: boolean }): TailPhase {
  if (isPaused) return "paused";
  return isRunning ? "running" : "ended";
}

/** The panel's sub line: what the list does while the session runs and while paused, or how it ended. */
function tailSub({
  phase,
  endedAt,
  lastActiveAt,
  readAtMs,
  heldCount,
}: {
  phase: TailPhase;
  endedAt: string | null;
  lastActiveAt: string | null;
  readAtMs: number;
  heldCount: number;
}): string | undefined {
  if (phase === "paused") return `paused, ${countOf(heldCount, "newer event")} held back`;
  if (phase === "running") return "live";
  if (endedAt === null) {
    return lastActiveAt === null
      ? undefined
      : `last active ${momentText(Date.parse(lastActiveAt), readAtMs)}`;
  }
  return `ended ${momentText(Date.parse(endedAt), readAtMs)}`;
}

/** When the newest of `steps` started; 0 for none, which holds back every step that follows. */
function newestStartMs(steps: readonly TimelineStepOutput[]): number {
  const newest = steps.at(-1);
  return newest === undefined ? 0 : Date.parse(newest.start);
}

interface TailRowProps {
  step: TimelineStepOutput;
  /** Where the row sits in the scrolled list, in pixels. */
  offsetPx: number;
  /** Its place in the whole list from 1, and the list's length, though only some rows mount. */
  posInSet: number;
  setSize: number;
  context: StepContext;
  runningUntilMs: number | null;
  onOpenStep: (stepId: string) => void;
}

interface RowStyle extends CSSProperties {
  "--offset": string;
}

function TailRow({
  step,
  offsetPx,
  posInSet,
  setSize,
  context,
  runningUntilMs,
  onOpenStep,
}: TailRowProps) {
  const isFailed = step.status === "error";
  const basis = useSpendBasis();
  const startMs = Date.parse(step.start);
  const style: RowStyle = { "--offset": `${String(offsetPx)}px` };
  return (
    <li
      aria-setsize={setSize}
      aria-posinset={posInSet}
      style={style}
      className="absolute inset-x-0 top-(--offset) h-7"
    >
      <button
        type="button"
        data-slot="stream-row"
        onClick={() => {
          onOpenStep(step.id);
        }}
        className={cn(
          streamRowClass({ isFailed }),
          "grid w-full grid-cols-session-tail-row gap-4 px-5 text-left focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring max-[1100px]:grid-cols-session-tail-phone",
          isFailed && "text-critical",
        )}
      >
        <span className="text-muted-foreground tabular-nums">{formatClockSeconds(startMs)}</span>
        <span className="flex items-center gap-2 text-muted-foreground max-[1100px]:hidden">
          <i aria-hidden="true" className={cn("size-1.5 shrink-0", dotClass(step))} />
          {stepKindName(step)}
        </span>
        {/* Mono for the names and commands a step carries, never for its figures; the step's full
            name in the shared tooltip, where the label shortens it. */}
        <TruncatedText
          {...(stepName(step, context) === stepLabel(step, context)
            ? {}
            : { tip: stepName(step, context) })}
          className={cn(
            "max-[1100px]:hidden",
            step.detail.kind !== "llm_call" && step.detail.kind !== "compaction" && "font-mono",
          )}
        >
          {stepLabel(step, context)}
        </TruncatedText>
        <span
          className={cn(
            "min-w-0 flex-1 truncate",
            step.detail.kind !== "llm_call" && step.detail.kind !== "compaction" && "font-mono",
            isFailed && "text-critical",
          )}
        >
          {stepLine(step, context, basis)}
        </span>
        <span className="text-right tabular-nums">{durationText(step, runningUntilMs)}</span>
      </button>
    </li>
  );
}

/** A step's duration, "…" while it runs, a dash when its duration is unknown. */
function durationText(step: TimelineStepOutput, runningUntilMs: number | null): string {
  if (step.end === null && runningUntilMs !== null) return "…";
  const { durationMs } = stepTiming(step, runningUntilMs);
  return durationMs === null ? NO_VALUE : formatCompactDuration(durationMs);
}

/** A step's dot: failed in `critical`, denied in `warning`, a model call in its model's creator colour. */
function dotClass(step: TimelineStepOutput): string {
  if (step.status === "error") return "bg-critical";
  if (step.status === "denied") return "bg-warning";
  return step.detail.kind === "llm_call" ? "bg-(--fill)" : "bg-fg-3";
}

/**
 * The tail while the steps load, at the loaded layout: the activity strip's 36px of bars and its
 * time line, then 32px event rows, each its time, kind, name and detail on the loaded columns.
 */
function TailSkeleton() {
  return (
    <div aria-hidden="true">
      <div className="px-5 py-(--section-head-gap)">
        <Skeleton className="h-9 w-full" />
        <div className="mt-1 flex h-4 items-center justify-between">
          <Skeleton className="h-2.5 w-8" />
          <Skeleton className="h-2.5 w-8" />
        </div>
      </div>
      {([28, 20, 36, 16, 28, 24] as const).map((width, index) => (
        <div key={`row-${String(index)}`} className="flex h-8 items-center gap-6 px-5">
          <Skeleton className="h-3 w-12" />
          <Skeleton className="h-3 w-10" />
          <Skeleton className="h-3" width={width} />
          <Skeleton className="ml-auto h-3 w-8" />
        </div>
      ))}
    </div>
  );
}

interface ActivityStripProps {
  steps: readonly TimelineStepOutput[];
  /** From the first step's start to the last's. */
  span: Span;
  /** Carries the model color the strip's model segments take. */
  style: FillStyle;
}

interface SegmentStyle extends CSSProperties {
  "--share": string;
}

/** Model calls, other steps and failures counted into equal stretches of the session, as bars. */
function ActivityStrip({ steps, span, style }: ActivityStripProps) {
  const buckets = activityBuckets(steps, span, STRIP_BUCKETS);
  const tallest = Math.max(1, ...buckets.map(bucketTotal));
  // The bucket under the pointer, lit, with its exact counts beside the pointer.
  const [tip, setTip] = useState<{ index: number; anchor: CardAnchor } | null>(null);
  const tipBucket = tip === null ? undefined : buckets[tip.index];
  return (
    <div className="shrink-0 px-5 py-(--section-head-gap)">
      <div
        aria-hidden="true"
        style={style}
        // 4px of headroom over the tallest bar.
        className="grid h-9 auto-cols-fr grid-flow-col items-end gap-px pt-1"
        onPointerLeave={() => setTip(null)}
      >
        {buckets.map((bucket, index) => (
          <span
            key={bucket.startMs}
            className={cn("flex h-full flex-col-reverse", tip?.index === index && "bg-accent")}
            onPointerEnter={(event) =>
              setTip({ index, anchor: cardAnchorAt(event.clientX, event.clientY) })
            }
          >
            <Segment share={bucket.modelCount / tallest} className="bg-(--fill)" />
            <Segment share={bucket.otherCount / tallest} className="bg-fg-3" />
            <Segment share={bucket.failedCount / tallest} className="bg-critical" />
          </span>
        ))}
      </div>
      {tip !== null && tipBucket !== undefined && (
        <PointerCard anchor={tip.anchor} onDismiss={() => setTip(null)}>
          <CardTitle>From {formatClockSeconds(tipBucket.startMs)}</CardTitle>
          <CardRow name="Model calls">{tipBucket.modelCount}</CardRow>
          <CardRow name="Other steps">{tipBucket.otherCount}</CardRow>
          {tipBucket.failedCount > 0 && <CardRow name="Failed">{tipBucket.failedCount}</CardRow>}
        </PointerCard>
      )}
      <p className="mt-1 flex justify-between text-2xs text-muted-foreground tabular-nums">
        <span>{formatClockTime(span.startMs)}</span>
        {/* A span of no length, such as one step's, has no bucket length to name. */}
        {span.endMs > span.startMs && (
          <span>
            {STRIP_BUCKETS} buckets of {formatCompactDuration(bucketLengthMs(span, STRIP_BUCKETS))}
          </span>
        )}
        <span>{formatClockTime(span.endMs)}</span>
      </p>
      <p className="sr-only">
        {countOf(steps.length, "step")} between {formatClockSeconds(span.startMs)} and{" "}
        {formatClockSeconds(span.endMs)}
      </p>
    </div>
  );
}

/** One kind's share of a bucket's column, as tall as its share of the tallest bucket. */
function Segment({ share, className }: { share: number; className: string }) {
  if (share === 0) return null;
  const style: SegmentStyle = { "--share": `${String(share * 100)}%` };
  return <i style={style} className={cn("h-(--share) min-h-px", className)} />;
}
