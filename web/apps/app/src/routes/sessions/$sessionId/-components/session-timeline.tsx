import { displayTag } from "#/lib/display-tag";
import type { SessionSummaryOutput, TimelineStepOutput, TokenCountsOutput } from "@scry/api/model";
import { Link } from "@tanstack/react-router";
import { useHotkey } from "@tanstack/react-hotkeys";
import { cn } from "cn";
import type {
  ComponentProps,
  CSSProperties,
  Dispatch,
  KeyboardEvent,
  MouseEvent,
  ReactNode,
  SetStateAction,
  PointerEvent,
  Ref,
} from "react";
import BanIcon from "lucide-react/icons/ban";
import CpuIcon from "lucide-react/icons/cpu";
import ChevronUpIcon from "lucide-react/icons/chevron-up";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import CopyIcon from "lucide-react/icons/copy";
import XIcon from "lucide-react/icons/x";
import ChevronsDownUpIcon from "lucide-react/icons/chevrons-down-up";
import ChevronsUpDownIcon from "lucide-react/icons/chevrons-up-down";
import CircleXIcon from "lucide-react/icons/circle-x";
import SquareTerminalIcon from "lucide-react/icons/square-terminal";
import SearchIcon from "lucide-react/icons/search";
import {
  useCallback,
  useId,
  useEffectEvent,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  Fragment,
} from "react";
import { FlameGraph, useFlameZoom } from "./flame-graph";
import type { FlameFrame } from "./flame-graph";
import { OverviewStrip } from "./overview-strip";
import { StepCard } from "./step-card";
import { PointerReadout } from "./pointer-readout";
import { TimeRuler } from "#/components/trace/time-ruler";
import { CursorLine } from "#/components/trace/time-track";
import { useAppearance } from "#/lib/appearance";
import { useBoxWidth } from "#/lib/box-width";
import { useIsPhone } from "#/lib/breakpoints";
import { HEAT_BG, quantileHeat } from "#/lib/heat";
import { setTimeCursor } from "#/lib/time-cursor";
import { modelName } from "#/lib/model-name";
import {
  NO_VALUE,
  countOf,
  formatClockSeconds,
  formatCompactDuration,
  formatDuration,
  formatSentenceDuration,
  formatShare,
  formatValue,
} from "#/components/charts/format";
import { timeTickValues } from "#/components/charts/options";
import { seriesColor } from "#/components/charts/palette";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import { Badge } from "#/components/ui/badge";
import { Button } from "#/components/ui/button";
import type { Fact } from "#/components/ui/fact-grid";
import { InputGroup, InputGroupAddon, InputGroupInput } from "#/components/ui/input-group";
import { Kbd } from "#/components/ui/kbd";
import { Panel } from "#/components/ui/panel";
import {
  hasOnlyRunData,
  sessionStateWithRunningFlag,
  tokenTotal,
  STATUS_LABELS,
} from "#/routes/sessions/-components/session-list";
import { Skeleton } from "#/components/ui/skeleton";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { NANO_USD_PER_USD, moneyText } from "#/lib/billing";
import { SpendAmount } from "#/components/spend-amount";
import { TipButton } from "#/routes/sessions/-components/tip-button";
import { ContextTrack } from "./context-track";
import { GitTrack } from "./git-track";
import type { GitMark } from "./git-track";
import { Swatch } from "#/components/ui/swatch";
import { TOKEN_KINDS, TOKEN_MIX_LINK, TokenMix } from "#/components/viz/token-mix";
import type { SessionConversation } from "./session-conversation";
import { CallRequest } from "./call-request";
import { CallResponse } from "./call-response";
import { ToolContent, toolContentIndex } from "./tool-content";
import { isReadingMorePages, timelineState } from "./session-queries";
import type { TimelineQuery } from "./session-queries";
import { useRowWindow } from "./row-window";
import { STREAM_ROW_PX, StreamRow } from "./stream-row";
import { TreeRow } from "#/components/ui/tree-row";
import { PART_FILLS, StepIcon, WAITING_FILL, stepBarClass } from "./step-icon";
import {
  STEP_FILTERS,
  STEP_FILTER_LABELS,
  contextPoints,
  firstModelColor,
  inputTokens,
  isCommit,
  spanFraction,
  stepChildren,
  stepDurationText,
  stepSpanMs,
  stepTiming,
  callModel,
  stepLabel,
  stepName,
  stepSummary,
  tokenKinds,
  stepsSpan,
  visibleRows,
} from "./session-steps";
import type {
  Span,
  StepContext,
  StepFilter,
  StepRow,
  StepTiming,
  TurnFacts,
} from "./session-steps";
import { overviewLanes } from "./timeline-overview";
import type { LaneFill } from "./timeline-overview";
import { LABEL_COLUMN, LANE_COLUMN, percent } from "./timeline-lane";
import type { LaneStyle } from "./timeline-lane";
import { TruncatedText } from "#/components/ui/truncated-text";
import { InfoTip, WarningSlot, WarningTip } from "#/components/ui/info-tip";

interface SessionTimelineProps {
  sessionId: string;
  session?: SessionSummaryOutput;
  messages: ComponentProps<typeof SessionConversation>["messages"];
  onCloseSelection: () => void;
  timeline: TimelineQuery;
  context: StepContext;
  /** Each turn's figures, by turn id, for its row's cost. */
  turns: ReadonlyMap<string, TurnFacts>;
  /** Until when a step with no recorded end runs; null once the session has finished (`stepEndMs`). */
  runningUntilMs: number | null;
  /** The context window of the model at the session's peak, in tokens; null when unknown. */
  contextWindowTokens: number | null;
  /** The pull requests the session named, for the Git track; empty until its facts load. */
  pullRequests: readonly PullRequest[];
  /**
   * The step another tab picked, to select and scroll to; null for none. A new object for each
   * pick, so the same step picked again is selected again.
   */
  openStep: { readonly id: string } | null;
  /** The keys that pick the page's tabs, in the tab bar's order, for the key footer. */
  tabHotkeys: readonly string[];
  /** How the steps draw: a waterfall of rows, or a flame graph by depth. */
  view: TraceView;
  /** Switches the view, from the Waterfall and Flame graph control in the panel's head. */
  onViewChange: (view: TraceView) => void;
}

/** How the Trace and Flame tabs draw the same steps. */
export type TraceView = "waterfall" | "flame";

/** What a span's fill carries: its kind's colour, or its duration on the heat scale. */
const COLOR_BYS = ["kind", "duration"] as const;
type ColorBy = (typeof COLOR_BYS)[number];
const COLOR_BY_NAMES = { kind: "Kind", duration: "Duration" } as const satisfies Record<
  ColorBy,
  string
>;

/** A pull request a session named. */
type PullRequest = Extract<SessionSummaryOutput["artifacts"][number], { kind: "pull_request" }>;

/**
 * The session's steps as a waterfall on one time axis, nested turn › parent › child, on rows
 * TanStack Virtual draws, so a session of thousands of steps renders only the rows in view; over
 * it, an overview of the whole session and the Context window and Git tracks.
 */
export function SessionTimeline({
  sessionId,
  session,
  messages,
  onCloseSelection,
  timeline,
  context,
  turns,
  runningUntilMs,
  contextWindowTokens,
  pullRequests,
  openStep,
  tabHotkeys,
  view,
  onViewChange,
}: SessionTimelineProps) {
  const [filter, setFilter] = useState<StepFilter>("all");
  const [colorBy, setColorBy] = useState<ColorBy>("kind");
  const [query, setQuery] = useState("");
  const [collapsed, setCollapsed] = useState<ReadonlySet<string>>(new Set());
  const [selectedId, setSelectedId] = useState<string | null>(openStep?.id ?? null);
  // The timeline stays mounted while another tab shows, so a step picked there selects here.
  const [lastOpenStep, setLastOpenStep] = useState(openStep);
  if (openStep !== lastOpenStep) {
    setLastOpenStep(openStep);
    if (openStep !== null) setSelectedId(openStep.id);
  }
  // The inspector opens only on a step the reader picks, and closing it gives the trace its width.
  const close = () => {
    setSelectedId(null);
    onCloseSelection();
  };
  const steps = timeline.data;
  const stepSpan = steps === undefined ? null : stepsSpan(steps, runningUntilMs);
  const sessionStartMs = session === undefined ? null : Date.parse(session.start);
  const sessionEndMs = session?.end == null ? runningUntilMs : Date.parse(session.end);
  const span =
    steps === undefined || sessionStartMs === null
      ? stepSpan
      : {
          startMs: Math.min(sessionStartMs, stepSpan?.startMs ?? sessionStartMs),
          endMs: Math.max(sessionEndMs ?? sessionStartMs, stepSpan?.endMs ?? sessionStartMs),
        };
  const children: ReadonlyMap<string | null, readonly TimelineStepOutput[]> =
    steps === undefined ? new Map() : stepChildren(steps);
  const label = (step: TimelineStepOutput) =>
    `${stepName(step, context)} ${stepSummary(step, context)}`;
  const rows =
    steps === undefined
      ? []
      : visibleRows(steps, children, {
          collapsed,
          filter,
          query: query.trim().toLowerCase(),
          label,
        });
  const errorCount = steps?.filter((step) => step.status === "error").length ?? 0;
  const theme = useChartTheme();
  // The context track is one measure, so it takes the chart accent (web/DESIGN.md "Colour").
  const keyModelColor = theme.accent;
  // The key's model call takes the session's first model's creator colour, as its bars do.
  const callColor = firstModelColor(steps ?? [], theme);
  const gitMarks: GitMark[] = [
    ...(steps ?? []).filter(isCommit).map((step) => {
      const command = stepSummary(step, context);
      return {
        kind: "commit",
        step,
        label: command === "" ? "Commit" : `Commit: ${command}`,
      } as const;
    }),
    ...pullRequests.map(
      (pullRequest) =>
        ({
          kind: "pull_request",
          key: pullRequest.url,
          atMs: Date.parse(pullRequest.first_seen_at),
          url: pullRequest.url,
          label: `Pull request ${pullRequest.repository} #${String(pullRequest.number)}`,
        }) as const,
    ),
  ];

  const panel: Omit<ComponentProps<typeof Panel>, "children"> = {
    title: "Timeline",
    heading: "hidden",
    body: "flush",
    state: timelineState(timeline),
    actions: (
      <div className="flex min-h-11 min-w-0 flex-1 flex-wrap items-center gap-2 py-2">
        <ToggleGroup
          variant="segmented"
          aria-label="Timeline view"
          value={[view]}
          onValueChange={([pressed]) => {
            if (pressed === "waterfall" || pressed === "flame") onViewChange(pressed);
          }}
        >
          <ToggleGroupItem value="waterfall">Waterfall</ToggleGroupItem>
          <ToggleGroupItem value="flame">Flame graph</ToggleGroupItem>
        </ToggleGroup>
        {/* While more steps load, a warning says so after the view switch; its room is kept, so
            nothing shifts. */}
        <span className="mr-auto flex">
          {steps !== undefined && span !== null && isReadingMorePages(timeline) ? (
            <WarningTip
              message={`${countOf(steps.length, "step")} over ${formatSentenceDuration(span.endMs - span.startMs)} so far; the rest are still loading, so the trace is partial.`}
            />
          ) : (
            <WarningSlot />
          )}
        </span>
        <ToggleGroup
          variant="segmented"
          aria-label="Colour by"
          value={[colorBy]}
          onValueChange={([pressed]) => {
            const next = COLOR_BYS.find((candidate) => candidate === pressed);
            if (next !== undefined) setColorBy(next);
          }}
        >
          {COLOR_BYS.map((option) => (
            <ToggleGroupItem key={option} value={option}>
              {COLOR_BY_NAMES[option]}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
        {view === "waterfall" && (
          <>
            <InputGroup className="w-40 max-sm:flex-1 max-sm:basis-36">
              <InputGroupAddon>
                <SearchIcon aria-hidden="true" />
              </InputGroupAddon>
              <InputGroupInput
                type="search"
                aria-label="Find a step"
                placeholder="Find step"
                value={query}
                onChange={(event) => {
                  setQuery(event.target.value);
                }}
              />
            </InputGroup>
            <ToggleGroup
              variant="segmented"
              aria-label="Show"
              value={[filter]}
              onValueChange={([pressed]) => {
                const next = STEP_FILTERS.find((candidate) => candidate === pressed);
                if (next !== undefined) setFilter(next);
              }}
            >
              {STEP_FILTERS.map((option) => (
                <ToggleGroupItem key={option} value={option}>
                  {/* Only Failed carries its count. */}
                  {option === "errors"
                    ? `${STEP_FILTER_LABELS[option]} ${formatValue(errorCount, "count")}`
                    : STEP_FILTER_LABELS[option]}
                </ToggleGroupItem>
              ))}
            </ToggleGroup>
            <TipButton
              label="Fold every step"
              onClick={() => {
                setCollapsed(
                  new Set([
                    ...[...children.keys()].filter((id) => id !== null),
                    ...(session === undefined ? [] : [`session:${session.id}`]),
                  ]),
                );
              }}
            >
              <ChevronsDownUpIcon aria-hidden="true" />
            </TipButton>
            <TipButton
              // The last control's glyph ends on the content edge; its hover box hangs past it.
              className="-mr-1.5"
              label="Unfold every step"
              onClick={() => {
                setCollapsed(new Set());
              }}
            >
              <ChevronsUpDownIcon aria-hidden="true" />
            </TipButton>
          </>
        )}
      </div>
    ),
    skeleton: <TimelineSkeleton />,
    // The key explains drawn spans, so it waits for them.
    ...(timeline.status === "success"
      ? {
          footer: <TimelineKey colorBy={colorBy} tabHotkeys={tabHotkeys} callColor={callColor} />,
          footerClassName: "max-[1100px]:hidden",
        }
      : {}),
  };
  return (
    // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- Escape delegates from the whole timeline while respecting nested controls
    <section
      aria-label="Session timeline"
      className="flex min-h-0 flex-1 flex-col"
      onKeyDown={(event) => {
        if (event.key !== "Escape" || event.defaultPrevented || selectedId === null) return;
        event.preventDefault();
        close();
      }}
    >
      {span === null ? (
        <Panel {...panel}>{null}</Panel>
      ) : (
        <StepTree
          sessionId={sessionId}
          panel={panel}
          {...(session === undefined ? {} : { session })}
          messages={messages}
          onCloseSelection={close}
          selectedId={selectedId}
          onSelectedIdChange={setSelectedId}
          rows={rows}
          isHierarchy={filter === "all" && query.trim() === ""}
          steps={steps ?? []}
          tree={children}
          context={context}
          turns={turns}
          span={span}
          runningUntilMs={runningUntilMs}
          collapsed={collapsed}
          onCollapsedChange={setCollapsed}
          tracks={{ contextWindowTokens, modelColor: keyModelColor, gitMarks }}
          openStep={openStep}
          colorBy={colorBy}
          view={view}
        />
      )}
    </section>
  );
}

/** Where each loading row's bar sits on the lane, as [start, width] percentages. */
const SKELETON_SPANS = [
  [0, 100],
  [0, 46],
  [2, 6],
  [9, 4],
  [14, 7],
  [22, 3],
  [26, 8],
  [35, 5],
  [41, 4],
  [48, 52],
  [49, 7],
  [57, 5],
] as const;

/** A placeholder bar's place, which its `left-(--x)` and `w-(--w)` classes read. */
interface SkeletonBarStyle extends CSSProperties {
  "--x": string;
  "--w": string;
}

/**
 * The timeline while its steps load, at the loaded layout's rows: the 36px overview, the 32px
 * ruler, the 44px context and 32px Git tracks, then 28px step rows, each a label on the content
 * edge and a bar on the lane.
 */
function TimelineSkeleton() {
  const lane = (start: number, width: number) => {
    const style: SkeletonBarStyle = { "--x": `${String(start)}%`, "--w": `${String(width)}%` };
    return (
      <div className={LANE_COLUMN}>
        <Skeleton
          className="absolute top-1/2 left-(--x) h-2 w-(--w) -translate-y-1/2"
          style={style}
        />
      </div>
    );
  };
  return (
    <div aria-hidden="true">
      <div className="flex h-9">
        <span className={cn(LABEL_COLUMN, "px-5")}>
          <Skeleton className="h-3 w-32" />
        </span>
        {lane(0, 100)}
      </div>
      {/* The context track's top rule closes the ruler, as in the loaded timeline. */}
      <div className="flex h-8">
        <span className={cn(LABEL_COLUMN, "px-5")}>
          <Skeleton className="h-3 w-40" />
        </span>
      </div>
      <div className="flex h-11 border-t border-line">
        <span className={cn(LABEL_COLUMN, "px-5")}>
          <Skeleton className="h-3 w-24" />
        </span>
        {lane(0, 100)}
      </div>
      <div className="flex h-8 border-t border-line">
        <span className={cn(LABEL_COLUMN, "px-5")}>
          <Skeleton className="h-3 w-12" />
        </span>
      </div>
      <div className="border-t border-line">
        {SKELETON_SPANS.map(([start, width], index) => (
          <div key={`span-${String(index)}`} className="flex h-7">
            <span className={cn(LABEL_COLUMN, "px-5", index > 1 && "pl-10")}>
              <Skeleton className="h-3" width={index % 2 === 0 ? 28 : 20} />
            </span>
            {lane(start, width)}
          </div>
        ))}
      </div>
    </div>
  );
}

// The panel's color over a model call's bar, from its start to its first token, which lightens the
// wait; the key's "First token" swatch draws it the same way.
const FIRST_TOKEN_SHADE = "bg-card/60";

/** A swatch's fill, which its `bg-(--fill)` class reads. */
interface SwatchStyle extends CSSProperties {
  "--fill": string;
}

/** The trace's colours and keys: the span kinds, or the heat scale when spans shade by duration. */
function TimelineKey({
  colorBy,
  tabHotkeys,
  callColor,
}: {
  colorBy: ColorBy;
  tabHotkeys: readonly string[];
  /** The session's first model's creator colour, which its model calls take. */
  callColor: string;
}) {
  const { hasSingleKeyShortcuts } = useAppearance();
  const swatch = "inline-block size-2";
  const callStyle: SwatchStyle = { "--fill": callColor };
  return (
    // The key holds one line: beside the inspector the keys give way, as the shortcuts sheet lists them.
    <div className="@container flex w-full flex-wrap items-center gap-x-4 gap-y-1 py-2">
      {colorBy === "kind" ? (
        <>
          <span className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" className={cn(swatch, "bg-span-turn")} />
            Turn
          </span>
          <span className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" style={callStyle} className={cn(swatch, "relative bg-(--fill)")}>
              <i className={cn("absolute inset-y-0 left-0 w-1/2", FIRST_TOKEN_SHADE)} />
            </i>
            Model call
          </span>
          <span className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" style={callStyle} className={cn(swatch, "relative bg-(--fill)")}>
              <i className={cn("absolute inset-0", FIRST_TOKEN_SHADE)} />
            </i>
            Before first token
          </span>
          <span className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" className={cn(swatch, PART_FILLS.tools)} />
            Tool
          </span>
          <span className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" className={cn(swatch, PART_FILLS.subagents)} />
            Subagent
          </span>
          <span className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" className={cn(swatch, PART_FILLS.hooks)} />
            Hook
          </span>
          <span className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" className={cn(swatch, WAITING_FILL)} />
            Waiting on you
          </span>
          <span className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" className={cn(swatch, "bg-critical")} />
            Failed
          </span>
          <span className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" className={cn(swatch, "bg-warning")} />
            Denied
          </span>
        </>
      ) : (
        <>
          <span className="inline-flex items-center gap-1.5">
            Shortest
            <span aria-hidden="true" className="flex h-2 w-24 gap-px">
              {HEAT_BG.map((step) => (
                <i key={step} className={cn("flex-1", step)} />
              ))}
            </span>
            Longest
          </span>
          <span className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" className={cn(swatch, "ring-1 ring-critical")} />
            Failed
          </span>
        </>
      )}
      <span className="ml-auto inline-flex items-center gap-1.5 @max-[66rem]:hidden">
        <Kbd>j</Kbd>
        <Kbd>k</Kbd> move <Kbd>←</Kbd>
        <Kbd>→</Kbd> fold <Kbd>e</Kbd> next error
        {/* The tab keys work anywhere on the page, so they are off with single-key shortcuts. */}
        {hasSingleKeyShortcuts && (
          <>
            {" "}
            <Kbd>{tabHotkeys[0]}</Kbd>–<Kbd>{tabHotkeys.at(-1)}</Kbd> tabs
          </>
        )}
      </span>
    </div>
  );
}

/** Moves the shared cursor as the pointer crosses a lane column, read off `laneRef`'s box. */
function useLaneHover(startMs: number, endMs: number) {
  const source = useId();
  const laneRef = useRef<HTMLDivElement>(null);
  return {
    laneRef,
    onPointerMove: (event: PointerEvent<HTMLElement>) => {
      const box = laneRef.current?.getBoundingClientRect();
      if (box === undefined || box.width === 0) return;
      const share = (event.clientX - box.left) / box.width;
      setTimeCursor(share < 0 || share > 1 ? null : startMs + share * (endMs - startMs), source);
    },
    onPointerLeave: () => setTimeCursor(null, source),
  };
}

/**
 * The shared cursor over a block of lanes, its line in the lane column. Over the tracks it runs
 * 1px past their foot, across the steps' top rule, so the line meets the steps' own unbroken.
 */
function CursorLayer({
  startMs,
  endMs,
  laneRef,
  isOverRule = false,
}: {
  startMs: number;
  endMs: number;
  laneRef: Ref<HTMLDivElement>;
  isOverRule?: boolean;
}) {
  return (
    <div
      aria-hidden="true"
      className={cn("pointer-events-none absolute inset-0 z-3 flex", isOverRule && "-bottom-px")}
    >
      <span className={LABEL_COLUMN} />
      <div ref={laneRef} className={LANE_COLUMN}>
        <CursorLine span={{ startMs, durationMs: endMs - startMs }} />
      </div>
    </div>
  );
}

// The virtual measurement and the drawn row share the stream rows' height.
const ROW_HEIGHT = STREAM_ROW_PX;

// The axis steps a timeline may tick at; the finest that leaves at most six ticks wins.
const TICK_STEPS_MS = [
  1_000, 5_000, 10_000, 30_000, 60_000, 120_000, 300_000, 600_000, 900_000, 1_800_000, 3_600_000,
  7_200_000, 21_600_000, 43_200_000, 86_400_000,
];

function axisTicks(totalMs: number): number[] {
  const stepMs = TICK_STEPS_MS.find((candidate) => totalMs / candidate <= 6) ?? 86_400_000 * 7;
  return Array.from({ length: Math.floor(totalMs / stepMs) + 1 }, (_, index) => index * stepMs);
}

/** What the tracks over the waterfall draw beside the steps. */
interface TrackFacts {
  readonly contextWindowTokens: number | null;
  /** The session's first model's color, which its context takes. */
  readonly modelColor: string;
  readonly gitMarks: readonly GitMark[];
}

interface StepTreeProps {
  sessionId: string;
  panel: Omit<ComponentProps<typeof Panel>, "children">;
  session?: SessionSummaryOutput;
  messages: ComponentProps<typeof SessionConversation>["messages"];
  onCloseSelection: () => void;
  selectedId: string | null;
  onSelectedIdChange: Dispatch<SetStateAction<string | null>>;
  rows: readonly StepRow[];
  isHierarchy: boolean;
  /** Every step, folded or filtered away or not, which the overview and the tracks draw. */
  steps: readonly TimelineStepOutput[];
  tree: ReadonlyMap<string | null, readonly TimelineStepOutput[]>;
  context: StepContext;
  turns: ReadonlyMap<string, TurnFacts>;
  span: Span;
  runningUntilMs: number | null;
  collapsed: ReadonlySet<string>;
  onCollapsedChange: Dispatch<SetStateAction<ReadonlySet<string>>>;
  tracks: TrackFacts;
  /** The step selected when the waterfall opens, which it scrolls to; null for none. */
  openStep: { readonly id: string } | null;
  colorBy: ColorBy;
  view: TraceView;
}

interface TreeStyle extends CSSProperties {
  "--total": string;
}

/**
 * The waterfall: the overview, an axis, the tracks, the rows in view on TanStack Virtual, and the
 * selected step's facts. It is one ARIA tree that keeps the focus itself and points at the selected
 * row, so the keys work whichever rows are drawn: `j` and `k` move, the arrows fold, `e` jumps to
 * the next error.
 */
function StepTree({
  sessionId,
  panel,
  session,
  messages,
  onCloseSelection,
  selectedId,
  onSelectedIdChange: setSelectedId,
  rows: stepRows,
  isHierarchy,
  steps,
  tree,
  context,
  turns,
  span,
  runningUntilMs,
  collapsed,
  onCollapsedChange,
  tracks,
  openStep,
  colorBy,
  view,
}: StepTreeProps) {
  const timingOf = (step: TimelineStepOutput) => stepTiming(step, runningUntilMs);
  const heatOf = quantileHeat(
    steps
      .filter((step) => step.detail.kind !== "turn")
      .map((step) => timingOf(step).durationMs)
      .filter((ms) => ms !== null),
  );
  const theme = useChartTheme();
  // A model call's bar takes its model's creator colour (web/DESIGN.md "Colour"); every other
  // bar's class colours it.
  const fillOf = (step: TimelineStepOutput): LaneFill => {
    if (colorBy === "duration" && step.detail.kind !== "turn") {
      const elapsedMs = timingOf(step).durationMs;
      if (elapsedMs === null) return { className: stepBarClass(step), color: "" };
      return {
        className: cn(
          HEAT_BG[heatOf(elapsedMs)],
          step.status === "error" && "ring-1 ring-critical ring-inset",
        ),
        color: "",
      };
    }
    if (
      colorBy === "kind" &&
      step.detail.kind === "llm_call" &&
      step.status !== "error" &&
      step.status !== "denied"
    ) {
      return {
        className: "bg-(--fill)",
        color: seriesColor("model", callModel(step.detail) ?? "", 0, theme),
      };
    }
    return { className: stepBarClass(step), color: "" };
  };
  const frames =
    view === "flame"
      ? flameFrames(tree, timingOf, fillOf, (step) => stepLabel(step, context))
      : null;
  const flameZoom = useFlameZoom(frames, span);
  const { startMs, endMs } = flameZoom;
  const { laneRef: trackLaneRef, ...trackHover } = useLaneHover(startMs, endMs);
  const rowHover = useLaneHover(startMs, endMs);
  const treeId = useId();
  const waterfallRef = useRef<HTMLDivElement>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const inspectorRef = useRef<HTMLElement>(null);
  const cursorId = useRef<string | null>(openStep?.id ?? null);
  const previousSelectedId = useRef(selectedId);
  const [copyState, setCopyState] = useState<string | null>(null);
  const [firstVisibleIndex, setFirstVisibleIndex] = useState(0);
  const rootId = session === undefined ? null : `session:${session.id}`;
  const hasRoot = session !== undefined && isHierarchy;
  const rowOffset = hasRoot ? 1 : 0;
  // Selection Effects depend on indexOf, so stabilize both its row array and callback.
  const rows = useMemo(
    () => (hasRoot && rootId !== null && collapsed.has(rootId) ? [] : stepRows),
    [hasRoot, rootId, collapsed, stepRows],
  );
  const rowCount = rows.length + rowOffset;
  const indexOf = useCallback(
    (id: string | null) => {
      if (hasRoot && id === rootId) return 0;
      const index = rows.findIndex((row) => row.step.id === id);
      return index === -1 ? -1 : index + rowOffset;
    },
    [hasRoot, rootId, rows, rowOffset],
  );
  const rowWindow = useRowWindow(rowCount, scrollRef, ROW_HEIGHT);
  let activeTurnIndex = Math.min(firstVisibleIndex - rowOffset, rows.length - 1);
  while (activeTurnIndex >= 0 && rows[activeTurnIndex]?.step.detail.kind !== "turn")
    activeTurnIndex -= 1;
  const pinnedTurn =
    activeTurnIndex + rowOffset < firstVisibleIndex ? rows[activeTurnIndex] : undefined;
  const totalMs = Math.max(1, endMs - startMs);
  const ticks = axisTicks(totalMs);
  // The rows' gridlines run under the ruler's clock ticks. A phone hides the ruler and labels
  // `ticks`, offsets from the session's start, so its rows keep those.
  const { ref: laneBoxRef, width: laneWidthPx } = useBoxWidth();
  const isPhone = useIsPhone();
  const rowTicks =
    isPhone || laneWidthPx === 0
      ? ticks
      : timeTickValues(startMs, endMs, laneWidthPx).map((tickMs) => tickMs - startMs);
  const selectedIndex = indexOf(selectedId);
  const selected =
    rows[selectedIndex - rowOffset]?.step ??
    (view === "flame" ? (steps.find((step) => step.id === selectedId) ?? null) : null);
  const selectedRoot = hasRoot && selectedId === rootId ? session : undefined;
  const hasSelection = selected !== null || selectedRoot !== undefined;
  const selectedIdentity = selected?.id ?? selectedRoot?.id ?? "";
  const shownStepId = selected?.id ?? selectedRoot?.id ?? null;
  const content = useMemo(() => toolContentIndex(messages.data ?? []), [messages.data]);
  const stepsById = new Map(steps.map((step) => [step.id, step]));
  // The steps' scroll box, which the hover card listens to itself, so a pointer move re-renders
  // only the card (`PointerReadout`).
  const [scrollBox, setScrollBox] = useState<HTMLDivElement | null>(null);
  // Stable, so React doesn't detach and reattach it, which would set the state on every render.
  const setScrollRef = useCallback((node: HTMLDivElement | null) => {
    scrollRef.current = node;
    setScrollBox(node);
  }, []);
  const close = () => {
    pendingScrollId.current = null;
    onCloseSelection();
  };
  useLayoutEffect(() => {
    if (selectedId === null && previousSelectedId.current !== null) {
      const index = indexOf(cursorId.current);
      if (index !== -1) rowWindow.scrollToIndex(index);
      scrollRef.current?.focus({ preventScroll: true });
    }
    previousSelectedId.current = selectedId;
  }, [indexOf, rowWindow, selectedId]);
  useLayoutEffect(() => {
    const narrow = globalThis.matchMedia("(max-width: 1100px)");
    const focusInspector = () => {
      if (
        shownStepId !== null &&
        narrow.matches &&
        // Hiding the column can release its focus to a document root before the media event.
        (document.activeElement === document.body ||
          document.activeElement === document.documentElement ||
          waterfallRef.current?.contains(document.activeElement) === true)
      ) {
        inspectorRef.current?.focus({ preventScroll: true });
      }
    };
    focusInspector();
    narrow.addEventListener("change", focusInspector);
    return () => narrow.removeEventListener("change", focusInspector);
  }, [shownStepId]);
  // The list points at the selected row only while it is drawn: a scroll can take it out of view.
  const isSelectedDrawn = rowWindow.items.some((item) => item.index === selectedIndex);
  const rowId = (stepId: string) => `${treeId}-${stepId}`;
  const treeStyle: TreeStyle = { "--total": `${String(rowWindow.totalSize)}px` };

  const select = (index: number) => {
    const nextIndex = Math.min(rowCount - 1, Math.max(0, index));
    const id = hasRoot && nextIndex === 0 ? rootId : rows[nextIndex - rowOffset]?.step.id;
    if (id === undefined || id === null) return;
    setSelectedId(id);
    setCopyState(null);
    cursorId.current = id;
    rowWindow.scrollToIndex(nextIndex);
  };
  const selectFirstVisible = () => {
    const scrollTop = scrollRef.current?.scrollTop ?? 0;
    const first = rowWindow.items.find((item) => item.start >= scrollTop);
    select(first?.index ?? 0);
  };
  const selectNextError = () => {
    // From no cursor, or from the session's own row, the search starts at the first step.
    const start = Math.max(0, indexOf(selectedId ?? cursorId.current) + 1 - rowOffset);
    const after = [...rows.slice(start), ...rows.slice(0, start)];
    const failed = after.find((candidate) => candidate.step.status === "error");
    if (failed !== undefined) select(rows.indexOf(failed) + rowOffset);
  };
  const enterFromPage = (event: globalThis.KeyboardEvent, selectStep: () => void) => {
    if (event.defaultPrevented) return;
    if (
      document.activeElement !== document.body &&
      document.activeElement !== document.documentElement
    )
      return;
    if (
      document.querySelector('[role="dialog"], [role="menu"], [data-slot="popover-content"]') !==
      null
    )
      return;
    selectStep();
    scrollRef.current?.focus({ preventScroll: true });
    event.preventDefault();
  };
  useHotkey("J", (event) => enterFromPage(event, selectFirstVisible), {
    preventDefault: false,
    meta: { name: "Focus timeline steps" },
  });
  useHotkey("K", (event) => enterFromPage(event, selectFirstVisible), {
    preventDefault: false,
    meta: { name: "Focus timeline steps" },
  });
  useHotkey("E", (event) => enterFromPage(event, selectNextError), {
    preventDefault: false,
    meta: { name: "Go to the next failed step" },
  });
  const toggle = (stepId: string) => {
    onCollapsedChange((previous) => {
      const next = new Set(previous);
      if (!next.delete(stepId)) next.add(stepId);
      return next;
    });
  };
  const containerOf = (stepId: string): string | null => {
    if (stepId === rootId) return null;
    return [...tree].find(([, inner]) => inner.some((step) => step.id === stepId))?.[0] ?? rootId;
  };

  // A step the overview or a track jumps to is selected; one folded away unfolds the steps around
  // it and scrolls into view once its row is listed. Under a filter or a search, a step they hide
  // stays hidden. The step another tab opened the waterfall on scrolls into view the same way.
  const pendingScrollId = useRef<string | null>(openStep?.id ?? null);
  const jump = (step: TimelineStepOutput) => {
    setSelectedId(step.id);
    setCopyState(null);
    cursorId.current = step.id;
    const index = indexOf(step.id);
    if (index !== -1) {
      rowWindow.scrollToIndex(index);
      return;
    }
    const around: string[] = [];
    for (let id = containerOf(step.id); id !== null; id = containerOf(id)) around.push(id);
    pendingScrollId.current = step.id;
    onCollapsedChange((previous) => new Set([...previous].filter((id) => !around.includes(id))));
  };
  // A step another tab picks while this timeline stays mounted, its rows already listed, scrolls
  // into view at once.
  const scrollToOpened = useEffectEvent((stepId: string) => {
    cursorId.current = stepId;
    const index = indexOf(stepId);
    if (index !== -1) rowWindow.scrollToIndex(index);
  });
  useLayoutEffect(() => {
    if (openStep !== null) scrollToOpened(openStep.id);
  }, [openStep]);
  useLayoutEffect(() => {
    const stepId = pendingScrollId.current;
    if (stepId === null) return;
    // The rows the jump unfolded settle it: a step they still don't list is hidden, and a later
    // change of filter mustn't scroll to it.
    pendingScrollId.current = null;
    const index = indexOf(stepId);
    if (index !== -1) rowWindow.scrollToIndex(index);
  }, [indexOf, rowWindow]);

  // A click picks the row under it, and a click on a row's chevron folds it too.
  const handleClick = (event: MouseEvent<HTMLDivElement>) => {
    if (!(event.target instanceof Element)) return;
    const stepId = event.target.closest<HTMLElement>("[data-step-id]")?.dataset["stepId"];
    if (stepId === undefined) return;
    const isFold = event.target.closest("[data-fold]") !== null;
    // A second click on the selected step clears the selection, as Escape does.
    if (stepId === selectedId && !isFold) {
      close();
      return;
    }
    setSelectedId(stepId);
    setCopyState(null);
    cursorId.current = stepId;
    if (isFold) toggle(stepId);
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.defaultPrevented || event.target !== event.currentTarget) return;
    if (event.altKey || event.ctrlKey || event.metaKey) return;
    const cursorIndex = indexOf(selectedId ?? cursorId.current);
    const row = rows[cursorIndex - rowOffset];
    const isRoot = hasRoot && cursorIndex === 0;
    switch (event.key) {
      case "j":
      case "ArrowDown":
        select(cursorIndex + 1);
        break;
      case "k":
      case "ArrowUp":
        select(cursorIndex - 1);
        break;
      case "Home":
        select(0);
        break;
      case "End":
        select(rowCount - 1);
        break;
      case "ArrowRight":
        if (isRoot && rootId !== null) {
          if (collapsed.has(rootId)) toggle(rootId);
          else select(1);
          break;
        }
        if (row?.hasChildren !== true) break;
        if (collapsed.has(row.step.id)) toggle(row.step.id);
        else select(cursorIndex + 1);
        break;
      case "ArrowLeft": {
        if (isRoot && rootId !== null) {
          if (!collapsed.has(rootId)) toggle(rootId);
          break;
        }
        if (row === undefined) break;
        if (row.hasChildren && !collapsed.has(row.step.id)) {
          toggle(row.step.id);
          break;
        }
        // A row whose container isn't listed, such as a turn or a match under a filter, stays put.
        const parentId = containerOf(row.step.id);
        const parentIndex = indexOf(parentId);
        if (parentIndex !== -1) select(parentIndex);
        break;
      }
      case "e":
        selectNextError();
        break;
      default:
        return;
    }
    event.preventDefault();
  };

  return (
    <section
      aria-label="Trace"
      data-view={view}
      data-selection={hasSelection}
      className={cn(
        "group/trace grid min-h-0 min-w-0 flex-1 grid-cols-1 section-gap",
        // oxlint-disable-next-line shadcn/no-arbitrary-values -- the inspector is exactly 460px beside a shrinking waterfall
        hasSelection && "[@media(width>1100px)]:grid-cols-[minmax(0,1fr)_460px]",
      )}
    >
      <div
        className={cn(
          "grid min-h-0 min-w-0 grid-rows-1 overflow-hidden",
          hasSelection && "[@media(width<=1100px)]:hidden",
        )}
      >
        <Panel {...panel} layout="fill">
          {/* Its focus frame stays put while the steps scroll under it. */}
          <div ref={waterfallRef} className="@container focus-frame flex min-h-0 flex-1 flex-col">
            {/* The overview, ruler and tracks share one cursor layer, on the lanes' column. */}
            <div className="relative" {...trackHover}>
              <CursorLayer
                startMs={startMs}
                endMs={endMs}
                laneRef={(box) => {
                  trackLaneRef.current = box;
                  return laneBoxRef(box);
                }}
                isOverRule
              />
              <OverviewStrip
                lanes={overviewLanes(steps, tree)}
                span={span}
                runningUntilMs={runningUntilMs}
                selectedAt={
                  selected === null ? null : spanFraction(span, Date.parse(selected.start))
                }
                theme={theme}
                onJump={jump}
                label={(step) => stepLabel(step, context)}
              />
              <div className="trace-gutter max-sm:hidden">
                <TimeRuler
                  span={{ startMs, durationMs: endMs - startMs }}
                  sticky={false}
                  // The context track's top rule closes the ruler: one line, not two.
                  className="bg-transparent shadow-none backdrop-blur-none"
                  label={
                    <span className="text-xs">
                      {view === "flame" ? "Depth" : "Step"}
                      <span className="ml-3 text-muted-foreground">
                        {formatClockSeconds(startMs)} → {formatClockSeconds(endMs)}
                      </span>
                    </span>
                  }
                  formatCursor={(timeMs) =>
                    `+${formatCompactDuration(Math.max(0, timeMs - startMs))} · ${formatClockSeconds(timeMs)}`
                  }
                />
              </div>
              <div className="flex h-8 border-t border-line text-xs text-muted-foreground sm:hidden">
                <span className={cn(LABEL_COLUMN, "px-5")}>Step</span>
                <div className={LANE_COLUMN}>
                  {ticks.map((tickMs, index) => {
                    const tickStyle: LaneStyle = { "--at": percent(tickMs / totalMs) };
                    return (
                      // Under 1101px the lane keeps only its first and last labels, the last
                      // ending at its tick.
                      <span
                        key={tickMs}
                        className={cn(
                          "absolute top-1.75 left-(--at) -translate-x-1/2 text-2xs whitespace-nowrap tabular-nums first:translate-x-0 max-[1100px]:last:-translate-x-full",
                          index !== 0 && index !== ticks.length - 1 && "max-[1100px]:hidden",
                        )}
                        style={tickStyle}
                      >
                        {tickMs === 0 ? "0" : formatCompactDuration(tickMs)}
                      </span>
                    );
                  })}
                </div>
              </div>
              <ContextTrack
                points={contextPoints(steps, runningUntilMs, session?.harness ?? null)}
                compactions={steps.filter((step) => step.detail.kind === "compaction")}
                windowTokens={tracks.contextWindowTokens}
                modelColor={tracks.modelColor}
                span={span}
                drawn={{ startMs, endMs }}
              />
              <GitTrack
                marks={tracks.gitMarks}
                span={span}
                drawn={{ startMs, endMs }}
                onJump={jump}
              />
            </div>
            {frames !== null ? (
              <FlameGraph
                frames={frames}
                {...flameZoom}
                sessionStartMs={span.startMs}
                selectedId={selectedId}
                onSelect={(id) => {
                  if (id === null) {
                    close();
                    return;
                  }
                  setSelectedId(id);
                  setCopyState(null);
                  cursorId.current = id;
                }}
              />
            ) : (
              <div
                ref={setScrollRef}
                role="tree"
                aria-label="Steps"
                tabIndex={0}
                aria-activedescendant={
                  !hasSelection || !isSelectedDrawn ? undefined : rowId(selectedId ?? "")
                }
                onKeyDown={handleKeyDown}
                onClick={handleClick}
                onScroll={(event) =>
                  setFirstVisibleIndex(Math.floor(event.currentTarget.scrollTop / ROW_HEIGHT))
                }
                onPointerMove={rowHover.onPointerMove}
                onPointerLeave={rowHover.onPointerLeave}
                data-scroll-frame
                data-tab-scroll
                className="relative min-h-0 flex-1 overflow-x-hidden overflow-y-auto border-t border-line"
              >
                {rowCount === 0 ? (
                  <p className="px-5 py-6 text-center text-muted-foreground">
                    No step matches this filter and search
                  </p>
                ) : (
                  // oxlint-disable-next-line shadcn/no-arbitrary-values -- the pane's width, scrollbar included, so the rows' lane lines up with the ruler's
                  <div className="relative h-(--total) w-[100cqw]" style={treeStyle}>
                    <CursorLayer startMs={startMs} endMs={endMs} laneRef={rowHover.laneRef} />
                    {pinnedTurn !== undefined && (
                      <StepRowView
                        id={`${treeId}-pinned-${pinnedTurn.step.id}`}
                        row={hasRoot ? { ...pinnedTurn, depth: pinnedTurn.depth + 1 } : pinnedTurn}
                        offsetPx={0}
                        context={context}
                        turn={turns.get(pinnedTurn.step.id) ?? null}
                        startMs={startMs}
                        endMs={endMs}
                        runningUntilMs={runningUntilMs}
                        ticks={rowTicks}
                        isSelected={pinnedTurn.step.id === selectedId}
                        isCollapsed={collapsed.has(pinnedTurn.step.id)}
                        fill={fillOf(pinnedTurn.step)}
                        onToggle={toggle}
                        isPinned
                      />
                    )}
                    {rowWindow.items.map((item) => {
                      if (hasRoot && item.index === 0 && rootId !== null) {
                        return (
                          <SessionRootRow
                            key={rootId}
                            id={rowId(rootId)}
                            rootId={rootId}
                            session={session}
                            runningUntilMs={runningUntilMs}
                            span={span}
                            ticks={rowTicks}
                            hasChildren={stepRows.length > 0}
                            isCollapsed={collapsed.has(rootId)}
                            isSelected={selectedRoot !== undefined}
                            onToggle={toggle}
                          />
                        );
                      }
                      const row = rows[item.index - rowOffset];
                      if (row === undefined) return null;
                      return (
                        <StepRowView
                          key={row.step.id}
                          id={rowId(row.step.id)}
                          row={hasRoot ? { ...row, depth: row.depth + 1 } : row}
                          offsetPx={item.start}
                          context={context}
                          turn={turns.get(row.step.id) ?? null}
                          startMs={startMs}
                          endMs={endMs}
                          runningUntilMs={runningUntilMs}
                          ticks={rowTicks}
                          isSelected={row.step.id === selectedId}
                          isCollapsed={collapsed.has(row.step.id)}
                          fill={fillOf(row.step)}
                          onToggle={toggle}
                        />
                      );
                    })}
                  </div>
                )}
              </div>
            )}
            <PointerReadout
              target={scrollBox}
              read={(event) => {
                const id =
                  event.target instanceof Element
                    ? event.target.closest<HTMLElement>("[data-step-id]")?.dataset["stepId"]
                    : undefined;
                return (id === undefined ? undefined : stepsById.get(id)) ?? null;
              }}
            >
              {(step) => (
                <StepCard
                  model={step.detail.kind === "llm_call" ? callModel(step.detail) : null}
                  name={stepLabel(step, context)}
                  timing={timingOf(step)}
                  originMs={span.startMs}
                  isFailed={step.status === "error"}
                />
              )}
            </PointerReadout>
          </div>
        </Panel>
      </div>
      {selectedRoot !== undefined && (
        // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- the focusable inspector retains tree navigation when it replaces the tree on narrow screens
        <section
          ref={inspectorRef}
          tabIndex={-1}
          onKeyDown={handleKeyDown}
          aria-label="Selected step"
          // The keyboard's focus frame rides over every section of the panel alike.
          className="focus-frame flex h-full min-h-0 min-w-0 flex-col overflow-hidden bg-card"
        >
          <header className="section-head gap-0.5!">
            <h3 className="flex min-w-0 flex-1 items-center gap-2 section-title">
              <SquareTerminalIcon aria-hidden="true" className="size-3.5" />
              Session
            </h3>
            <Button variant="ghost" size="icon" aria-label="Previous step" disabled>
              <ChevronUpIcon aria-hidden="true" />
            </Button>
            <Button
              variant="ghost"
              size="icon"
              aria-label="Next step"
              disabled={rowCount <= 1}
              onClick={() => select(1)}
            >
              <ChevronDownIcon aria-hidden="true" />
            </Button>
            <Button
              variant="ghost"
              size="icon"
              aria-label="Copy session ID"
              onClick={() => {
                void navigator.clipboard.writeText(selectedIdentity).then(
                  () => setCopyState("Session ID copied"),
                  () => setCopyState("Copy failed; select the session ID below to copy it"),
                );
              }}
            >
              <CopyIcon aria-hidden="true" />
            </Button>
            <Button
              variant="ghost"
              size="icon"
              className="-mr-1.5"
              aria-label="Close inspector"
              onClick={close}
            >
              <XIcon aria-hidden="true" />
            </Button>
          </header>
          <div
            data-tab-scroll
            className="min-h-0 flex-1 overflow-auto px-5 pt-(--section-head-gap) panel-section"
          >
            {copyState !== null && <output className="block pb-2 text-xs">{copyState}</output>}
            <dl className="grid grid-cols-facts gap-x-5 gap-y-1 text-xs/5 tabular-nums *:[dt]:text-muted-foreground">
              <dt>Kind</dt>
              <dd>Session</dd>
              <dt>Status</dt>
              <dd>
                {
                  sessionStateWithRunningFlag(selectedRoot.status, {
                    isRunning: runningUntilMs !== null,
                  }).label
                }
              </dd>
              <dt>Duration</dt>
              <dd>{sessionDurationText(selectedRoot, runningUntilMs, formatDuration)}</dd>
              <dt>Cost</dt>
              <dd>
                {hasOnlyRunData(selectedRoot) ? (
                  NO_VALUE
                ) : (
                  <SpendAmount
                    cost={selectedRoot.cost_estimated_nano_usd}
                    unpricedLineCount={selectedRoot.unpriced_line_count}
                    prefix="inline"
                  />
                )}
              </dd>
              <dt>Session ID</dt>
              <dd className="font-mono wrap-anywhere select-text">{selectedRoot.id}</dd>
            </dl>
          </div>
        </section>
      )}
      {selected !== null && (
        // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- the focusable inspector retains tree navigation when it replaces the tree on narrow screens
        <section
          ref={inspectorRef}
          tabIndex={-1}
          onKeyDown={handleKeyDown}
          aria-label="Selected step"
          // The keyboard's focus frame rides over every section of the panel alike.
          className="focus-frame flex h-full min-h-0 min-w-0 flex-col overflow-hidden bg-card"
        >
          <header className="section-head gap-0.5!">
            <h3 className="flex min-w-0 flex-1 items-center gap-2 section-title">
              <StepIcon detail={selected.detail} />
              <span className="truncate">{stepLabel(selected, context)}</span>
            </h3>
            <TipButton
              label="Previous step"
              disabled={selectedIndex <= 0}
              onClick={() => select(selectedIndex - 1)}
            >
              <ChevronUpIcon aria-hidden="true" />
            </TipButton>
            <TipButton
              label="Next step"
              disabled={selectedIndex === rowCount - 1}
              onClick={() => select(selectedIndex + 1)}
            >
              <ChevronDownIcon aria-hidden="true" />
            </TipButton>
            <TipButton
              label="Copy step ID"
              onClick={() => {
                void navigator.clipboard.writeText(selected.id).then(
                  () => setCopyState("Step ID copied"),
                  () => setCopyState("Copy failed; select the step ID below to copy it"),
                );
              }}
            >
              <CopyIcon aria-hidden="true" />
            </TipButton>
            <TipButton className="-mr-1.5" label="Close inspector" onClick={close}>
              <XIcon aria-hidden="true" />
            </TipButton>
          </header>
          <div
            key={selected.id}
            data-tab-scroll
            className="min-h-0 min-w-0 flex-1 overflow-auto overscroll-contain"
          >
            {copyState !== null && <output className="block px-5 py-2 text-xs">{copyState}</output>}
            {/* Two label-value pairs a line, each label column as wide as its longest label. */}
            <dl className="grid grid-cols-facts-pair gap-x-4 gap-y-1 px-5 pt-(--section-head-gap) panel-section text-xs/5 tabular-nums">
              {stepFacts(selected, startMs, runningUntilMs).map((fact) => (
                <Fragment key={fact.label}>
                  <dt className="text-muted-foreground">{fact.label}</dt>
                  <dd className="min-w-0 truncate">{fact.value}</dd>
                </Fragment>
              ))}
            </dl>
            {selected.detail.kind === "llm_call" && (
              <>
                <TokensByKind tokens={selected.detail.tokens} />
                <CallRequest
                  sessionId={sessionId}
                  callId={selected.id}
                  harness={session?.harness ?? null}
                  steps={stepsById}
                />
                <CallResponse
                  sessionId={sessionId}
                  step={selected}
                  harness={session?.harness ?? null}
                  steps={stepsById}
                  messages={messages}
                />
              </>
            )}
            {selected.detail.kind === "tool_call" && (
              <ToolContent
                sessionId={sessionId}
                step={selected}
                content={content}
                messages={messages}
                isRunning={runningUntilMs !== null}
              />
            )}
            <p className="panel-title">Attributes</p>
            <dl className="grid grid-cols-facts gap-x-5 gap-y-1 px-5 panel-section font-mono text-xs/5 *:[dt]:text-muted-foreground">
              <dt>step_id</dt>
              <dd className="wrap-anywhere select-text">{selected.id}</dd>
              {session !== undefined && (
                <>
                  <dt>session_id</dt>
                  <dd className="wrap-anywhere select-text">{session.id}</dd>
                  <dt>parent_session_id</dt>
                  <dd className="wrap-anywhere select-text">
                    {session.parent_session_id ?? NO_VALUE}
                  </dd>
                  <dt>root_session_id</dt>
                  <dd className="wrap-anywhere select-text">{session.root_session_id}</dd>
                  <dt>harness</dt>
                  <dd className="wrap-anywhere select-text">
                    {[session.harness, session.harness_version]
                      .filter((part) => part !== null)
                      .join(" ")}
                  </dd>
                  <dt>account</dt>
                  <dd className="wrap-anywhere select-text">
                    {session.accounts.length === 0 ? NO_VALUE : session.accounts.join(", ")}
                  </dd>
                  <dt>install</dt>
                  <dd className="wrap-anywhere select-text">
                    {session.installs.length === 0 ? NO_VALUE : session.installs.join(", ")}
                  </dd>
                </>
              )}
              <dt>turn_id</dt>
              <dd className="wrap-anywhere select-text">{selected.turn_id ?? NO_VALUE}</dd>
              <dt>parent_id</dt>
              <dd className="wrap-anywhere select-text">{selected.parent_id ?? NO_VALUE}</dd>
            </dl>
          </div>
        </section>
      )}
    </section>
  );
}

interface RowStyle extends CSSProperties {
  "--offset": string;
}

/** The session's duration in `format`, compact on its row and spaced in the inspector. */
function sessionDurationText(
  session: SessionSummaryOutput,
  runningUntilMs: number | null,
  format: (ms: number) => string,
): string {
  if (session.end !== null) return format(Date.parse(session.end) - Date.parse(session.start));
  if (runningUntilMs !== null) {
    return `${format(runningUntilMs - Date.parse(session.start))} · running`;
  }
  // Without a recorded end, the last activity bounds the observed span.
  if (session.last_activity_at === null) return NO_VALUE;
  const elapsed = Date.parse(session.last_activity_at) - Date.parse(session.start);
  return elapsed > 0 ? format(elapsed) : NO_VALUE;
}

/** The served session aggregate contains the step hierarchy without inventing a timeline step. */
function SessionRootRow({
  id,
  rootId,
  session,
  span,
  ticks,
  runningUntilMs,
  hasChildren,
  isCollapsed,
  isSelected,
  onToggle,
}: {
  id: string;
  rootId: string;
  session: SessionSummaryOutput;
  span: Span;
  ticks: readonly number[];
  runningUntilMs: number | null;
  hasChildren: boolean;
  isCollapsed: boolean;
  isSelected: boolean;
  onToggle: (stepId: string) => void;
}) {
  const startMs = Date.parse(session.start);
  const endMs = session.end === null ? runningUntilMs : Date.parse(session.end);
  const barStyle: BarStyle = {
    "--start": percent(spanFraction(span, startMs)),
    "--width": `max(1px, ${percent(((endMs ?? startMs) - startMs) / Math.max(1, span.endMs - span.startMs))})`,
    "--fill": "",
    "--first-token": "",
  };
  return (
    <StreamRow
      id={id}
      role="treeitem"
      aria-level={1}
      aria-setsize={1}
      aria-posinset={1}
      aria-expanded={hasChildren ? !isCollapsed : undefined}
      aria-selected={isSelected}
      data-step-id={rootId}
      isSelected={isSelected}
      className="absolute inset-x-0 top-0 items-stretch"
    >
      <div className={cn(LABEL_COLUMN, "gap-1.5 px-5")}>
        <TreeRow
          depth={0}
          isExpanded={hasChildren ? !isCollapsed : undefined}
          onToggle={() => onToggle(rootId)}
          toggleLabel={`${isCollapsed ? "Unfold" : "Fold"} the session`}
          icon={
            <SquareTerminalIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />
          }
          className="flex-1"
        >
          Session
        </TreeRow>
        {/* The session's own model-call cost, child sessions aside; its split shows on hover. */}
        <span className="ml-auto shrink-0 pl-2 text-2xs text-muted-foreground tabular-nums max-[1100px]:hidden">
          {!hasOnlyRunData(session) && (
            <>
              <SpendAmount
                cost={session.cost_estimated_nano_usd}
                unpricedLineCount={session.unpriced_line_count}
              />
              {" · "}
            </>
          )}
          {sessionDurationText(session, runningUntilMs, formatCompactDuration)}
        </span>
      </div>
      <div className={LANE_COLUMN}>
        {ticks.map((tickMs) => {
          const tickStyle: LaneStyle = {
            "--at": percent(tickMs / Math.max(1, span.endMs - span.startMs)),
          };
          return (
            <i
              key={tickMs}
              aria-hidden="true"
              className="absolute -inset-y-0.5 left-(--at) w-px bg-grid"
              style={tickStyle}
            />
          );
        })}
        <i
          aria-hidden="true"
          style={barStyle}
          className={cn(
            "absolute top-3 left-(--start) h-1 w-(--width) bg-span-turn",
            session.status === "error" && "bg-critical",
            session.end === null && runningUntilMs !== null && "trace-running",
          )}
        />
      </div>
    </StreamRow>
  );
}

interface BarStyle extends CSSProperties {
  "--start": string;
  "--width": string;
  /** A model call's model color; empty for every other bar, whose class colors it. */
  "--fill": string;
  /** Where a model call's first token arrived, as a share of its bar; empty when unknown. */
  "--first-token": string;
}

interface StepRowViewProps {
  id: string;
  row: StepRow;
  /** Where the row sits in the scrolled list, in pixels. */
  offsetPx: number;
  context: StepContext;
  /** The turn's figures when the row is a turn; null otherwise. */
  turn: TurnFacts | null;
  startMs: number;
  endMs: number;
  runningUntilMs: number | null;
  ticks: readonly number[];
  isSelected: boolean;
  isCollapsed: boolean;
  /** The bar's fill: its kind's span colour or its heat step. */
  fill: LaneFill;
  /** A visual copy of the active turn; the virtual row remains the accessible tree item. */
  isPinned?: boolean;
  /** Folds or unfolds the step's children. */
  onToggle: (stepId: string) => void;
}

function StepRowView({
  id,
  row,
  offsetPx,
  context,
  turn,
  startMs,
  endMs,
  runningUntilMs,
  ticks,
  isSelected,
  isCollapsed,
  fill,
  isPinned = false,
  onToggle,
}: StepRowViewProps) {
  const { step, depth, hasChildren, setSize, posInSet } = row;
  const { detail } = step;
  const totalMs = Math.max(1, endMs - startMs);
  const timing = stepTiming(step, runningUntilMs);
  const fromMs = timing.atMs - startMs;
  const durationMs = stepSpanMs(timing);
  const left = fromMs / totalMs;
  const width = durationMs / totalMs;
  const summary = stepSummary(step, context);
  const isTurn = detail.kind === "turn";
  const isSubagent = detail.kind === "tool_call" && detail.tool_kind === "subagent";
  // A model call's stop reason and a wait's decision stay in the inspector, not the summary line.
  const isSummaryShown = summary !== "" && detail.kind !== "llm_call" && detail.kind !== "wait";
  const isModelBar = detail.kind === "llm_call" && step.status !== "error";
  const rowStyle: RowStyle = {
    "--offset": `${String(offsetPx)}px`,
  };
  // A model call's wait for its first token is the bar's lighter start.
  const firstToken =
    isModelBar && detail.ttft_ms !== null && durationMs > 0
      ? percent(Math.min(1, detail.ttft_ms / durationMs))
      : null;
  const barStyle: BarStyle = {
    "--start": percent(left),
    "--width": `max(1px, ${percent(width)})`,
    "--fill": fill.color,
    "--first-token": firstToken ?? "",
  };
  // The duration sits after the bar, or before it where the bar ends near the right edge.
  const isLabelAfter = left + width < 0.62;
  const isLabelBefore = left > 0.3;
  const labelStyle: LaneStyle = {
    "--at": isLabelAfter ? percent(left + width) : percent(1 - left),
  };
  return (
    <StreamRow
      id={id}
      role="treeitem"
      aria-level={depth + 1}
      aria-setsize={setSize}
      aria-posinset={posInSet}
      aria-selected={isSelected}
      aria-expanded={hasChildren ? !isCollapsed : undefined}
      aria-hidden={isPinned || undefined}
      data-step-id={step.id}
      style={rowStyle}
      isSelected={isSelected}
      // A failed row tints only under the pointer or when selected; its name carries the failure.
      isFailed={step.status === "error"}
      className={cn(
        "inset-x-0 items-stretch",
        isPinned
          ? "sticky top-0 z-4 -mb-7 border-b border-line bg-card"
          : "absolute top-0 translate-y-(--offset)",
      )}
    >
      <div className={cn(LABEL_COLUMN, "gap-1.5 pr-2 pl-5")}>
        {/* The name, its tags and its summary cut short as one line, the summary giving way first. */}
        <TreeRow
          depth={depth}
          isExpanded={hasChildren ? !isCollapsed : undefined}
          onToggle={() => onToggle(step.id)}
          toggleLabel={`${isCollapsed ? "Unfold" : "Fold"} ${stepLabel(step, context)}`}
          icon={<StatusMark step={step} />}
          weight={isTurn ? "medium" : "normal"}
          className="flex-1"
        >
          {/* A model call's raw model id shows in the row's pointer card. */}
          <span className={cn(step.status === "error" && "text-critical")}>
            {stepLabel(step, context)}
          </span>
          <RowTags step={step} />
          {isSummaryShown && (
            <span
              className={cn(
                "ml-1.5 text-muted-foreground",
                !isTurn && !isSubagent && detail.kind !== "compaction" && "font-mono",
              )}
            >
              {summary}
            </span>
          )}
        </TreeRow>
        <span className="ml-auto flex shrink-0 items-center gap-1 pl-2 text-2xs text-muted-foreground tabular-nums max-[1100px]:hidden">
          {(step.detail.kind === "llm_call" || step.detail.kind === "tool_call") &&
            step.slow?.is_slow === true && <Badge variant="slow">slow</Badge>}
          <RowMeta
            step={step}
            turn={turn}
            duration={durationText(step, timing, formatCompactDuration)}
          />
        </span>
      </div>
      <div className={LANE_COLUMN}>
        {ticks.map((tickMs) => {
          const tickStyle: LaneStyle = { "--at": percent(tickMs / totalMs) };
          return (
            <i
              key={tickMs}
              aria-hidden="true"
              className="absolute -inset-y-0.5 left-(--at) w-px bg-grid"
              style={tickStyle}
            />
          );
        })}
        <i
          aria-hidden="true"
          style={barStyle}
          className={cn(
            "absolute left-(--start) w-(--width)",
            isTurn ? "top-3 h-1" : "top-2.25 h-2.5",
            fill.className,
            step.end === null &&
              step.status === "unknown" &&
              runningUntilMs !== null &&
              "trace-running",
          )}
        >
          {firstToken !== null && (
            <i
              className={cn(
                "absolute inset-y-0 left-0 w-(--first-token) rounded-l-xs",
                FIRST_TOKEN_SHADE,
              )}
            />
          )}
        </i>
        {(isLabelAfter || isLabelBefore) && (
          <span
            style={labelStyle}
            className={cn(
              "absolute top-1/2 -translate-y-1/2 text-2xs whitespace-nowrap text-muted-foreground tabular-nums max-sm:hidden",
              isLabelAfter ? "left-(--at) pl-1.5" : "right-(--at) pr-1.5",
            )}
          >
            {durationText(step, timing, formatCompactDuration)}
          </span>
        )}
        {!isLabelAfter && !isLabelBefore && (
          <span className="sr-only">{durationText(step, timing, formatDuration)}</span>
        )}
      </div>
    </StreamRow>
  );
}

/** A step's icon, or the failure or denial that marks it. */
function StatusMark({ step }: { step: TimelineStepOutput }) {
  if (step.status === "error") {
    return (
      <>
        <CircleXIcon aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground" />
        <span className="sr-only">Failed: </span>
      </>
    );
  }
  if (step.status === "denied") {
    return (
      <>
        <BanIcon aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground" />
        <span className="sr-only">Denied: </span>
      </>
    );
  }
  return <StepIcon detail={step.detail} />;
}

/**
 * A row's figures beside its name: a turn's cost in full ink, or a
 * model call's cost, then the step's duration.
 */
function RowMeta({
  step,
  turn,
  duration,
}: {
  step: TimelineStepOutput;
  turn: TurnFacts | null;
  duration: string;
}) {
  const { detail } = step;
  if (turn !== null && turn.calls !== null) {
    return (
      <span>
        <b className="font-medium text-foreground">
          <SpendAmount cost={turn.calls.cost} unpricedLineCount={turn.calls.unpricedLineCount} />
        </b>
        {` · ${duration}`}
      </span>
    );
  }
  if (detail.kind === "llm_call") {
    return (
      <span>
        <SpendAmount
          cost={detail.cost_estimated_nano_usd}
          unpricedLineCount={detail.unpriced_line_count}
        />
        {` · ${duration}`}
      </span>
    );
  }
  return <span>{duration}</span>;
}

/**
 * The tags after a row's name: a denial, and a turn's starter where the harness started it or
 * recorded none, or a queued message superseded it.
 */
function RowTags({ step }: { step: TimelineStepOutput }) {
  const { detail } = step;
  const starter = detail.kind === "turn" ? detail.started_by : undefined;
  // Each tag sits on the line's top, so its 16px box doesn't heighten the name's line and pull the
  // name off its icon's centre.
  return (
    <>
      {step.status === "denied" && (
        // The row's icon already says "Denied" to a screen reader.
        <Badge variant="warning" size="sm" className="ml-1.5 align-top" aria-hidden="true">
          <BanIcon aria-hidden="true" className="size-3" />
          denied
        </Badge>
      )}
      {starter === "harness" && (
        <Badge size="sm" className="ml-1.5 align-top">
          <CpuIcon aria-hidden="true" className="size-3" />
          harness
        </Badge>
      )}
      {starter === null && (
        <Badge size="sm" className="ml-1.5 align-top">
          starter not recorded
        </Badge>
      )}
      {step.status === "superseded" && (
        <Badge size="sm" className="ml-1.5 align-top">
          superseded
        </Badge>
      )}
    </>
  );
}

const clockFormat = new Intl.DateTimeFormat(undefined, {
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hourCycle: "h23",
});

const STARTER_NAMES = { person: "a person", harness: "the harness" } as const;

/** Whether a tool ran, Codex's own verdict apart from its outcome: a command that failed still ran. */
function ranText(hasRun: boolean): string {
  return hasRun ? "ran" : "didn't run";
}

/** The lane and inspector name a running step in place of its changing duration. */
function durationText(
  step: TimelineStepOutput,
  timing: StepTiming,
  format: (ms: number) => string,
): string {
  return step.end === null && timing.durationMs !== null
    ? "running"
    : stepDurationText(timing, format);
}

function slowFacts(slow: TimelineStepOutput["slow"]): Fact[] {
  if (slow === null) return [{ label: "Slow comparison", value: "Unavailable" }];
  return [
    { label: "Slow comparison", value: slow.is_slow ? "Slow" : "At or below p95" },
    { label: "p95 threshold", value: formatDuration(slow.threshold_ms) },
    { label: "Baseline samples", value: formatValue(slow.samples, "count") },
    { label: "Baseline day (UTC)", value: slow.day },
  ];
}

/** A step's facts, every field the timeline holds for its kind, as the selected step shows them. */
function stepFacts(
  step: TimelineStepOutput,
  startMs: number,
  runningUntilMs: number | null,
): Fact[] {
  const timing = stepTiming(step, runningUntilMs);
  const kindNames = {
    turn: "Turn",
    llm_call: "Model call",
    tool_call: "Tool call",
    wait: "Permission wait",
    hook_run: "Hook",
    compaction: "Compaction",
  };
  let kind = kindNames[step.detail.kind];
  if (step.detail.kind === "wait" && step.detail.wait_kind !== "permission")
    kind = "User input wait";
  const common: Fact[] = [
    {
      label: "Kind",
      value: kind,
    },
    {
      label: "Status",
      // An unknown status with an end is a missing outcome, not a missing end.
      value:
        step.status === "unknown" && step.end !== null
          ? "Outcome not recorded"
          : STATUS_LABELS[step.status],
    },
    {
      label: timing.anchor === "completion" ? "Completed" : "Started",
      value: clockFormat.format(timing.atMs),
    },
    { label: "At", value: `+${formatDuration(timing.atMs - startMs)}` },
    { label: "Duration", value: durationText(step, timing, formatDuration) },
  ];
  const text = (value: string | null): string => value ?? NO_VALUE;
  // A model reads as words, its raw id on hover.
  const modelText = (model: string | null): ReactNode =>
    model === null ? NO_VALUE : <TruncatedText tip={model}>{modelName(model)}</TruncatedText>;
  const number = (value: number | null): ReactNode =>
    value === null ? NO_VALUE : formatValue(value, "count");
  const { detail } = step;
  switch (detail.kind) {
    case "turn":
      return [
        ...common,
        {
          label: "Started by",
          value: detail.started_by === null ? "not recorded" : STARTER_NAMES[detail.started_by],
        },
        ...(detail.requested_model === null
          ? []
          : [{ label: "Requested model", value: modelText(detail.requested_model) }]),
        ...(detail.reported_input_tokens === null && detail.reported_output_tokens === null
          ? []
          : [
              { label: "Turn input (incl. cache)", value: number(detail.reported_input_tokens) },
              { label: "Turn output", value: number(detail.reported_output_tokens) },
            ]),
        {
          label: "First token",
          value: detail.codex_ttft_ms === null ? NO_VALUE : formatDuration(detail.codex_ttft_ms),
        },
      ];
    case "llm_call":
      return [
        ...common,
        ...slowFacts(step.slow),
        { label: "Requested model", value: modelText(detail.requested_model) },
        { label: "Served model", value: modelText(detail.served_model) },
        {
          label: "Cost",
          value: (
            <SpendAmount
              cost={detail.cost_estimated_nano_usd}
              unpricedLineCount={detail.unpriced_line_count}
              prefix="inline"
            />
          ),
        },
        {
          label: "Reported cost",
          value:
            detail.cost_reported_nano_usd === null
              ? NO_VALUE
              : moneyText("spent", detail.cost_reported_nano_usd / NANO_USD_PER_USD),
        },
        { label: "Input", value: number(inputTokens(detail.tokens)) },
        {
          label: "First token",
          value: detail.ttft_ms === null ? NO_VALUE : formatDuration(detail.ttft_ms),
        },
        { label: "Stop reason", value: displayTag(text(detail.stop_reason)) },
        { label: "Service tier", value: displayTag(text(detail.service_tier)) },
        { label: "Speed", value: displayTag(text(detail.speed)) },
        { label: "Failed attempts", value: number(detail.failed_attempt_count) },
      ];
    case "tool_call":
      return [
        ...common,
        ...slowFacts(step.slow),
        { label: "Tool", value: detail.name },
        { label: "Runs as", value: displayTag(detail.tool_kind) },
        {
          label: "Category",
          value: displayTag(detail.category ?? "Not declared"),
        },
        { label: "MCP server", value: text(detail.server) },
        { label: "Permission", value: displayTag(text(detail.permission_decision)) },
        { label: "Decided by", value: displayTag(text(detail.decision_source)) },
        { label: "Exit code", value: number(detail.exit_code) },
        {
          label: "Ran",
          value: detail.codex_has_run === null ? NO_VALUE : ranText(detail.codex_has_run),
        },
        {
          label: "Result size",
          value:
            detail.result_size_bytes === null
              ? NO_VALUE
              : countOf(detail.result_size_bytes, "byte"),
        },
        {
          label: "Pipeline",
          value:
            detail.shell_stages.length === 0
              ? NO_VALUE
              : detail.shell_stages
                  .map((stage) =>
                    [stage.program, stage.subcommand].filter((part) => part !== null).join(" "),
                  )
                  .join(" | "),
        },
        {
          label: "Started session",
          value:
            detail.spawned_session_id === null ? (
              NO_VALUE
            ) : (
              <TruncatedText
                render={
                  <Link
                    to="/sessions/$sessionId"
                    params={{ sessionId: detail.spawned_session_id }}
                  />
                }
                tip={detail.spawned_session_id}
                className="hover:underline"
              >
                Open session
              </TruncatedText>
            ),
        },
      ];
    case "wait":
      return [
        ...common,
        { label: "Waited for", value: detail.wait_kind === "permission" ? "permission" : "input" },
        { label: "Decision", value: displayTag(text(detail.permission_decision)) },
        { label: "Decided by", value: displayTag(text(detail.decision_source)) },
      ];
    case "hook_run":
      return [
        ...common,
        { label: "Event", value: detail.event },
        { label: "Command", value: text(detail.command) },
        { label: "Exit code", value: number(detail.exit_code) },
      ];
    case "compaction":
      return [
        ...common,
        { label: "Trigger", value: detail.trigger ?? NO_VALUE },
        { label: "Tokens before", value: number(detail.tokens_before) },
        {
          label: detail.is_tokens_after_estimated ? "Tokens after (estimated)" : "Tokens after",
          value: number(detail.tokens_after),
        },
      ];
    default: {
      const unknown: never = detail;
      throw new Error(`cannot list step facts ${JSON.stringify(unknown)}`);
    }
  }
}

/** Every step as a flame frame, at its depth below the top of its turn, parents before children. */
function flameFrames(
  tree: ReadonlyMap<string | null, readonly TimelineStepOutput[]>,
  timingOf: (step: TimelineStepOutput) => StepTiming,
  fillOf: (step: TimelineStepOutput) => LaneFill,
  nameOf: (step: TimelineStepOutput) => string,
): ReadonlyMap<string, FlameFrame> {
  const frames = new Map<string, FlameFrame>();
  const visit = (parentId: string | null, depth: number) => {
    for (const step of tree.get(parentId) ?? []) {
      // A parent loop the API flags stops here rather than recursing forever.
      if (frames.has(step.id)) continue;
      frames.set(step.id, {
        id: step.id,
        parentId,
        name: nameOf(step),
        ...timingOf(step),
        depth,
        fill: fillOf(step),
        isFailed: step.status === "error",
      });
      visit(step.id, depth + 1);
    }
  };
  visit(null, 0);
  return frames;
}

/**
 * A model call's tokens as one section: the title row with the total, the waffle, then its key, a
 * row per kind in the waffle's order with its swatch, tokens and share, cache write's 5 m and 1 h
 * split on its line. Pointing at a row lights its cells and at a cell its row (`TOKEN_MIX_LINK`).
 */
function TokensByKind({ tokens }: { tokens: TokenCountsOutput }) {
  const kinds = tokenKinds(tokens);
  const total = tokenTotal(tokens);
  return (
    <section aria-label="Tokens by kind" className={cn(TOKEN_MIX_LINK, "panel-section")}>
      {/* The panel's section title, as Attributes', with the total at its end. */}
      <p className="flex items-center justify-between panel-title">
        <span className="flex items-center gap-1">
          Tokens by kind
          <InfoTip label="About tokens by kind">
            scry serves the call&apos;s cost, not the token rates it was priced at or each
            kind&apos;s cost.
          </InfoTip>
        </span>
        <span className="font-normal text-muted-foreground tabular-nums">
          {formatValue(total, "count")}
        </span>
      </p>
      <div className="px-5 pb-2">
        <TokenMix tokens={kinds} fill />
      </div>
      {/* The waffle's key: 28px rows, which light on hover with 4px above and below their text,
          each name whole, its count and share together at the right. The last row's extra 4px
          hangs into the section's foot, so its text ends as far from the rule as the title starts. */}
      <ul aria-label="Tokens by kind" className="-mb-1 text-xs/5 tabular-nums">
        {TOKEN_KINDS.map((kind) => (
          <li
            key={kind.id}
            data-kind-row={kind.id}
            className="flex h-7 items-center gap-2 px-5 hover:bg-accent"
          >
            <Swatch color={kind.color} />
            <span className="shrink-0">{kind.name}</span>
            {kind.id === "cacheWrite" && (
              <span className="shrink-0 whitespace-nowrap text-muted-foreground">
                5 m {formatValue(tokens.cache_write_5m, "count")} · 1 h{" "}
                {formatValue(tokens.cache_write_1h, "count")}
                {tokens.cache_write_unspecified > 0 &&
                  ` · Unspecified ${formatValue(tokens.cache_write_unspecified, "count")}`}
              </span>
            )}
            <span className="ml-auto shrink-0 whitespace-nowrap">
              {formatValue(kinds[kind.id], "count")}
              <span className="text-muted-foreground">
                {" · "}
                {total === 0 ? NO_VALUE : formatShare(kinds[kind.id] / total)}
              </span>
            </span>
          </li>
        ))}
      </ul>
    </section>
  );
}
