import { ModelMark } from "#/components/ui/harness-logo";
import { cn } from "cn";
import type { CostByBillingKindOutput, SessionTurnCostsOutput } from "@scry/api/model";
import { CategoryBarsChart } from "#/components/charts/category-bars-chart";
import { NO_VALUE, countOf, formatCompactDuration, formatValue } from "#/components/charts/format";
import { modelLineColors, seriesColor, withAlpha } from "#/components/charts/palette";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { Swatch } from "#/components/ui/swatch";
import { TOKEN_KINDS, TokenMix } from "#/components/viz/token-mix";
import { modelName } from "#/lib/model-name";
import { HeadedSkeleton } from "#/components/headed-skeleton";
import { Panel } from "#/components/ui/panel";
import { ColumnCell, PHONE_HIDDEN, ShowAllRow, useRowLimit } from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import {
  ROW_LINK,
  Table,
  TableBody,
  TableHead,
  TableHeader,
  TableRow,
  magnitudeColor,
} from "#/components/ui/table";
import {
  BILLING_NAMES,
  SPEND_BASIS_NAMES,
  SPEND_BASIS_PHRASES,
  dollarAmounts,
  isBasisKind,
  moneyText,
  spendText,
  useSpendBasis,
} from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { useIsPhone } from "#/lib/breakpoints";
import { SpendAmount } from "#/components/spend-amount";
import {
  COSTLIEST_CALL_LIMIT,
  TOKEN_BUCKETS,
  contextChart,
  costliestCalls,
  hasOwnBar,
  turnCostChart,
} from "./cost-figures";
import type { CostliestCall, TurnCostData, UnattributedCost } from "./cost-figures";
import { turnCostsState, wholeTimelineState, wholeTimelineSteps } from "./session-queries";
import type { TimelineQuery, TurnCostsQuery } from "./session-queries";
import { stepsSpan } from "./session-steps";

interface SessionCostProps {
  harness: string | null;
  timeline: TimelineQuery;
  /** Stored own/descendant lifetime allocation and its separate processing observations. */
  turnCosts: TurnCostsQuery;
  /** Until when a step with no recorded end runs; null once the session has finished (`stepEndMs`). */
  runningUntilMs: number | null;
  /** The context window of the model at the session's peak, in tokens; null when unknown. */
  contextWindowTokens: number | null;
  /** Whether the session is a child of another, whose agent is a subagent. */
  isChild: boolean;
  /** Opens a step in the Timeline tab. */
  onOpenStep: (stepId: string) => void;
}

/**
 * Where the session's tokens and money went: the input of each model call against the model's
 * window and its expensive calls from the own timeline; turn/model subtotals come from the
 * stored lifetime-allocation reader.
 */
export function SessionCost({
  harness,
  timeline,
  turnCosts,
  runningUntilMs,
  contextWindowTokens,
  isChild,
  onOpenStep,
}: SessionCostProps) {
  const theme = useChartTheme();
  const steps = wholeTimelineSteps(timeline);
  const span = steps === undefined ? null : stepsSpan(steps, runningUntilMs);
  const state = wholeTimelineState(timeline);
  const context =
    steps === undefined || span === null ? null : contextChart(steps, span.startMs, harness);
  const contextModels = [...new Set(context?.models ?? [])];
  // A changed model keeps its own hue; null slots leave every category's original tokens intact.
  const contextSeries =
    context?.series.flatMap((bucket) =>
      contextModels.map((model) => ({
        id: `${model}:${bucket.id}`,
        name: contextModels.length === 1 ? bucket.name : `${modelName(model)}, ${bucket.name}`,
        values: bucket.values.map((tokens, index) =>
          context.models[index] === model ? tokens : null,
        ),
      })),
    ) ?? [];
  // A model change earns its own hue. The shades within each hue still encode token kinds.
  const modelColors =
    contextModels.length > 1 ? modelLineColors(contextModels, theme, "named") : [theme.accent];
  const contextColors =
    context?.series.flatMap((bucket) =>
      modelColors.map((color) =>
        withAlpha(color, TOKEN_BUCKETS.find(({ id }) => id === bucket.id)?.opacity ?? 1),
      ),
    ) ?? [];
  const allocation = turnCosts.data?.data;
  const basis = useSpendBasis();
  const turnCost =
    allocation === undefined ? null : turnCostChart(allocation.items, steps ?? [], basis);
  const turnCostWarnings =
    turnCost === null || allocation === undefined
      ? []
      : turnCostCaveats(turnCost, allocation.coverage, basis);
  const costliest =
    steps === undefined || span === null ? null : costliestCalls(steps, span.startMs, basis);
  // A phone's plot is too narrow for a compaction's label beside the window's.
  const isPhone = useIsPhone();
  const agent = isChild ? "subagent" : "main agent";
  const callsPerBar = context?.callsPerBar ?? 1;
  const turnsPerBar = turnCost?.turnsPerBar ?? 1;
  const contextSub = `the ${agent}'s input tokens${
    callsPerBar > 1 ? `; each bar the largest of ${String(callsPerBar)} calls` : ""
  }`;
  const turnCostSub = `with subagents${
    turnsPerBar > 1 ? `; ${String(turnsPerBar)} turns a bar` : ""
  }`;
  return (
    // The context chart across the page; on a wide screen Cost by turn and its costliest calls,
    // the turns' spend and the calls that made it, side by side (web/DESIGN.md "Page layout").
    <div className="pair-grid flex flex-col section-gap">
      <div className="min-w-0">
        <Panel
          title="Context per model call"
          sub={contextSub}
          body="padded"
          state={state}
          skeleton={<ChartSkeleton label="Context per model call" size="context" />}
        >
          {context !== null && (
            <CategoryBarsChart
              state={{
                status: "success",
                data: {
                  categories: context.categories,
                  series: contextSeries,
                  totalSplit: null,
                },
              }}
              label="Context per model call"
              emptyMessage="No model calls recorded for this session"
              size="context"
              unit="count"
              colorBy="neutral"
              colors={contextColors}
              legend="none"
              yTitle="tokens"
              marks={isPhone ? context.marks.map(({ index }) => ({ index })) : context.marks}
              {...(contextWindowTokens === null
                ? {}
                : {
                    reference: {
                      value: contextWindowTokens,
                      label: `context window, ${formatValue(contextWindowTokens, "count")}`,
                    },
                  })}
            />
          )}
        </Panel>
      </div>
      <div className="min-w-0" data-width="half">
        <Panel
          title="Cost by turn"
          sub={turnCostSub}
          // The info once there are groups, then while a caveat holds its warning, which also says
          // why a chart with no groups may be empty (web/DESIGN.md "States").
          {...(turnCost !== null &&
          allocation !== undefined &&
          (allocation.items.length > 0 || turnCostWarnings.length > 0)
            ? {
                info: (
                  <>
                    {allocation.items.length > 0 && (
                      <InfoTip label="About cost by turn">
                        <TurnCostInfo
                          knownCost={turnCost.pricedLineCount === 0 ? null : turnCost.knownCost}
                          pricedLineCount={turnCost.pricedLineCount}
                          unpricedLineCount={turnCost.unpricedLineCount}
                          unattributed={turnCost.unattributed}
                          sessionCount={allocation.coverage.length}
                        />
                      </InfoTip>
                    )}
                    {turnCostWarnings.length > 0 && (
                      <WarningTip message={turnCostWarnings.join(" ")} />
                    )}
                  </>
                ),
              }
            : {})}
          body="padded"
          layout="fill"
          state={turnCostsState(turnCosts)}
          skeleton={<ChartSkeleton label="Cost by turn" size="default" />}
        >
          {turnCost !== null && (
            <>
              <CategoryBarsChart
                state={{
                  status: "success",
                  data: {
                    categories: turnCost.categories,
                    series: turnCost.series,
                    totalSplit: turnCost.totalSplit,
                  },
                }}
                showLastLabel={turnCost.unattributed.some(({ reason }) => hasOwnBar(reason))}
                label={`${SPEND_BASIS_NAMES[basis]} by turn`}
                size="fill"
                emptyMessage={
                  allocation?.items.length === 0 ? "No stored usage lines" : "No priced usage lines"
                }
                unit="usd"
                moneyKind={basis}
                // A split by model, each in its creator's colour (web/DESIGN.md "Colour").
                colorBy="model"
                legend="values"
                yTitle={`known USD ${SPEND_BASIS_PHRASES[basis]} per turn`}
              />
            </>
          )}
        </Panel>
      </div>
      <div className="min-w-0" data-width="half">
        <Panel
          title="Most expensive calls"
          {...(costliest !== null && costliest.length === COSTLIEST_CALL_LIMIT
            ? { sub: `top ${formatValue(COSTLIEST_CALL_LIMIT, "count")}` }
            : {})}
          body="flush"
          // The table shows its first 10 rows, then Show all.
          skeleton={<HeadedSkeleton rows={10} />}
          // The waffles' key, readable at rest; each waffle's card reads its exact tokens.
          {...(costliest !== null && costliest.length > 0
            ? {
                footer: (
                  <ul className="flex flex-wrap gap-x-4 gap-y-1 text-muted-foreground">
                    {TOKEN_KINDS.map((kind) => (
                      <li key={kind.id} className="inline-flex items-center gap-1.5">
                        <Swatch color={kind.color} />
                        {kind.name}
                      </li>
                    ))}
                  </ul>
                ),
              }
            : {})}
          state={
            costliest?.length === 0 && state.status === "success"
              ? { status: "empty", message: "No priced model call in this session" }
              : state
          }
        >
          {costliest !== null && <CostliestCalls calls={costliest} onOpenStep={onOpenStep} />}
        </Panel>
      </div>
    </div>
  );
}

/** A chart's axes while its data loads, in the panel's padding, at the loaded plot's size. */
function ChartSkeleton({ label, size }: { label: string; size: "context" | "default" }) {
  return (
    <div className="px-5 py-(--section-head-gap)">
      <CategoryBarsChart
        state={{ status: "pending" }}
        label={label}
        emptyMessage=""
        size={size}
        unit="count"
        colorBy="neutral"
        legend="none"
      />
    </div>
  );
}

const UNATTRIBUTED_NAMES = {
  missing_launch_evidence: "Launch evidence missing",
  missing_turn: "Turn unavailable",
  unlisted: "Not listed by Claude Code",
  unexplained: "Model and day unknown",
  ambiguous_path: "Multiple recorded paths",
  cycle: "Cycle in recorded path",
} as const satisfies Record<UnattributedCost["reason"], string>;

/**
 * What the bars of Cost by turn leave out, in plain words, for its warning: usage lines with no
 * price, cost of unknown billing, cost no turn could take, and sessions whose stored records are
 * missing or replaying.
 */
function turnCostCaveats(
  turnCost: Pick<
    TurnCostData,
    "pricedLineCount" | "unpricedLineCount" | "knownCost" | "unattributed"
  >,
  coverage: SessionTurnCostsOutput["coverage"],
  basis: SpendBasis,
): string[] {
  const missing = [
    [
      coverage.filter((row) => row.session_facts_settled_at === null).length,
      "have no stored session facts",
    ],
    [coverage.filter((row) => !row.has_call_batch).length, "have no stored usage"],
    [coverage.filter((row) => !row.has_step_batch).length, "have no stored timeline"],
    [coverage.filter((row) => row.has_active_replay === true).length, "are queued or replaying"],
    [
      coverage.filter((row) => row.has_active_replay === null).length,
      "have an unknown replay status",
    ],
  ] as const;
  return [
    ...(turnCost.pricedLineCount > 0 && turnCost.unpricedLineCount > 0
      ? [
          `${countOf(turnCost.unpricedLineCount, "usage line")} have no price, so the bars leave them out.`,
        ]
      : []),
    // Billing unknown counts only toward the total, so no other basis's bar draws it.
    ...(turnCost.knownCost.unknown > 0 && !isBasisKind("unknown", basis)
      ? [
          `${moneyText("unknown", dollarAmounts(turnCost.knownCost).unknown)} ${BILLING_NAMES.unknown.toLowerCase()} counts only toward the total, so the bars leave it out.`,
        ]
      : []),
    ...turnCost.unattributed
      .filter(({ reason }) => !hasOwnBar(reason))
      .map(
        (cost) =>
          `${cost.pricedLineCount === 0 ? "Unpriced cost" : spendText(dollarAmounts(cost.cost), basis)} has no turn (${UNATTRIBUTED_NAMES[cost.reason].toLowerCase()}), so the bars leave it out.`,
      ),
    ...missing
      .filter(([count]) => count > 0)
      .map(
        ([count, what]) => `${countOf(count, "session")} ${what}, so their turns may be missing.`,
      ),
  ];
}

/**
 * The cost-by-turn tip: the bars' known subtotal with subagents and delegated sessions, the usage
 * lines priced and left out, each turnless cost's lines, and how many sessions' stored records it
 * reads.
 */
function TurnCostInfo({
  knownCost,
  pricedLineCount,
  unpricedLineCount,
  unattributed,
  sessionCount,
}: {
  /** Null when no usage line had a price. */
  knownCost: CostByBillingKindOutput | null;
  pricedLineCount: number;
  unpricedLineCount: number;
  /** The cost no turn could take, per reason, whose lines the bars leave out. */
  unattributed: TurnCostData["unattributed"];
  sessionCount: number;
}) {
  return (
    <>
      <p>
        {knownCost === null ? (
          "No usage line had a price."
        ) : (
          <>
            {unpricedLineCount > 0 ? "Partial priced subtotal" : "Known priced subtotal"}, subagents
            and delegated sessions included:{" "}
            <SpendAmount cost={knownCost} unpricedLineCount={0} prefix="inline" />.
          </>
        )}
      </p>
      <p>
        {countOf(pricedLineCount, "priced usage line")}; stored records of{" "}
        {countOf(sessionCount, "session")}.
      </p>
      <p>{countOf(unpricedLineCount, "unpriced usage line")} left out.</p>
      {unattributed.map((cost) => (
        <p key={cost.reason}>
          {hasOwnBar(cost.reason)
            ? UNATTRIBUTED_NAMES[cost.reason]
            : `No turn (${UNATTRIBUTED_NAMES[cost.reason].toLowerCase()})`}
          : {countOf(cost.pricedLineCount, "priced line")},{" "}
          {countOf(cost.unpricedLineCount, "unpriced line")}.
        </p>
      ))}
    </>
  );
}

type CostliestColumnKey = "call" | "mix" | "tokens" | "cost";

const COSTLIEST_COLUMNS = [
  // The call, the fill column, takes the width the others leave, capped; the waffle
  // keeps its own width, so no call reads across an empty stretch.
  { key: "call", label: "Call", isNumeric: false, className: "" },
  { key: "mix", label: "Tokens by kind", isNumeric: false, className: PHONE_HIDDEN },
  { key: "tokens", label: "Tokens", isNumeric: true, className: "" },
  { key: "cost", label: "Cost", isNumeric: true, className: "" },
] as const satisfies ReadonlyArray<Column<CostliestColumnKey>>;

/** The costliest calls, 10 at a time behind "Show all"; a row opens its call in the Timeline tab. */
function CostliestCalls({
  calls,
  onOpenStep,
}: {
  calls: readonly CostliestCall[];
  onOpenStep: (stepId: string) => void;
}) {
  const theme = useChartTheme();
  const { visible, showAllState } = useRowLimit(calls);
  const costOf = (call: CostliestCall) => call.dollars;
  const costMax = Math.max(0, ...calls.map(costOf));
  return (
    <Table scroll="page" aria-label="Most expensive calls">
      <TableHeader>
        <TableRow>
          {COSTLIEST_COLUMNS.map((column) => (
            <TableHead
              key={column.key}
              variant={column.isNumeric ? "numeric" : "default"}
              className={column.className}
            >
              {column.label}
            </TableHead>
          ))}
        </TableRow>
      </TableHeader>
      <TableBody>
        {visible.map((call) => {
          return (
            <TableRow key={call.step.id}>
              <ColumnCell columns={COSTLIEST_COLUMNS} column="call">
                <span className="flex max-w-legend-measure min-w-0 items-center gap-3">
                  <ModelMark
                    model={call.model}
                    color={seriesColor("model", call.model, 0, theme)}
                  />
                  <button
                    type="button"
                    onClick={() => {
                      onOpenStep(call.step.id);
                    }}
                    aria-label={`Show ${modelName(call.model)} in the timeline`}
                    className={cn(ROW_LINK, "text-left")}
                  >
                    {modelName(call.model)}
                  </button>
                  <span className="shrink-0 text-xs text-muted-foreground tabular-nums">
                    +{formatCompactDuration(call.offsetMs)}
                  </span>
                </span>
              </ColumnCell>
              <ColumnCell columns={COSTLIEST_COLUMNS} column="mix" variant="chart">
                {/* The shared token mix at its own width, above the row's link so its card reads each kind. */}
                <span className="relative z-1 block">
                  <TokenMix tokens={call.tokens} />
                </span>
              </ColumnCell>
              <ColumnCell columns={COSTLIEST_COLUMNS} column="tokens" variant="numeric">
                {call.tokenTotal === 0 ? NO_VALUE : formatValue(call.tokenTotal, "count")}
              </ColumnCell>
              <ColumnCell
                columns={COSTLIEST_COLUMNS}
                column="cost"
                variant="numeric"
                tint={magnitudeColor(costOf(call), costMax)}
              >
                <SpendAmount cost={call.cost} unpricedLineCount={call.unpricedLineCount} />
              </ColumnCell>
            </TableRow>
          );
        })}
        {showAllState !== null && (
          <ShowAllRow columnCount={COSTLIEST_COLUMNS.length} noun="calls" {...showAllState} />
        )}
      </TableBody>
    </Table>
  );
}
