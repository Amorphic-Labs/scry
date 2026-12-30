import { formatShare, NO_VALUE, formatDateTime } from "#/components/charts/format";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { SkeletonRows } from "#/components/ui/skeleton";
import type { ReplayRunOutput } from "@scry/api/model";
import { noop } from "@tanstack/react-query";
import CopyIcon from "lucide-react/icons/copy";
import LoaderCircleIcon from "lucide-react/icons/loader-circle";
import RadioIcon from "lucide-react/icons/radio";
import { Button } from "#/components/ui/button";
import { InfoTip } from "#/components/ui/info-tip";
import type { Failure } from "#/lib/refresh-failure";
import { RefreshWarning } from "#/components/refresh-warning";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { useRowTooltip } from "#/components/ui/row-tooltip";
import { Status } from "#/components/ui/status";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import {
  RUN_STATE_ATTENTION,
  RUN_STATE_NAMES,
  TRIGGER_NAMES,
  doneShare,
  runState,
  stepsText,
  tookText,
} from "./replay-runs";
import type { RunState } from "./replay-runs";

/** The command that replays one session, which the header copies. */
const REPLAY_COMMAND = "scry replay --session <id>";

/** A state that carries why the run stopped: failed, or paused for disk. */
type StateWithReason = Extract<RunState, { status: "failed" | "paused" }>;

/** The title of the tip that says why the run stopped. */
const REASON_TITLES = {
  failed: "Why it failed",
  paused: "Why it paused",
} as const satisfies Record<StateWithReason["status"], string>;

/**
 * A failed or paused run's state, with why in a tip on hover and in the text a screen reader
 * reads.
 */
function StatusWithReason({ state }: { state: StateWithReason }) {
  const { open, onOpenChange, isInstant } = useRowTooltip();
  return (
    <Tooltip open={open} onOpenChange={onOpenChange}>
      <TooltipTrigger render={<span className="cursor-default" />}>
        <Status level={RUN_STATE_ATTENTION[state.status]} label={RUN_STATE_NAMES[state.status]} />
        <span className="sr-only">: {state.reason}</span>
      </TooltipTrigger>
      <TooltipContent side="right" isInstant={isInstant}>
        <CardTitle>{REASON_TITLES[state.status]}</CardTitle>
        {state.reason}
      </TooltipContent>
    </Tooltip>
  );
}

/**
 * A run's state: running and waiting quiet, with their own icons; done healthy; paused for disk a
 * warning; failed in red.
 */
function RunStatus({ state }: { state: RunState }) {
  switch (state.status) {
    case "failed":
    case "paused":
      return <StatusWithReason state={state} />;
    case "done":
      return <Status level="healthy" label={RUN_STATE_NAMES.done} />;
    case "waiting":
    case "running": {
      const Icon = state.status === "running" ? LoaderCircleIcon : RadioIcon;
      return (
        <span className="inline-flex items-baseline gap-1.5 whitespace-nowrap text-fg-1">
          <Icon aria-hidden="true" className="size-3.5 shrink-0 self-center" />
          {RUN_STATE_NAMES[state.status]}
        </span>
      );
    }
    default: {
      const unknown: never = state;
      throw new Error(`cannot render run state ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * Each normalizer a version bump re-normalizes, such as "codex.rollout v2 to v3", "codex.otel new
 * at v1" or "codex.decision v4 removed"; else a dash.
 */
function bumpsText(run: ReplayRunOutput): string {
  if (run.bumps.length === 0) return NO_VALUE;
  return run.bumps
    .map((bump) => {
      switch (bump.kind) {
        case "changed":
          return `${bump.normalizer} v${bump.from_version} to v${bump.to_version}`;
        case "added":
          return `${bump.normalizer} new at v${bump.to_version}`;
        case "removed":
          return `${bump.normalizer} v${bump.from_version} removed`;
        default: {
          const unknown: never = bump;
          throw new Error(`cannot render bump ${JSON.stringify(unknown)}`);
        }
      }
    })
    .join(", ");
}

interface DoneStyle extends React.CSSProperties {
  "--done": string;
}

/** A bar of the share of a run's steps done; the Sessions column carries the number. */
function DoneBar({ run }: { run: ReplayRunOutput }) {
  const share = doneShare(run);
  const doneStyle: DoneStyle = { "--done": `${share * 100}%` };
  return (
    // The bar reads its own steps and share on hover (web/DESIGN.md "Hover cards").
    <Tooltip>
      <TooltipTrigger render={<span />} className="mr-2 ml-4 flex h-8 w-22 items-center">
        <span aria-hidden="true" className="block h-1 w-full overflow-hidden rounded-xs bg-bg-3">
          <span className="block h-full w-(--done) bg-fg-1" style={doneStyle} />
        </span>
      </TooltipTrigger>
      <TooltipContent>
        <CardTitle>Sessions re-normalized</CardTitle>
        <CardRow name="Done">{stepsText(run)}</CardRow>
        {run.steps_total !== null && <CardRow name="Share">{formatShare(share)}</CardRow>}
      </TooltipContent>
    </Tooltip>
  );
}

interface ReplaysTabProps {
  /**
   * The newest runs and every run that hasn't ended, newest started first; null until the newest
   * load.
   */
  runs: readonly ReplayRunOutput[] | null;
  state: PanelState;
  /**
   * The failed read of the runs that haven't ended, which `runs` may lack; null unless that read
   * failed.
   */
  unfinishedFailure: Failure | null;
  /** When the runs were read, which each age and rate is measured from, in epoch ms. */
  nowMs: number;
  /** The zone each run's start reads in: the page's. */
  timeZone: string;
}

/**
 * The Replays tab: the newest replay runs, and every run still running, with their state, trigger, the normalizers a version
 * bump re-normalizes, steps done, when each started and how long it took or has left.
 */
export function ReplaysTab({ runs, state, unfinishedFailure, nowMs, timeZone }: ReplaysTabProps) {
  return (
    <Panel
      title="Replays"
      info={
        <>
          <InfoTip label="About replays">
            A replay re-normalizes one session at a time while the rest stays live. A version bump
            starts one on its own, newest sessions first; start one by hand with scry replay.
          </InfoTip>
          {unfinishedFailure !== null && <RefreshWarning failure={unfinishedFailure} />}
        </>
      }
      actions={
        <Tooltip>
          <TooltipTrigger
            render={
              // oxlint-disable-next-line jsx-a11y/control-has-associated-label -- the label is the trigger's children, set through its render prop
              <Button
                variant="ghost"
                // The glyphs, not the hover box, end on the content edge.
                className="-mr-2.5"
                onClick={() => {
                  // A refused clipboard write leaves the command on screen, to select by hand.
                  void navigator.clipboard.writeText(REPLAY_COMMAND).catch(noop);
                }}
              />
            }
          >
            <CopyIcon aria-hidden="true" />
            <span className="font-mono text-xs">{REPLAY_COMMAND}</span>
          </TooltipTrigger>
          <TooltipContent>Copy the command</TooltipContent>
        </Tooltip>
      }
      state={state}
      skeleton={
        <>
          <div aria-hidden="true" className="head-rule h-8" />
          <SkeletonRows rows={1} />
        </>
      }
      body="flush"
    >
      {runs !== null && (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Status</TableHead>
              <TableHead className="max-sm:hidden">Trigger</TableHead>
              <TableHead isFill>Normalizer</TableHead>
              <TableHead variant="numeric">Sessions</TableHead>
              <TableHead className="max-sm:hidden">
                <span className="sr-only">Progress</span>
              </TableHead>
              <TableHead variant="numeric" className="max-sm:hidden">
                Started
              </TableHead>
              <TableHead variant="numeric" className="max-sm:hidden">
                Took
              </TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {runs.map((run) => {
              const stateOfRun = runState(run);
              const level = RUN_STATE_ATTENTION[stateOfRun.status];
              return (
                <TableRow key={run.id} {...(level === null ? {} : { level })}>
                  <TableCell>
                    <RunStatus state={stateOfRun} />
                  </TableCell>
                  <TableCell className="max-sm:hidden">
                    <span className="text-fg-1">{TRIGGER_NAMES[run.trigger]}</span>
                  </TableCell>
                  {/* Several bumps wrap rather than widen the table past a phone. */}
                  <TableCell className="whitespace-normal">
                    <span className="font-mono text-xs text-fg-1">{bumpsText(run)}</span>
                  </TableCell>
                  <TableCell variant="numeric">{stepsText(run)}</TableCell>
                  <TableCell variant="chart" className="max-sm:hidden">
                    <DoneBar run={run} />
                  </TableCell>
                  <TableCell variant="numeric" className="max-sm:hidden">
                    <time dateTime={run.started_at}>
                      {formatDateTime(Date.parse(run.started_at), timeZone)}
                    </time>
                  </TableCell>
                  <TableCell variant="numeric" className="max-sm:hidden">
                    {tookText(run, nowMs)}
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      )}
    </Panel>
  );
}
