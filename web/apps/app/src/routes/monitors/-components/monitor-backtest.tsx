import { useBacktestMonitor } from "@scry/api/endpoints/monitors/monitors";
import type { MonitorBacktestOutput, NewMonitor } from "@scry/api/model";
import { useState, useSyncExternalStore } from "react";
import { PlayIcon } from "lucide-react";
import { FigureNumber } from "#/components/charts/figure-number";
import { formatCount, formatDuration, formatValue } from "#/components/charts/format";
import { devDatasetLabel } from "#/components/shell/dev-data-menu";
import { MonitorHistoryTrack } from "#/components/trace/monitor-history-track";
import { Button } from "#/components/ui/button";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { describeError, problemFieldErrors, problemText } from "#/lib/problem";
import { secondsText } from "./monitor-draft";
import { FiringsTable } from "./firings-table";

/** The longest span the server replays: 7 days. */
const LONGEST_SPAN_SECONDS = 7 * 24 * 60 * 60;

/** The spans a backtest offers, each replayed at the monitor's own period. */
const SPANS = [2 * 60 * 60, 24 * 60 * 60, LONGEST_SPAN_SECONDS] as const;

/** A span's label: whole days past a day as days ("7 d"), anything else as the form reads it. */
function spanLabel(seconds: number): string {
  const days = seconds / 86_400;
  return Number.isInteger(days) && days > 1 ? `${String(days)} d` : secondsText(seconds);
}

/** The data a backtest reads: the dev server's chosen set, or the install's own. */
function backtestDataLabel(): string {
  return import.meta.env.DEV ? `${devDatasetLabel()} data` : "this install's data";
}

/**
 * Subscribes to nothing: switching the dev server's data set resets every query, which remounts
 * the panel, so the label needs no notice of it.
 */
function noLabelChanges(): () => void {
  return () => {};
}

/**
 * What a backtest answer gives a span's estimate: its newest run's measured time and read, which
 * the estimate counts for each run, and the budgets the server refuses a span past.
 */
type SpanEstimate = Pick<
  MonitorBacktestOutput,
  "probe_elapsed_ms" | "probe_bytes_read" | "time_budget_ms" | "read_budget_bytes"
>;

/** The draft's last answered backtest's estimate, and the draft it answered. */
interface MeasuredEstimate extends SpanEstimate {
  draftKey: string;
}

/** One span a backtest may replay, its run count, and why it can't, when it can't. */
interface SpanOption {
  seconds: number;
  runCount: number;
  /** Why the span is offered disabled; null when it fits the budgets or nothing is measured yet. */
  refusal: string | null;
}

/**
 * The spans offered for a monitor running every `everySeconds`, each disabled when its runs at
 * `estimate`, the draft's last backtest's, would pass a budget, as the server refuses it. A span
 * shorter than a period holds no run, so the server refuses it too: it is left out, and a monitor
 * that runs less often than the longest span is offered that span disabled, saying why.
 */
function spanOptions(everySeconds: number, estimate: SpanEstimate | null): SpanOption[] {
  const fitting = SPANS.filter((seconds) => seconds >= everySeconds);
  if (fitting.length === 0) {
    return [
      {
        seconds: LONGEST_SPAN_SECONDS,
        runCount: 0,
        refusal: `A backtest replays at most ${spanLabel(LONGEST_SPAN_SECONDS)}, less than this monitor's period of ${spanLabel(everySeconds)}.`,
      },
    ];
  }
  return fitting.map((seconds) => {
    const runCount = Math.floor(seconds / everySeconds);
    if (estimate === null) return { seconds, runCount, refusal: null };
    const needs = `${spanLabel(seconds)} needs ${runCount.toLocaleString("en-US")} runs, about`;
    const timeMs = runCount * estimate.probe_elapsed_ms;
    const readBytes = runCount * estimate.probe_bytes_read;
    let refusal: string | null = null;
    if (timeMs > estimate.time_budget_ms) {
      refusal = `${needs} ${formatCount(Math.ceil(timeMs / 1000))} s at this monitor's measured rate, past the ${formatCount(estimate.time_budget_ms / 1000)} s budget.`;
    } else if (readBytes > estimate.read_budget_bytes) {
      refusal = `${needs} ${formatValue(readBytes, "bytes")} read at this monitor's measured rate, past the ${formatValue(estimate.read_budget_bytes, "bytes")} budget.`;
    }
    return { seconds, runCount, refusal };
  });
}

interface MonitorBacktestProps {
  requiresWorking: boolean;
  /** The draft's period. */
  everySeconds: number;
  /** The draft as it stands, as text, so an edit since a backtest marks its result out of date. */
  draftKey: string;
  /**
   * Checks the draft and returns it as the editor would save it, or marks the fields it refuses
   * in the form, focusing the first, and returns null.
   */
  prepareRequest: () => NewMonitor | null;
}

/**
 * The draft's runs replayed at its own period over a recent span, run by its button and never on
 * an edit: what the runs found, the alerts they would have opened, on the overview's run track.
 * Nothing is saved.
 */
export function MonitorBacktest({
  requiresWorking,
  everySeconds,
  draftKey,
  prepareRequest,
}: MonitorBacktestProps) {
  const backtest = useBacktestMonitor();
  const dataLabel = useSyncExternalStore(noLabelChanges, backtestDataLabel);
  // The draft and span the shown result or refusal answered.
  const [replayed, setReplayed] = useState<{ draftKey: string; seconds: number } | null>(null);
  const result = backtest.data?.data;
  // The estimate the draft's last answered backtest gave: a later request that fails or waits
  // measures nothing, so the spans it put past a budget stay disabled.
  const [measured, setMeasured] = useState<MeasuredEstimate | null>(null);
  const options = spanOptions(everySeconds, measured?.draftKey === draftKey ? measured : null);
  const [picked, setPicked] = useState<number | null>(null);
  const span =
    options.find((option) => option.seconds === picked && option.refusal === null) ??
    options.find((option) => option.refusal === null) ??
    options[0];
  if (span === undefined) throw new Error("a backtest offers at least one span");
  const isOutOfDate = replayed?.draftKey !== draftKey || replayed.seconds !== span.seconds;
  const run = () => {
    if (span.refusal !== null) return;
    const body = prepareRequest();
    if (body === null) return;
    setReplayed({ draftKey, seconds: span.seconds });
    backtest.mutate(
      { data: body, params: { span_seconds: span.seconds } },
      {
        onSuccess: ({ data }) => {
          setMeasured({
            draftKey,
            probe_elapsed_ms: data.probe_elapsed_ms,
            probe_bytes_read: data.probe_bytes_read,
            time_budget_ms: data.time_budget_ms,
            read_budget_bytes: data.read_budget_bytes,
          });
        },
      },
    );
  };
  const errors =
    backtest.status === "error"
      ? problemFieldErrors(backtest.error.info, {
          fields: new Map([["span_seconds", "span"]]),
          form: "form",
        })
      : null;
  const spanError = errors?.get("span");
  // A span past a budget is the server's answer, shown as the panel's error with no Retry: the
  // same span is refused again, so another span or an edit is the way on.
  const refusal =
    spanError === undefined
      ? null
      : `${spanLabel(replayed?.seconds ?? span.seconds)} ${spanError}.`;
  const state: PanelState = ((): PanelState => {
    switch (backtest.status) {
      case "idle":
        return {
          status: "empty",
          message:
            span.refusal ??
            `Replays this draft's runs over the last ${spanLabel(span.seconds)} of ${dataLabel} and shows what they found and the alerts they would have opened. Nothing is saved.`,
        };
      case "pending":
        return { status: "pending" };
      case "error": {
        // A span the draft's measured rate refuses can't be retried, so its reason stands in.
        if (span.refusal !== null) return { status: "empty", message: span.refusal };
        if (refusal !== null) {
          // The row cuts a long refusal to one line, so its tooltip holds the whole of it.
          return { status: "error", message: refusal, detail: refusal, lastGoodTime: null };
        }
        const { message, detail } = describeError(backtest.error);
        return {
          status: "error",
          message,
          // A refused field's own message says what to fix; the problem's title alone doesn't.
          detail:
            problemText(backtest.error.info) === null ? detail : (errors?.get("form") ?? detail),
          lastGoodTime: null,
          onRetry: run,
        };
      }
      case "success":
        return { status: "success" };
      default: {
        const unknown: never = backtest;
        throw new Error(`cannot show backtest ${JSON.stringify(unknown)}`);
      }
    }
  })();
  return (
    <Panel
      title="Backtest"
      {...(requiresWorking
        ? {
            partialCoverage:
              "Backtests ignore live session state. Agent stuck can match a session that was waiting for you.",
          }
        : {})}
      context={`${dataLabel}, ${span.runCount.toLocaleString("en-US")} runs every ${secondsText(everySeconds)}`}
      body="flush"
      emptySize="compact"
      state={state}
      actions={
        <>
          {options.length > 1 && (
            <ToggleGroup
              variant="segmented"
              aria-label="Backtest span"
              value={[String(span.seconds)]}
              onValueChange={([value]) => {
                if (value !== undefined) setPicked(Number(value));
              }}
            >
              {options.map((option) => (
                <ToggleGroupItem
                  key={option.seconds}
                  value={String(option.seconds)}
                  disabled={option.refusal !== null}
                  title={option.refusal ?? undefined}
                >
                  {spanLabel(option.seconds)}
                </ToggleGroupItem>
              ))}
            </ToggleGroup>
          )}
          <Button loading={backtest.isPending} disabled={span.refusal !== null} onClick={run}>
            <PlayIcon aria-hidden="true" data-icon="inline-start" />
            Run backtest
          </Button>
        </>
      }
    >
      {result !== undefined && (
        <BacktestResult backtest={result} isOutOfDate={isOutOfDate} spanRefusal={span.refusal} />
      )}
    </Panel>
  );
}

/**
 * A backtest's figures, then its runs on the run track, then the alerts it would have opened;
 * `spanRefusal` says why the span can't run again, when it can't.
 */
function BacktestResult({
  backtest,
  isOutOfDate,
  spanRefusal,
}: {
  backtest: MonitorBacktestOutput;
  isOutOfDate: boolean;
  spanRefusal: string | null;
}) {
  const last = backtest.runs.at(-1);
  const withRows = backtest.runs.filter((run) => run.groups_returned > 0).length;
  const failed = backtest.runs.filter((run) => run.status.kind !== "ok").length;
  // An episode still pending at the last run never fired, and the run track leaves it out too.
  const fired = backtest.alerts.filter(
    ({ state }) => state.kind === "firing" || state.kind === "resolved",
  ).length;
  const figures = [
    { label: "Runs", text: formatCount(backtest.runs.length) },
    { label: "With rows", text: formatCount(withRows) },
    { label: "Would alert", text: formatCount(fired) },
    ...(failed > 0 ? [{ label: "Failed", text: formatCount(failed) }] : []),
    { label: "Took", text: formatDuration(backtest.elapsed_ms) },
    { label: "Read", text: formatValue(backtest.bytes_read, "bytes") },
  ];
  return (
    <>
      <dl className="grid grid-flow-col gap-x-6 px-5 py-(--section-head-gap) max-sm:grid-flow-row max-sm:grid-cols-3 max-sm:gap-y-3">
        {figures.map(({ label, text }) => (
          <div key={label} className="flex flex-col gap-0.5">
            <dt className="text-xs text-muted-foreground">{label}</dt>
            <dd>
              <FigureNumber text={text} isStale={isOutOfDate} />
            </dd>
          </div>
        ))}
      </dl>
      {isOutOfDate && (
        <p className="px-5 pb-3 text-xs text-muted-foreground">
          The draft or the span changed since this backtest; run it again to see it.
        </p>
      )}
      {spanRefusal !== null && (
        <p className="px-5 pb-3 text-xs text-muted-foreground">{spanRefusal}</p>
      )}
      {last !== undefined && (
        // The track spans the periods replayed, so a backtest of one run still has a window.
        <MonitorHistoryTrack
          runs={backtest.runs.toReversed()}
          alerts={backtest.alerts}
          startMs={Date.parse(last.ran_at) - backtest.span_seconds * 1000}
          endMs={Date.parse(last.ran_at)}
          isNotableOnly
        />
      )}
      <FiringsTable
        alerts={backtest.alerts}
        hasItemLinks={false}
        emptyMessage={`No run in the last ${spanLabel(backtest.span_seconds)} would have opened an alert.`}
      />
    </>
  );
}
