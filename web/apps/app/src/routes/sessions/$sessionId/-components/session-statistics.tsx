import type { CSSProperties, ReactNode } from "react";
import { cn } from "cn";
import CircleXIcon from "lucide-react/icons/circle-x";
import CpuIcon from "lucide-react/icons/cpu";
import { useState } from "react";
import {
  NO_VALUE,
  countOf,
  formatCompactDuration,
  formatDuration,
  formatSentenceDuration,
  formatValue,
} from "#/components/charts/format";
import { seriesColor } from "#/components/charts/palette";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import { InfoTip } from "#/components/ui/info-tip";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { TruncatedText } from "#/components/ui/truncated-text";
import { modelName } from "#/lib/model-name";
import { Skeleton } from "#/components/ui/skeleton";
import { Swatch } from "#/components/ui/swatch";
import { HeadedSkeleton } from "#/components/headed-skeleton";
import { Panel } from "#/components/ui/panel";
import {
  ColumnCell,
  ShowAllRow,
  SortableHeader,
  sortedRows,
  useColumnSort,
  useRowLimit,
} from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import {
  ROW_LINK,
  Table,
  TableBody,
  TableFooter,
  TableHead,
  TableHeader,
  TableRow,
  magnitudeColor,
} from "#/components/ui/table";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { basisAmount, dollarAmounts, presentBillingKinds, useSpendBasis } from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { SpendAmount } from "#/components/spend-amount";
import { wholeTimelineState, wholeTimelineSteps } from "./session-queries";
import type { TimelineQuery } from "./session-queries";
import {
  STEP_GROUPINGS,
  TIME_PARTS,
  NO_COST,
  addedCost,
  callModel,
  stepEndMs,
  stepName,
  stepGroups,
  stepsSpan,
  timePart,
  timeSplit,
  turnDurationText,
} from "./session-steps";
import type { StepContext, StepGroup, StepGrouping, TimePart, TurnFacts } from "./session-steps";
import { PART_FILLS } from "./step-icon";

const PART_NAMES = {
  model: "Model calls",
  tools: "Tools",
  subagents: "Subagents",
  waiting: "Waiting on you",
  hooks: "Hooks and compaction",
  between: "Between calls and turns",
} as const satisfies Record<TimePart, string>;

interface SessionStatisticsProps {
  timeline: TimelineQuery;
  /** Each turn's figures, in start order. */
  turns: readonly TurnFacts[];
  /** Until when a step with no recorded end runs; null once the session has finished (`stepEndMs`). */
  runningUntilMs: number | null;
  /** The session's most-used model, whose creator colour its model calls take; null before it loads. */
  model: string | null;
  /** The context window of the model at the session's peak, in tokens; null when unknown. */
  contextWindowTokens: number | null;
  /** What names each step, as the timeline names it, and each turn's prompt. */
  context: StepContext;
  /** Whether the session is a subagent's, which the subs name in place of the main agent. */
  isChild: boolean;
  /** Opens an exact recorded step in Timeline. */
  onOpenStep: (stepId: string) => void;
}

/**
 * Where the session's time went, as a whole, turn by turn and by the steps' names, from its
 * timeline's steps.
 */
export function SessionStatistics({
  timeline,
  turns,
  runningUntilMs,
  model,
  contextWindowTokens,
  context,
  isChild,
  onOpenStep,
}: SessionStatisticsProps) {
  const theme = useChartTheme();
  const [grouping, setGrouping] = useState<StepGrouping>("name");
  // Model calls and the context's growth take the model's creator colour, as the timeline draws
  // them (web/DESIGN.md "Colour").
  const callColor = seriesColor("model", model ?? "", 0, theme);
  const steps = wholeTimelineSteps(timeline);
  const span = steps === undefined ? null : stepsSpan(steps, runningUntilMs);
  const state = wholeTimelineState(timeline);
  const groups = steps === undefined ? null : stepGroups(steps, grouping, context, runningUntilMs);
  const split =
    steps === undefined || span === null ? null : timeSplit(steps, span, runningUntilMs);
  const agent = isChild ? "subagent" : "main agent";
  return (
    <div className="flex flex-col section-gap">
      <Panel
        title="Where the time went"
        {...(span === null
          ? {}
          : {
              sub: `the ${agent}'s ${formatSentenceDuration(span.endMs - span.startMs)}`,
            })}
        info={
          <InfoTip label="About where the time went">
            Each moment counts once: where parts overlap, waiting on you counts first, then model
            calls, subagents, tools and hooks.
          </InfoTip>
        }
        body="padded"
        state={state}
        skeleton={<TimeSplitSkeleton />}
      >
        {split !== null && span !== null && (
          <TimeSplit
            split={split}
            totalMs={Math.max(1, span.endMs - span.startMs)}
            modelColor={callColor}
          />
        )}
      </Panel>
      <Panel
        title="Turn by turn"
        sub={`the ${agent}'s turns`}
        info={
          <InfoTip label="About turn by turn">
            Every turn&apos;s bar is on one time scale; Context shows the context each turn filled.
          </InfoTip>
        }
        body="flush"
        skeleton={<HeadedSkeleton rows={3} />}
        {...(split === null || turns.length === 0
          ? {}
          : {
              footer: <TurnKey split={split} turns={turns} modelColor={callColor} />,
              // The key ends 16px above the section's bottom, as a padded body does.
              footerClassName: "py-4",
            })}
        state={
          turns.length === 0 && state.status === "success"
            ? { status: "empty", message: "No turns recorded for this session" }
            : state
        }
      >
        {steps !== undefined && (
          <TurnTable
            turns={turns}
            runningUntilMs={runningUntilMs}
            prompts={context.prompts}
            modelColor={callColor}
            contextWindowTokens={contextWindowTokens}
            onOpenStep={onOpenStep}
          />
        )}
      </Panel>
      <Panel
        title="Steps"
        {...(groups === null
          ? {}
          : {
              sub: `${countOf(
                groups.reduce((sum, group) => sum + group.count, 0),
                "step",
              )}${grouping === "model" ? ", model calls only" : ""}`,
            })}
        body="flush"
        state={state}
        skeleton={<HeadedSkeleton rows={5} />}
        actions={
          <ToggleGroup
            variant="segmented"
            aria-label="Group by"
            value={[grouping]}
            onValueChange={([pressed]) => {
              const next = STEP_GROUPINGS.find((candidate) => candidate === pressed);
              if (next !== undefined) setGrouping(next);
            }}
          >
            {STEP_GROUPINGS.map((option) => (
              <ToggleGroupItem key={option} value={option}>
                {GROUPINGS[option].label}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
        }
      >
        {groups !== null && (
          <GroupTable
            groups={groups}
            grouping={grouping}
            models={
              new Set(
                steps?.flatMap((step) =>
                  step.detail.kind === "llm_call" ? [callModel(step.detail) ?? ""] : [],
                ),
              )
            }
            modelColor={(name) => seriesColor("model", name, 0, theme)}
            onOpenGroup={(name) => {
              const byId = new Map(steps?.map((step) => [step.id, step]));
              const first = steps?.find(
                (step) =>
                  step.detail.kind !== "turn" &&
                  stepName(step, context) === name &&
                  !(
                    step.detail.kind === "wait" &&
                    step.parent_id !== null &&
                    byId.get(step.parent_id)?.detail.kind === "tool_call"
                  ),
              );
              if (first !== undefined) onOpenStep(first.id);
            }}
          />
        )}
      </Panel>
    </div>
  );
}

// Each grouping's label on its switch and column, and its groups' noun on the "Show all" row.
const GROUPINGS = {
  name: { label: "Name", noun: "names" },
  category: { label: "Category", noun: "categories" },
  kind: { label: "Kind", noun: "kinds" },
  model: { label: "Model", noun: "models" },
} as const satisfies Record<StepGrouping, { label: string; noun: string }>;

// The columns dropped below a 1100px window, as the page's other narrow layouts drop theirs.
const BELOW_1100_HIDDEN = "max-[1100px]:hidden";

type GroupColumnKey =
  | "group"
  | "count"
  | "errors"
  | "denied"
  | "total"
  | "self"
  | "waiting"
  | "average"
  | "tokens"
  | "cost"
  | "share";

/** A Statistics column: its header and width, its cell, and what it sorts by. */
interface GroupColumn extends Column<GroupColumnKey> {
  readonly cell: (group: StepGroup) => ReactNode;
  readonly sortValue: (group: StepGroup) => number | string | null;
}

/** A count that reads `0` in `fg-3`, so the rows with some stand out. */
function countCell(count: number): ReactNode {
  return count === 0 ? <span className="text-fg-3">0</span> : formatValue(count, "count");
}

/** The table cell variant a column's cells take: figures, the share's bar, or text. */
function cellVariant(column: { key: string; isNumeric: boolean }): "numeric" | "chart" | "default" {
  if (column.isNumeric) return "numeric";
  return column.key === "share" ? "chart" : "default";
}

/**
 * The Statistics columns over groups whose self time sums to `selfTotalMs`; `groupCell` draws a
 * group's name.
 */
function groupColumns(
  label: string,
  selfTotalMs: number,
  basis: SpendBasis,
  groupCell: (group: StepGroup) => ReactNode,
): GroupColumn[] {
  return [
    {
      key: "group",
      label,
      isNumeric: false,
      // The name sizes within bounds; the share bar, the visual column, takes the spare width.
      className: "",
      cell: groupCell,
      sortValue: (group) => group.id,
    },
    {
      key: "count",
      label: "Count",
      isNumeric: true,
      className: "",
      cell: (group) => formatValue(group.count, "count"),
      sortValue: (group) => group.count,
    },
    {
      key: "errors",
      label: "Errors",
      isNumeric: true,
      className: "",
      cell: (group) =>
        group.errorCount === 0 ? (
          countCell(0)
        ) : (
          <span className="text-critical">{formatValue(group.errorCount, "count")}</span>
        ),
      sortValue: (group) => group.errorCount,
    },
    {
      key: "denied",
      label: "Denied",
      isNumeric: true,
      className: BELOW_1100_HIDDEN,
      cell: (group) => countCell(group.deniedCount),
      sortValue: (group) => group.deniedCount,
    },
    {
      key: "total",
      label: "Total",
      isNumeric: true,
      className: "",
      info: (
        <InfoTip label="About total">
          Includes permission waits. Totals and averages leave out steps with no recorded end once
          the session stops.
        </InfoTip>
      ),
      cell: (group) => (group.timedCount === 0 ? NO_VALUE : formatCompactDuration(group.totalMs)),
      sortValue: (group) => (group.timedCount === 0 ? null : group.totalMs),
    },
    {
      key: "self",
      label: "Self",
      isNumeric: true,
      className: BELOW_1100_HIDDEN,
      info: <InfoTip label="About self">Leaves out waits and the steps inside.</InfoTip>,
      cell: (group) => (group.timedCount === 0 ? NO_VALUE : formatCompactDuration(group.selfMs)),
      sortValue: (group) => (group.timedCount === 0 ? null : group.selfMs),
    },
    {
      key: "waiting",
      label: "Waiting",
      isNumeric: true,
      className: BELOW_1100_HIDDEN,
      cell: (group) =>
        group.waitingMs === 0 ? countCell(0) : formatCompactDuration(group.waitingMs),
      sortValue: (group) => group.waitingMs,
    },
    {
      key: "average",
      label: "Average",
      isNumeric: true,
      className: BELOW_1100_HIDDEN,
      cell: (group) =>
        group.timedCount === 0 ? NO_VALUE : formatCompactDuration(group.totalMs / group.timedCount),
      sortValue: (group) => (group.timedCount === 0 ? null : group.totalMs / group.timedCount),
    },
    {
      key: "tokens",
      label: "Tokens",
      isNumeric: true,
      className: BELOW_1100_HIDDEN,
      cell: (group) => (group.tokens === 0 ? NO_VALUE : formatValue(group.tokens, "count")),
      sortValue: (group) => group.tokens,
    },
    {
      key: "cost",
      label: "Cost",
      isNumeric: true,
      className: "",
      info: (
        <InfoTip label="About cost">
          What the model calls billed; the Tools page estimates tool costs.
        </InfoTip>
      ),
      cell: (group) =>
        presentBillingKinds(dollarAmounts(group.cost)).length === 0 &&
        group.unpricedLineCount === 0 ? (
          NO_VALUE
        ) : (
          <SpendAmount cost={group.cost} unpricedLineCount={group.unpricedLineCount} />
        ),
      sortValue: (group) => basisAmount(dollarAmounts(group.cost), basis),
    },
    {
      key: "share",
      label: "Share of self time",
      isNumeric: false,
      // The bars take the spare width, so no name reads across a gap to its figures.
      isFill: true,
      className: `min-w-60 ${BELOW_1100_HIDDEN}`,
      heading: (
        <span aria-hidden="true" className="pl-4">
          Share of self time
        </span>
      ),
      cell: (group) => {
        if (group.timedCount === 0) return NO_VALUE;
        const share = group.selfMs / Math.max(1, selfTotalMs);
        return (
          <span className="flex items-center gap-3 pl-2">
            <span aria-hidden="true" className="relative h-1.5 flex-1 bg-bg-3">
              <Stretch start={0} width={share} fill="" className="inset-y-0 bg-fg-3" />
            </span>
            <span className="w-11 text-right text-2xs text-muted-foreground tabular-nums">
              {shareText(share)}
            </span>
          </span>
        );
      },
      sortValue: (group) => (group.timedCount === 0 ? null : group.selfMs),
    },
  ];
}

/**
 * The session's steps by group, most self time first, each with its counts, times, tokens, cost and
 * share of the session's self time; past 10 groups, the rest fold behind a "Show all" row.
 */
function GroupTable({
  groups,
  grouping,
  models,
  modelColor,
  onOpenGroup,
}: {
  groups: readonly StepGroup[];
  grouping: StepGrouping;
  /** The models the session's calls ran on, whose groups show as models. */
  models: ReadonlySet<string>;
  modelColor: (model: string) => string;
  onOpenGroup: (name: string) => void;
}) {
  const selfTotalMs = groups.reduce((sum, group) => sum + group.selfMs, 0);
  const basis = useSpendBasis();
  const columns = groupColumns(GROUPINGS[grouping].label, selfTotalMs, basis, (group) => {
    // A model's group, under any grouping that names it, reads as the model: its swatch and name,
    // the raw id on hover.
    const modelCell =
      grouping === "model" || models.has(group.id) ? (
        <span className="flex min-w-0 items-center gap-2">
          <PartSwatch part="model" modelColor={modelColor(group.id)} />
          <TruncatedText tip={group.id}>{modelName(group.id)}</TruncatedText>
        </span>
      ) : null;
    if (grouping === "model") return modelCell;
    if (grouping === "name")
      return (
        // Opens the first step of the name in the timeline; a cut name shows whole on hover.
        <TruncatedText
          render={
            <button
              type="button"
              aria-label={`Show the first ${group.id} step in the timeline`}
              onClick={() => onOpenGroup(group.id)}
            />
          }
          variant="row-link"
          className="text-left hover:underline"
        >
          {modelCell ?? group.id}
        </TruncatedText>
      );
    return (
      <TruncatedText className={cn(grouping === "category" && "font-mono text-xs")}>
        {group.id}
      </TruncatedText>
    );
  });
  const { sort, headerSort } = useColumnSort({
    initial: { key: "total", direction: "descending" },
    columns,
  });
  const sortColumn = columns.find((column) => column.key === sort.key);
  const sorted =
    sortColumn === undefined ? [] : sortedRows(groups, sortColumn.sortValue, sort.direction);
  const { visible, showAllState } = useRowLimit(sorted, { view: grouping });
  // Cost is the one tinted column (web/DESIGN.md "Colour"); Errors reads red as text.
  const costOf = (group: StepGroup) => basisAmount(dollarAmounts(group.cost), basis);
  const costMax = Math.max(0, ...groups.map(costOf));
  const tintOf = (key: GroupColumnKey, group: StepGroup) => {
    if (key === "cost") return magnitudeColor(costOf(group), costMax);
    return undefined;
  };
  let count = 0;
  let timedCount = 0;
  let errorCount = 0;
  let deniedCount = 0;
  let selfMs = 0;
  let waitingMs = 0;
  let tokens = 0;
  let cost = NO_COST;
  let unpricedLineCount = 0;
  for (const group of groups) {
    count += group.count;
    timedCount += group.timedCount;
    errorCount += group.errorCount;
    deniedCount += group.deniedCount;
    selfMs += group.selfMs;
    waitingMs += group.waitingMs;
    tokens += group.tokens;
    cost = addedCost(cost, group.cost);
    unpricedLineCount += group.unpricedLineCount;
  }
  const total: StepGroup = {
    id: countOf(groups.length, "group"),
    count,
    timedCount,
    errorCount,
    deniedCount,
    // A step's total holds the steps inside it, so the groups' totals would count those twice;
    // self and waiting split the time without overlap.
    totalMs: selfMs + waitingMs,
    selfMs,
    waitingMs,
    tokens,
    cost,
    unpricedLineCount,
  };
  return (
    <Table scroll="page" aria-label="Steps">
      <SortableHeader columns={columns} headerSort={headerSort} />
      <TableBody>
        {visible.map((group) => (
          <TableRow key={group.id} tabIndex={grouping === "name" ? undefined : 0}>
            {columns.map((column) => (
              <ColumnCell
                key={column.key}
                columns={columns}
                column={column.key}
                variant={cellVariant(column)}
                tint={tintOf(column.key, group)}
              >
                {column.cell(group)}
              </ColumnCell>
            ))}
          </TableRow>
        ))}
        {showAllState !== null && (
          <ShowAllRow
            columnCount={columns.length}
            noun={GROUPINGS[grouping].noun}
            {...showAllState}
          />
        )}
      </TableBody>
      {groups.length > 0 && (
        // The totals end the section, whose seam closes them: no rule of their own under them.
        <TableFooter variant="plain" bottom="seam">
          <TableRow>
            {columns.map((column) => {
              let reading: ReactNode = null;
              if (column.key === "group") reading = total.id;
              else if (column.key !== "average" && column.key !== "share")
                reading = column.cell(total);
              return (
                <ColumnCell
                  key={column.key}
                  columns={columns}
                  column={column.key}
                  variant={column.isNumeric ? "numeric" : "default"}
                >
                  {reading}
                </ColumnCell>
              );
            })}
          </TableRow>
        </TableFooter>
      )}
    </Table>
  );
}

/** The time split while the steps load: its 12px bar and its legend's line, at the loaded size. */
function TimeSplitSkeleton() {
  return (
    <div aria-hidden="true" className="px-5 py-(--section-head-gap)">
      <Skeleton className="mt-1 h-3 w-full" />
      <div className="flex gap-x-5 pt-2">
        {([28, 24, 24, 40] as const).map((width, index) => (
          <span key={`part-${String(index)}`} className="flex h-4 items-center">
            <Skeleton className="h-3" width={width} />
          </span>
        ))}
      </div>
    </div>
  );
}

/**
 * One bar of the session's time split by part, over the list of parts it draws; pointing at a part
 * or its legend item dims the others in both.
 */
function TimeSplit({
  split,
  totalMs,
  modelColor,
}: {
  split: Record<TimePart, number>;
  totalMs: number;
  modelColor: string;
}) {
  const parts = TIME_PARTS.filter((part) => split[part] > 0);
  const [pointed, setPointed] = useState<TimePart | null>(null);
  const linked = (part: TimePart) => ({
    onPointerEnter: () => setPointed(part),
    onPointerLeave: () => setPointed(null),
    className: cn(pointed !== null && pointed !== part && "opacity-30"),
  });
  return (
    <>
      <div aria-hidden="true" className="mt-1 flex h-3 gap-0.5">
        {parts.map((part) => (
          <SplitPart
            key={part}
            part={part}
            ms={split[part]}
            modelColor={modelColor}
            {...linked(part)}
          />
        ))}
      </div>
      <ul className="flex flex-wrap gap-x-5 gap-y-1 pt-2 text-xs text-muted-foreground">
        {parts.map((part) => {
          const { className, ...handlers } = linked(part);
          return (
            <li
              key={part}
              {...handlers}
              className={cn("inline-flex items-center gap-1.5", className)}
            >
              <PartSwatch part={part} modelColor={modelColor} />
              {PART_NAMES[part]}
              <span className="font-medium text-foreground tabular-nums">
                {formatCompactDuration(split[part])}
              </span>
              <span className="text-muted-foreground tabular-nums">
                {shareText(split[part] / totalMs)}
              </span>
            </li>
          );
        })}
      </ul>
    </>
  );
}

/** A turn's context change, as its tooltip words it. */
function contextChange(first: number, last: number): string {
  if (last < first) return `compacted, −${formatValue(first - last, "count")}`;
  return last === first ? "none" : `+${formatValue(last - first, "count")}`;
}

type TurnColumnKey = "turn" | "time" | "context" | "cost" | "duration";

// Each column as wide as its content (the shared table's rule), the turn's prompt the fill column,
// cut short, and the bars at fixed widths: Time in the turn's one scale at 320px, Context's at 224px.
const TURN_COLUMNS = [
  {
    key: "turn",
    label: "Turn",
    isNumeric: false,
    className: "pr-1.25 min-[1101px]:pr-3",
  },
  {
    key: "time",
    label: "Time in the turn",
    isNumeric: false,
    className: "w-80 px-3 max-[1100px]:w-48 max-[1100px]:px-1.25",
  },
  {
    key: "context",
    label: "Context",
    isNumeric: false,
    className: "w-56 px-3 max-[1100px]:hidden",
  },
  { key: "cost", label: "Cost", isNumeric: true, className: "px-3 max-[1100px]:hidden" },
  {
    key: "duration",
    label: "Duration",
    isNumeric: true,
    className: "w-23 pl-3 max-[1100px]:w-19.25 max-[1100px]:pl-1.25",
  },
] as const satisfies ReadonlyArray<Column<TurnColumnKey>>;

interface TurnTableProps {
  turns: readonly TurnFacts[];
  runningUntilMs: number | null;
  prompts: ReadonlyMap<string, string>;
  modelColor: string;
  contextWindowTokens: number | null;
  onOpenStep: (stepId: string) => void;
}

/**
 * Each turn's time on one shared scale, led in by the person's time before its prompt, beside the
 * context it carried and what it cost: which request was slow, and which one filled the context.
 */
function TurnTable({
  turns,
  runningUntilMs,
  prompts,
  modelColor,
  contextWindowTokens,
  onOpenStep,
}: TurnTableProps) {
  const theme = useChartTheme();
  const leads = turns.map((turn, index) => {
    const previous = turns[index - 1];
    return previous?.durationMs == null ? 0 : Math.max(0, turn.startMs - previous.endMs);
  });
  const scaleMs = Math.max(
    1,
    ...turns.map((turn, index) => (leads[index] ?? 0) + turn.endMs - turn.startMs),
  );
  const contextScale =
    contextWindowTokens ?? Math.max(1, ...turns.map((turn) => turn.context?.last ?? 0));
  const at = (ms: number) => ms / scaleMs;
  const share = (tokens: number) => Math.min(tokens, contextScale) / contextScale;
  // Turns read in order; a header sorts them by its column, Time in the turn by the turn's length.
  const { sort, headerSort } = useColumnSort<TurnColumnKey>({
    initial: { key: "turn", direction: "ascending" },
    columns: TURN_COLUMNS,
  });
  const basis = useSpendBasis();
  const costOf = (turn: TurnFacts) =>
    turn.calls === null ? null : basisAmount(dollarAmounts(turn.calls.cost), basis);
  const costMax = Math.max(0, ...turns.map((turn) => costOf(turn) ?? 0));
  const rows = sortedRows(
    turns.map((turn, index) => ({ id: turn.step.id, turn, index })),
    ({ turn, index }) => {
      if (sort.key === "turn") return index;
      if (sort.key === "context") return turn.context?.last ?? null;
      if (sort.key === "cost") return costOf(turn);
      return turn.durationMs;
    },
    sort.direction,
  );
  return (
    <Table scroll="page">
      <TableHeader>
        <TableRow>
          {TURN_COLUMNS.map((column) => (
            <TableHead
              key={column.key}
              variant={column.isNumeric ? "numeric" : "default"}
              // oxlint-disable-next-line shadcn/require-static-classes -- each column's class is a static string in the column list
              className={column.className}
              // The turns' bars take the spare width, so no prompt reads across a gap to its figures.
              isFill={column.key === "time"}
              sort={headerSort(column)}
            >
              {turnColumnLabel(column.key, column.label, scaleMs, contextWindowTokens)}
            </TableHead>
          ))}
        </TableRow>
      </TableHeader>
      <TableBody>
        {rows.map(({ turn, index }) => {
          const lead = leads[index] ?? 0;
          const prompt = prompts.get(turn.step.id);
          // A step stays on its turn's track: an open step of a turn that has ended stops at that
          // end, not at the running session's last moment.
          const inTurn = (ms: number) => Math.min(turn.endMs, Math.max(turn.startMs, ms));
          const isHarnessTurn =
            turn.step.detail.kind === "turn" && turn.step.detail.started_by === "harness";
          return (
            <TableRow key={turn.step.id}>
              <ColumnCell columns={TURN_COLUMNS} column="turn">
                <span className="flex min-w-0 items-center gap-2">
                  <button
                    type="button"
                    className={cn(
                      ROW_LINK,
                      "flex max-w-96 min-w-0 items-center gap-2 text-left hover:underline",
                    )}
                    aria-label={`Show turn ${String(turn.number)} in the timeline: ${prompt ?? ""}`}
                    onClick={() => onOpenStep(turn.step.id)}
                  >
                    <span className="w-3.5 shrink-0 text-2xs text-muted-foreground tabular-nums">
                      {turn.number}
                    </span>
                    {isHarnessTurn && (
                      <CpuIcon
                        aria-hidden="true"
                        className="size-3.25 shrink-0 text-muted-foreground"
                      />
                    )}
                    <TruncatedText
                      className={cn(
                        "max-[1100px]:hidden",
                        isHarnessTurn && "text-muted-foreground",
                      )}
                    >
                      {prompt ?? `Turn ${String(turn.number)}`}
                    </TruncatedText>
                  </button>
                  {turn.errorCount > 0 && (
                    <span className="ml-auto inline-flex shrink-0 items-center gap-1 text-2xs text-critical tabular-nums">
                      <CircleXIcon aria-hidden="true" className="size-3" />
                      {turn.errorCount}
                      <span className="sr-only">
                        {turn.errorCount === 1 ? " error" : " errors"}
                      </span>
                    </span>
                  )}
                </span>
              </ColumnCell>
              <ColumnCell columns={TURN_COLUMNS} column="time" variant="chart">
                {/* The turn's time by part in a card, each part's own colour and sum. */}
                <Tooltip>
                  <TooltipTrigger render={<span className="relative z-1 block cursor-default" />}>
                    <span aria-hidden="true" className="relative block h-3">
                      {lead > 0 && (
                        <Stretch
                          start={0}
                          width={at(lead)}
                          fill=""
                          className="top-1.5 border-t border-dashed border-fg-3"
                        />
                      )}
                      <Stretch
                        start={at(lead)}
                        width={at(turn.endMs - turn.startMs)}
                        fill=""
                        className="top-1.25 h-0.5 bg-bg-3"
                      />
                      {turn.laneSteps.map((step) => {
                        const part = timePart(step);
                        const begunMs = inTurn(Date.parse(step.start));
                        // A step with no end recorded draws as a point at its start.
                        const endedMs = inTurn(stepEndMs(step, runningUntilMs) ?? begunMs);
                        const isFailed = step.status === "error";
                        return part === null ? null : (
                          <Stretch
                            key={step.id}
                            start={at(lead + begunMs - turn.startMs)}
                            width={at(endedMs - begunMs)}
                            // A model call in its model's creator colour, as the waterfall draws it.
                            fill={
                              part === "model" && !isFailed && step.detail.kind === "llm_call"
                                ? seriesColor("model", callModel(step.detail) ?? "", 0, theme)
                                : ""
                            }
                            className={cn("top-0 h-3", isFailed ? "bg-critical" : PART_FILLS[part])}
                          />
                        );
                      })}
                    </span>
                  </TooltipTrigger>
                  <TooltipContent>
                    <CardTitle>
                      Turn {turn.number}, {turnDurationText(turn)}
                    </CardTitle>
                    {lead > 0 && (
                      <CardRow name="You, before the prompt">{formatCompactDuration(lead)}</CardRow>
                    )}
                    {TIME_PARTS.map((part) => {
                      const ms = turn.laneSteps
                        .filter((step) => timePart(step) === part)
                        .reduce(
                          (sum, step) =>
                            sum +
                            inTurn(stepEndMs(step, runningUntilMs) ?? Date.parse(step.start)) -
                            inTurn(Date.parse(step.start)),
                          0,
                        );
                      return ms <= 0 ? null : (
                        <CardRow
                          key={part}
                          name={PART_NAMES[part]}
                          swatch={<PartSwatch part={part} modelColor={modelColor} />}
                        >
                          {formatCompactDuration(ms)}
                        </CardRow>
                      );
                    })}
                  </TooltipContent>
                </Tooltip>
              </ColumnCell>
              <ColumnCell columns={TURN_COLUMNS} column="context" variant="chart">
                {turn.context === null ? null : (
                  // The context at the turn's start in slate, what it grew by in the model's
                  // colour, what a compaction cut as an outlined box, or a hairline where it held;
                  // the card reads the start and end (web/DESIGN.md "Charts").
                  <Tooltip>
                    <TooltipTrigger
                      render={
                        <span className="relative z-1 flex cursor-default items-center gap-2" />
                      }
                    >
                      <span aria-hidden="true" className="relative h-2 flex-1 bg-bg-3">
                        <Stretch
                          start={0}
                          width={share(Math.min(turn.context.first, turn.context.last))}
                          fill=""
                          className="inset-y-0 bg-neutral-3"
                        />
                        {turn.context.last === turn.context.first ? (
                          <Stretch
                            start={share(turn.context.last)}
                            width={0}
                            fill=""
                            className="-inset-y-0.5 bg-foreground"
                          />
                        ) : (
                          <Stretch
                            start={share(Math.min(turn.context.first, turn.context.last))}
                            width={share(Math.abs(turn.context.last - turn.context.first))}
                            fill={
                              turn.context.last > turn.context.first ? growthColor(modelColor) : ""
                            }
                            className={cn(
                              "inset-y-0",
                              turn.context.last < turn.context.first &&
                                "ring-1 ring-muted-foreground ring-inset",
                            )}
                          />
                        )}
                      </span>
                      <span className="w-10 shrink-0 text-right text-2xs text-muted-foreground tabular-nums">
                        {formatValue(turn.context.last, "count")}
                      </span>
                    </TooltipTrigger>
                    <TooltipContent>
                      <CardTitle>Context, turn {turn.number}</CardTitle>
                      <CardRow name="At the start">
                        {formatValue(turn.context.first, "count")}
                      </CardRow>
                      <CardRow name="At the end">{formatValue(turn.context.last, "count")}</CardRow>
                      <CardRow name="Change">
                        {contextChange(turn.context.first, turn.context.last)}
                      </CardRow>
                    </TooltipContent>
                  </Tooltip>
                )}
              </ColumnCell>
              <ColumnCell
                columns={TURN_COLUMNS}
                column="cost"
                variant="numeric"
                tint={magnitudeColor(costOf(turn) ?? 0, costMax)}
              >
                {turn.calls === null ? (
                  NO_VALUE
                ) : (
                  <SpendAmount
                    cost={turn.calls.cost}
                    unpricedLineCount={turn.calls.unpricedLineCount}
                  />
                )}
              </ColumnCell>
              <ColumnCell columns={TURN_COLUMNS} column="duration" variant="numeric">
                {turnDurationText(turn)}
              </ColumnCell>
            </TableRow>
          );
        })}
      </TableBody>
    </Table>
  );
}

function turnColumnLabel(
  key: TurnColumnKey,
  label: string,
  scaleMs: number,
  contextWindowTokens: number | null,
): ReactNode {
  if (key === "time")
    return (
      <span className="relative block h-4 min-w-24 flex-1 text-2xs tabular-nums">
        {/* The scale's ends only: a middle label would collide with them in a narrow column. */}
        <span className="sr-only">Time, on a scale of {formatDuration(scaleMs)}</span>
        <span aria-hidden="true" className="absolute left-0">
          0
        </span>
        <span aria-hidden="true" className="absolute right-0">
          {formatCompactDuration(scaleMs)}
        </span>
      </span>
    );
  if (key === "context" && contextWindowTokens !== null) {
    return `Context, of ${formatValue(contextWindowTokens, "count")}`;
  }
  return label;
}

interface FillStyle extends CSSProperties {
  /** A model's color; empty where the element's class colors it. */
  "--fill": string;
}

interface StretchStyle extends FillStyle {
  "--start": string;
  "--width": string;
}

/**
 * A mark on a track, from `start` for `width`, each a fraction of the track and at least 1px
 * wide, in `fill` or in its class's color where `fill` is empty.
 */
function Stretch({
  start,
  width,
  fill,
  className,
}: {
  start: number;
  width: number;
  fill: string;
  className: string;
}) {
  const style: StretchStyle = {
    "--start": `${String(start * 100)}%`,
    "--width": `max(1px, ${String(width * 100)}%)`,
    "--fill": fill,
  };
  return (
    <i
      aria-hidden="true"
      style={style}
      className={cn("absolute left-(--start) w-(--width)", className, fill !== "" && "bg-(--fill)")}
    />
  );
}

interface PartStyle extends FillStyle {
  "--grow": string;
}

/** One part of the time split's bar, as wide as its share of the session. */
function SplitPart({
  part,
  ms,
  modelColor,
  className,
  ...pointer
}: {
  part: TimePart;
  ms: number;
  modelColor: string;
  className: string;
  onPointerEnter: () => void;
  onPointerLeave: () => void;
}) {
  const style: PartStyle = { "--grow": String(ms), "--fill": part === "model" ? modelColor : "" };
  return (
    <i
      style={style}
      className={cn(
        "min-w-0.5 grow-(--grow)",
        part === "model" ? "bg-(--fill)" : PART_FILLS[part],
        className,
      )}
      {...pointer}
    />
  );
}

/**
 * The model's colour one step apart, for the context it grew by in a turn: lighter on the dark
 * ground, darker on the light one, where a lighter step would fall under 3:1 against the card.
 */
function growthColor(modelColor: string): string {
  return `light-dark(color-mix(in srgb, ${modelColor} 70%, var(--foreground)), color-mix(in srgb, ${modelColor} 70%, white))`;
}

function PartSwatch({ part, modelColor }: { part: TimePart; modelColor: string }) {
  if (part === "model") return <Swatch color={modelColor} />;
  // A part's own fill, as its bars take, so the ring and hatch of subagents and waiting show too.
  return <i aria-hidden="true" className={cn("size-2 shrink-0", PART_FILLS[part])} />;
}

/** A 0–1 share to one decimal place: `12.3%`. */
function shareText(share: number): string {
  return `${(share * 100).toFixed(1)}%`;
}

/**
 * The Turn by turn key: the parts its tracks show, a failure's red where a step failed, and the
 * dashed lead-in where a person took time before a later prompt.
 */
function TurnKey({
  split,
  turns,
  modelColor,
}: {
  split: Record<TimePart, number>;
  turns: readonly TurnFacts[];
  modelColor: string;
}) {
  const hasFailure = turns.some((turn) => turn.laneSteps.some((step) => step.status === "error"));
  return (
    <ul className="flex flex-wrap gap-x-5 gap-y-1 text-muted-foreground">
      {TIME_PARTS.filter((part) => part !== "between" && split[part] > 0).map((part) => (
        <li key={part} className="inline-flex items-center gap-1.5">
          <PartSwatch part={part} modelColor={modelColor} />
          {PART_NAMES[part]}
        </li>
      ))}
      {hasFailure && (
        <li className="inline-flex items-center gap-1.5">
          <Swatch color="var(--critical)" />
          Failed
        </li>
      )}
      {turns.length > 1 && (
        <li className="inline-flex items-center gap-1.5">
          <i
            aria-hidden="true"
            className="w-2 shrink-0 border-t border-dashed border-muted-foreground"
          />
          You, before the prompt
        </li>
      )}
      {/* The Context column's marks. */}
      {turns.some((turn) => turn.context !== null) && (
        <>
          <li className="inline-flex items-center gap-1.5">
            <Swatch color="var(--neutral-3)" />
            Context at the turn&apos;s start
          </li>
          <li className="inline-flex items-center gap-1.5">
            <Swatch color={growthColor(modelColor)} />
            Context growth in the turn
          </li>
          <li className="inline-flex items-center gap-1.5">
            <i
              aria-hidden="true"
              className="size-2 shrink-0 ring-1 ring-muted-foreground ring-inset"
            />
            Shrank (compaction)
          </li>
          <li className="inline-flex items-center gap-1.5">
            <i aria-hidden="true" className="h-2 w-px shrink-0 bg-foreground" />
            No change
          </li>
        </>
      )}
    </ul>
  );
}
