import type { AlertOutput, MonitorChangeOutput, MonitorRunOutput } from "@scry/api/model";
import { cn } from "cn";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import type { CSSProperties, ReactNode } from "react";
import { formatAxisMoment } from "#/components/charts/format";
import { TimeRuler } from "#/components/trace/time-ruler";
import { TimeTrack } from "#/components/trace/time-track";
import { timeShare } from "#/lib/time-cursor";

/** A mark's place on the ruler, which its `left-(--x)` and `w-(--w)` classes read; a point has no width. */
interface MarkStyle extends CSSProperties {
  "--x": string;
  "--w"?: string;
}

interface MonitorHistoryTrackProps {
  runs: readonly MonitorRunOutput[];
  /** The monitor's changes, as their own lane; a backtest of one draft has none, so no lane. */
  changes?: readonly MonitorChangeOutput[];
  alerts: readonly AlertOutput[];
  startMs: number;
  endMs: number;
  /**
   * Marks only the runs that returned rows or failed, counting them against every run; for a
   * backtest, whose runs come every period, so a mark per quiet run says nothing.
   */
  isNotableOnly?: boolean;
}

/**
 * A monitor's history as spans on one ruler: each alert episode
 * from when it fired to when it resolved (or now), its runs as marks by what they found, and each
 * change to the monitor as a mark, so a firing reads against the runs and edits around it.
 */
export function MonitorHistoryTrack({
  runs,
  changes,
  alerts,
  startMs,
  endMs,
  isNotableOnly = false,
}: MonitorHistoryTrackProps) {
  const spanMs = endMs - startMs;
  const episodes = alerts.flatMap(({ state }) => {
    if (state.kind === "firing")
      return [
        {
          id: state.alert_id,
          from: Date.parse(state.fired_at),
          to: endMs,
          level: state.severity,
          isOpen: true,
        },
      ];
    if (state.kind === "resolved")
      return [
        {
          id: state.alert_id,
          from: Date.parse(state.fired_at),
          to: Date.parse(state.resolved_at),
          level: state.severity,
          isOpen: false,
        },
      ];
    return [];
  });
  const failed = runs.filter((run) => run.status.kind !== "ok").length;
  const isNotable = (run: MonitorRunOutput) =>
    run.status.kind !== "ok" || run.groups_returned > 0 || run.crossing.length > 0;
  const shownRuns = isNotableOnly ? runs.filter(isNotable) : runs;
  const allRunsNote = failed > 0 ? `${String(failed)} failed` : String(runs.length);
  const runsNote = isNotableOnly
    ? `${String(shownRuns.length)} of ${String(runs.length)}`
    : allRunsNote;
  const at = (ms: number) => `${String(timeShare(ms, startMs, endMs) * 100)}%`;

  return (
    <div className="flex flex-col pb-2">
      <TimeRuler
        span={{ startMs, durationMs: endMs - startMs }}
        sticky={false}
        label={<span className="text-fg-1">History</span>}
      />
      <Lane
        name="Episodes"
        note={`${episodes.length}`}
        startMs={startMs}
        endMs={endMs}
        summary={`${episodes.length} alert episodes in range`}
      >
        {episodes.map((episode) => {
          const style: MarkStyle = {
            "--x": at(episode.from),
            "--w": `max(3px, calc(${at(episode.to)} - ${at(episode.from)}))`,
          };
          return (
            <Tooltip key={episode.id}>
              <TooltipTrigger
                render={
                  <span
                    className={cn(
                      "absolute inset-y-1 left-(--x) w-(--w)",
                      episode.level === "critical" ? "bg-critical" : "bg-warning",
                    )}
                    style={style}
                  />
                }
              />
              <TooltipContent>{`${episode.level} from ${formatAxisMoment(episode.from, spanMs)}${episode.isOpen ? ", still firing" : ` to ${formatAxisMoment(episode.to, spanMs)}`}`}</TooltipContent>
            </Tooltip>
          );
        })}
      </Lane>
      <Lane
        name={isNotableOnly ? "Notable runs" : "Runs"}
        note={runsNote}
        isAlert={failed > 0}
        startMs={startMs}
        endMs={endMs}
        summary={`${runs.length} runs returned, ${failed} failed`}
      >
        {shownRuns.map((run) => {
          const ranMs = Date.parse(run.ran_at);
          if (ranMs < startMs) return null;
          const isCrossing = run.crossing.length > 0;
          const style: MarkStyle = { "--x": at(ranMs) };
          return (
            <Tooltip key={run.scheduled_at}>
              <TooltipTrigger
                render={
                  <span
                    className={cn(
                      "absolute inset-y-1 left-(--x) w-px",
                      run.status.kind !== "ok" && "w-0.5 bg-critical",
                      run.status.kind === "ok" && (isCrossing ? "bg-warning" : "bg-fg-3"),
                    )}
                    style={style}
                  />
                }
              />
              <TooltipContent>{`${formatAxisMoment(ranMs, spanMs)}: ${run.status.kind === "ok" ? `${run.crossing.length} crossing groups` : run.status.kind.replace("_", " ")}`}</TooltipContent>
            </Tooltip>
          );
        })}
      </Lane>
      {changes !== undefined && (
        <Lane
          name="Changes"
          note={`${changes.length}`}
          startMs={startMs}
          endMs={endMs}
          summary={`${changes.length} changes to the monitor`}
        >
          {changes.map((change) => {
            const changedMs = Date.parse(change.changed_at);
            if (changedMs < startMs) return null;
            const style: MarkStyle = { "--x": at(changedMs) };
            return (
              <Tooltip key={change.change_id}>
                <TooltipTrigger
                  render={
                    <span
                      className="absolute top-1/2 left-(--x) size-2 -translate-x-1/2 -translate-y-1/2 rotate-45 bg-primary"
                      style={style}
                    />
                  }
                />
                <TooltipContent>{`${change.actor} at ${formatAxisMoment(changedMs, spanMs)}`}</TooltipContent>
              </Tooltip>
            );
          })}
        </Lane>
      )}
    </div>
  );
}

function Lane({
  name,
  note,
  isAlert = false,
  startMs,
  endMs,
  summary,
  children,
}: {
  name: string;
  note: string;
  isAlert?: boolean;
  startMs: number;
  endMs: number;
  summary: string;
  children: ReactNode;
}) {
  return (
    // The ruler's grid, gutter and padding, so a lane's marks sit under its ticks; a phone, whose
    // gutter closes, stacks the label over its track, as the heat lanes do.
    <div className="grid grid-cols-gutter items-center pr-5 max-sm:grid-cols-1">
      <span className="flex h-8 items-center justify-between pr-3 pl-5 text-xs text-fg-1 max-sm:h-5 max-sm:items-end">
        {name}
        <span
          className={cn(
            "min-w-7 text-right text-muted-foreground tabular-nums",
            isAlert && "text-critical",
          )}
        >
          {note}
        </span>
      </span>
      <TimeTrack span={{ startMs, durationMs: endMs - startMs }} className="h-8">
        <span className="sr-only">{summary}</span>
        <span aria-hidden="true">{children}</span>
      </TimeTrack>
    </div>
  );
}
