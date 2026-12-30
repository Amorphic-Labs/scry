import { TruncatedText } from "#/components/ui/truncated-text";
import { metricParamsLimitMax } from "@scry/api/model";
import type { MetricResponseOutput, MetricSeriesOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import { formatTooltipTime } from "#/components/charts/format";
import { HeatLanes } from "#/components/trace/heat-lanes";
import type { HeatLane } from "#/components/trace/heat-lanes";
import { RangeRuler } from "#/components/trace/time-ruler";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { PanelError } from "#/components/ui/panel-error";
import { Skeleton } from "#/components/ui/skeleton";
import type { Harness } from "#/lib/harness";
import { useHasShown } from "#/lib/has-shown";
import { dimensionOf } from "#/lib/metric-pages";
import { bucketsOptions, useMetricRead } from "#/lib/metric-reads";
import type { ReadAt } from "#/lib/metric-reads";
import { failureOf } from "#/lib/refresh-failure";
import { pointEndMs, rangeSpan } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import type { ToolScope } from "./tool-page-queries";
import { toolId } from "./tool-ref";

// The lanes the timeline shows before "Show all", the most failures first.
const LANE_LIMIT = 10;
// A bucket where at least this share of calls failed carries a dot.
const MARKED_RATE = 0.5;

/** One lane's source: a series of the answer and which of its values count failures. */
interface LaneSource {
  readonly id: string;
  readonly label: ReactNode;
  readonly name: string;
  readonly series: MetricSeriesOutput;
  readonly value: string;
  /** The value that counts the calls the failures are a share of. */
  readonly countValue: string;
  /** What the lane counts, such as "failed" or "denied". */
  readonly verb: string;
  /** The lane's bar color: a failure is critical, a refusal a warning. */
  readonly tone: "critical" | "warning";
}

function valueAt(
  response: MetricResponseOutput,
  series: MetricSeriesOutput,
  index: number,
  name: string,
): number {
  const at = response.values.findIndex((value) => value.name === name);
  return at === -1 ? 0 : (series.points[index]?.values[at] ?? 0);
}

/** The lanes of `sources`, one bar per bucket with a failure, its height on one scale. */
export function lanesOf(
  response: MetricResponseOutput,
  sources: readonly LaneSource[],
  { spanMs }: { spanMs: number },
): {
  lanes: HeatLane[];
  peak: number;
  bars: Array<{ startMs: number; endMs: number; value: number; text: string }>;
} {
  const { bucket } = response;
  const times = (response.series[0]?.points ?? []).map((point) => Date.parse(point.start));
  if (bucket === null) return { lanes: [], peak: 0, bars: [] };
  const peak = Math.max(
    0,
    ...sources.flatMap((source) =>
      times.map((_, index) => valueAt(response, source.series, index, source.value)),
    ),
  );
  const when = (index: number) =>
    formatTooltipTime(times[index] ?? 0, {
      bucket,
      spanMs,
      endMs: pointEndMs(times, index, bucket),
    });
  const lanes = sources.map((source) => {
    const total = times.reduce(
      (sum, _, index) => sum + valueAt(response, source.series, index, source.value),
      0,
    );
    return {
      id: source.id,
      label: source.label,
      tone: source.tone,
      aside: `${total.toLocaleString()} ${source.verb}`,
      cells: times.flatMap((time, index) => {
        const count = valueAt(response, source.series, index, source.value);
        if (count === 0) return [];
        const calls = valueAt(response, source.series, index, source.countValue);
        const rate = calls === 0 ? null : count / calls;
        return [
          {
            startMs: time,
            endMs: pointEndMs(times, index, bucket),
            share: count / peak,
            isMarked: rate !== null && rate >= MARKED_RATE,
            text: `${source.name} · ${when(index)} · ${count.toLocaleString()} ${source.verb}${rate === null ? "" : ` of ${calls.toLocaleString()} (${Math.round(rate * 100)}%)`}`,
          },
        ];
      }),
    };
  });
  const bars = times.map((time, index) => {
    const value = sources.reduce(
      (sum, source) => sum + valueAt(response, source.series, index, source.value),
      0,
    );
    return {
      startMs: time,
      endMs: pointEndMs(times, index, bucket),
      value,
      text: `${when(index)} · ${value.toLocaleString()} in all`,
    };
  });
  return { lanes, peak, bars };
}

/** The tool a lane links to, or null for a kind with no tool page. */
function toolRef(kind: string | null, tool: string, server: string | null) {
  if (kind === "builtin") return { kind: "builtin" as const, name: tool };
  if (kind === "mcp" && server !== null) return { kind: "mcp" as const, name: server };
  return null;
}

/** The lanes' frame while they load: `count` 32px lanes, a name in the gutter and an empty track. */
function Pending({ count }: { count: number }) {
  return (
    // 40px under the lanes, where the loaded key's row sits.
    <output className="flex flex-col pb-10">
      <span className="sr-only">Loading the failure timeline</span>
      {Array.from({ length: count }, (_, index) => (
        <span
          key={index}
          aria-hidden="true"
          className="row-rule grid h-8 grid-cols-gutter items-center pr-5 max-sm:grid-cols-1"
        >
          <span className="pr-3 pl-5 max-sm:hidden">
            <Skeleton
              className="h-3"
              width={(["1/2", "2/5", "3/5"] as const)[index % 3] ?? "1/2"}
            />
          </span>
          <Skeleton shape="plot" className="h-3" />
        </span>
      ))}
    </output>
  );
}

/** A legend bar's height, which its `h-(--h)` class reads. */
interface BarStyle extends CSSProperties {
  "--h": string;
}

function Legend({ peak, verb }: { peak: number; verb: string }) {
  return (
    <>
      <span className="inline-flex items-center gap-1.5">
        1
        <span aria-hidden="true" className="flex h-3 w-16 items-end gap-px">
          {[25, 50, 75, 100].map((height) => {
            const style: BarStyle = { "--h": `${String(height)}%` };
            return <span key={height} className="h-(--h) flex-1 bg-critical" style={style} />;
          })}
        </span>
        {peak.toLocaleString()} {verb}
      </span>
      <span className="inline-flex items-center gap-1">
        <span className="grid size-2.5 place-items-center bg-critical">
          <span className="size-1 rounded-full bg-background" />
        </span>
        half or more {verb}
      </span>
    </>
  );
}

// The timelines name their own loading and failure states inside the panel, under the ruler.
const SHOWN = { status: "success" } as const;

/** What the timeline's marks and gestures do, beside its title. */
function HowToRead() {
  return (
    <InfoTip label="About the timeline">
      A bar&apos;s height is its bucket&apos;s count; a dot marks a bucket where half or more of the
      calls failed. Hover a bar for its count; drag across the ruler to zoom.
    </InfoTip>
  );
}

interface FailureTimelineProps {
  timeWindow: TimeWindow;
  at: ReadAt;
  harness: Harness | undefined;
}

/**
 * The Tools page's timeline: the range's ruler over one lane per tool,
 * a bar in each bucket a call failed, as tall as how many, with a dot where half or more failed;
 * the failures of every tool as bars above.
 */
export function FailureTimeline({ timeWindow, at, harness }: FailureTimelineProps) {
  const [isAll, setIsAll] = useState(false);
  const [panelRef, hasShown] = useHasShown();
  const query = useQuery({
    ...bucketsOptions(timeWindow, at, "tools.calls", {
      groupBy: ["kind", "tool", "mcp_server"],
      limit: metricParamsLimitMax,
      filter: harness === undefined ? [] : [`harness:${harness}`],
      period: "current",
    }),
    enabled: hasShown && at.timeZone !== null,
  });
  const { startMs, durationMs } = rangeSpan(timeWindow.range, at.nowMs);
  const response = query.data?.data;
  const failure = response === undefined ? failureOf([query]) : null;

  let body: ReactNode;
  let count = 0;
  if (failure !== null) {
    body = (
      <PanelError
        message={failure.message}
        detail={failure.detail}
        lastGoodTime={null}
        onRetry={failure.onRetry}
      />
    );
  } else if (response === undefined) {
    body = query.isPending ? <Pending count={LANE_LIMIT + 1} /> : null;
  } else {
    const failing = response.series
      .map((series) => ({
        series,
        total: series.points.reduce(
          (sum, _, index) => sum + valueAt(response, series, index, "failure_count"),
          0,
        ),
      }))
      .filter((row) => row.total > 0)
      .toSorted((a, b) => b.total - a.total);
    count = failing.length;
    const sources = (isAll ? failing : failing.slice(0, LANE_LIMIT)).map(({ series }) => {
      const kind = dimensionOf(response, series, "kind");
      const tool = dimensionOf(response, series, "tool") ?? "Unknown tool";
      const server = dimensionOf(response, series, "mcp_server");
      const ref = toolRef(kind, tool, server);
      return {
        id: JSON.stringify(series.dimensions),
        name: tool,
        series,
        value: "failure_count",
        countValue: "call_count",
        verb: "failed",
        tone: "critical" as const,
        label:
          ref === null ? (
            <TruncatedText>{tool}</TruncatedText>
          ) : (
            <TruncatedText
              render={<Link to="/tools/$toolId" params={{ toolId: toolId(ref) }} />}
              className="hover:text-foreground hover:underline"
            >
              {tool}
            </TruncatedText>
          ),
      };
    });
    const { lanes, peak, bars } = lanesOf(response, sources, { spanMs: durationMs });
    body =
      lanes.length === 0 ? (
        <p className="px-6 py-8 text-center text-muted-foreground">
          No tool call failed in this range
        </p>
      ) : (
        <HeatLanes
          summary={`Failed tool calls over time for the ${lanes.length} tools with the most failures; a dot marks a bucket where half or more of a tool's calls failed.`}
          lanes={lanes}
          span={{ startMs, durationMs }}
          marginal={{ label: "Failures", bars }}
          legend={<Legend peak={peak} verb="failed" />}
          more={
            failing.length > LANE_LIMIT && (
              <button
                type="button"
                className="flex h-8 items-center self-start px-5 text-xs text-primary hover:underline"
                onClick={() => setIsAll((previous) => !previous)}
              >
                {isAll ? `Show the top ${LANE_LIMIT}` : `Show all ${failing.length} failing tools`}
              </button>
            )
          }
        />
      );
  }

  return (
    <Panel
      ref={panelRef}
      title="Failures over time"
      {...(count > 0 ? { sub: `${count} ${count === 1 ? "tool" : "tools"} failed` } : {})}
      info={<HowToRead />}
      body="flush"
      state={SHOWN}
    >
      {/* The gutter heads the lanes' names; the time picker already names the range. */}
      <RangeRuler label="Tool" />
      {body}
    </Panel>
  );
}

interface ToolFailureLaneProps {
  timeWindow: TimeWindow;
  at: ReadAt;
  scope: ToolScope;
  name: string;
}

/** One tool's failures, and its denied calls where its metric counts them, on the range's ruler. */
export function ToolFailureLane({ timeWindow, at, scope, name }: ToolFailureLaneProps) {
  const query = useMetricRead(
    bucketsOptions(timeWindow, at, scope.calls.metricId, {
      groupBy: [""],
      filter: scope.filter,
      period: "current",
    }),
  );
  const { startMs, durationMs } = rangeSpan(timeWindow.range, at.nowMs);
  const response = query.data?.data;
  const failure = response === undefined ? failureOf([query]) : null;

  let body: ReactNode;
  if (failure !== null) {
    body = (
      <PanelError
        message={failure.message}
        detail={failure.detail}
        lastGoodTime={null}
        onRetry={failure.onRetry}
      />
    );
  } else if (response === undefined) {
    body = query.isPending ? <Pending count={2} /> : null;
  } else {
    const [series] = response.series;
    const hasDenied = response.values.some((value) => value.name === "denied_count");
    const sources: LaneSource[] =
      series === undefined
        ? []
        : [
            {
              id: "failed",
              name,
              label: <span>Failed</span>,
              series,
              value: "failure_count",
              countValue: scope.calls.countValue,
              verb: "failed",
              tone: "critical",
            },
            ...(hasDenied
              ? [
                  {
                    id: "denied",
                    name,
                    label: <span>Denied</span>,
                    series,
                    value: "denied_count",
                    countValue: scope.calls.countValue,
                    verb: "denied",
                    tone: "warning" as const,
                  },
                ]
              : []),
          ];
    const { lanes, peak } = lanesOf(response, sources, { spanMs: durationMs });
    body = lanes.every((lane) => lane.cells.length === 0) ? (
      <p className="px-6 py-8 text-center text-muted-foreground">
        No failed or denied call of {name} in this range
      </p>
    ) : (
      <HeatLanes
        summary={`${name}'s failed${hasDenied ? " and denied" : ""} calls over time; a dot marks a bucket where half or more failed.`}
        lanes={lanes}
        span={{ startMs, durationMs }}
        legend={<Legend peak={peak} verb={hasDenied ? "failed or denied" : "failed"} />}
      />
    );
  }

  return (
    <Panel title="Failures over time" info={<HowToRead />} body="flush" state={SHOWN}>
      <RangeRuler label="Outcome" />
      {body}
    </Panel>
  );
}
