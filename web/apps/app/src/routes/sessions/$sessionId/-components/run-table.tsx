import { NO_VALUE, formatValue } from "#/components/charts/format";
import { HeadedSkeleton } from "#/components/headed-skeleton";
import { Panel } from "#/components/ui/panel";
import {
  ROW_LINK,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { TruncatedText } from "#/components/ui/truncated-text";
import { modelName } from "#/lib/model-name";
import { STATUS_LABELS } from "#/routes/sessions/-components/session-list";
import { wholeTimelineState } from "./session-queries";
import type { TimelineQuery } from "./session-queries";
import { turnDurationText } from "./session-steps";
import type { TurnFacts } from "./session-steps";

interface RunTableProps {
  view: "statistics" | "cost";
  timeline: TimelineQuery;
  turns: readonly TurnFacts[];
  /** The summary can settle before the timeline rows. Null until the source is known. */
  turnCount: number | null;
  onOpenStep: (stepId: string) => void;
}

function tokenCountText(count: number | null): string {
  return count === null ? NO_VALUE : formatValue(count, "count");
}

/** Recorded turns for a run-only source or while neither summary nor timeline establishes call coverage. */
export function RunTable({ view, timeline, turns, turnCount, onOpenStep }: RunTableProps) {
  const state = wholeTimelineState(timeline);
  const isUsage = view === "cost";
  const title = isUsage ? "Tokens by turn" : "Turn duration";
  const explanation = isUsage
    ? "Grok Build reports tokens for each run. Without individual calls, scry can’t estimate cost. A dash means the count is unavailable."
    : "Each turn runs from SDK start to completion or cancellation. This includes tools and waits, but excludes time queued before the run and gaps between turns.";
  const hasTimeline = state.status === "success" || state.status === "empty";
  const isCatchingUp = hasTimeline && turnCount !== null && turns.length < turnCount;
  return (
    <Panel
      title={title}
      body="flush"
      skeleton={<HeadedSkeleton rows={3} />}
      {...(isCatchingUp && turns.length > 0
        ? { partialCoverage: "The timeline doesn’t include every recorded turn yet." }
        : {})}
      state={
        turns.length === 0 && hasTimeline
          ? {
              status: "empty",
              message: isCatchingUp
                ? "Recorded turns haven’t reached the timeline yet."
                : "No turns recorded for this session",
            }
          : state
      }
    >
      <p className="max-w-prose px-5 py-3 text-xs text-pretty text-muted-foreground">
        {turnCount === null
          ? "Only recorded turns are shown until the session summary is available."
          : explanation}
      </p>
      <Table aria-label={title} scroll="page">
        <TableHeader>
          <TableRow>
            <TableHead>Turn</TableHead>
            <TableHead isFill className="max-sm:hidden">
              Requested model
            </TableHead>
            <TableHead variant="numeric">{isUsage ? "Input" : "Status"}</TableHead>
            <TableHead variant="numeric">{isUsage ? "Output" : "Duration"}</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {turns.map((turn) => {
            const { detail } = turn.step;
            if (detail.kind !== "turn") return null;
            return (
              <TableRow key={turn.step.id}>
                <TableCell>
                  <button
                    type="button"
                    className={ROW_LINK}
                    aria-label={`Show turn ${String(turn.number)} in the timeline`}
                    onClick={() => onOpenStep(turn.step.id)}
                  >
                    {turn.number}
                  </button>
                </TableCell>
                <TableCell className="max-sm:hidden">
                  <TruncatedText className="max-w-64">
                    {detail.requested_model === null ? NO_VALUE : modelName(detail.requested_model)}
                  </TruncatedText>
                </TableCell>
                <TableCell variant="numeric">
                  {isUsage
                    ? tokenCountText(detail.reported_input_tokens)
                    : STATUS_LABELS[turn.step.status]}
                </TableCell>
                <TableCell variant="numeric">
                  {isUsage ? tokenCountText(detail.reported_output_tokens) : turnDurationText(turn)}
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
    </Panel>
  );
}
