import type { SessionListItemOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate } from "@tanstack/react-router";
import { cn } from "cn";
import { useEffect, useRef, useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import { formatAxisMoment, formatCount, formatDuration } from "#/components/charts/format";
import { RangeRuler } from "#/components/trace/time-ruler";
import { TimeCursorColumn, TimeTrack } from "#/components/trace/time-track";
import { TruncatedText } from "#/components/ui/truncated-text";
import { focusSeries } from "#/components/charts/legend-focus";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { PanelError } from "#/components/ui/panel-error";
import { Skeleton } from "#/components/ui/skeleton";
import { dollarAmounts, spendText, useSpendBasis } from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import { useHasShown } from "#/lib/has-shown";
import { harnessName } from "#/lib/harness";
import { useImportingMessage } from "#/lib/history-import";
import { failedPanel } from "#/lib/refresh-failure";
import { SessionName } from "#/components/session-name";
import { parallelSessionNames, sessionName } from "#/lib/session-name";
import {
  getTimeCursor,
  onTimeCursor,
  setTimeCursor,
  timeShare,
  useTimeCursorSelect,
} from "#/lib/time-cursor";
import { DAY_MS, HOUR_MS, rangeSearchValue, rangeSpan } from "#/lib/time-range";
import { homeSessionsOptions } from "./home-queries";
import type { TimeWindow } from "#/lib/time-range";
import type { WidthStyle } from "#/lib/css-var-style";
import { GridLine, useHiddenSeries } from "./chart-track";
import type { GridStyle, PlotStyle } from "./chart-track";

// From this span down, the chart draws each session as a bar; above it, how many ran at once.
const LANES_UP_TO_MS = 26 * HOUR_MS;
// The step chart's columns across the range.
const STEP_CELLS = 168;
// The repositories that keep a band of their own; the rest share "Other".
const BAND_COUNT = 4;
const BAND_FILLS = ["var(--series-1)", "var(--series-2)", "var(--series-3)", "var(--series-4)"];
const OTHER_FILL = "var(--neutral-4)";
// The step chart's height in pixels.
const CHART_PX = 132;
// Clicking the step chart zooms to this span around the moment clicked.
const ZOOM_MS = DAY_MS;

/** A session as a lane draws it: its span and the figures its shade and label read. */
interface Lane {
  readonly id: string;
  readonly title: string;
  /** Whether the title is its first prompt's line. */
  readonly isPrompt: boolean;
  readonly harness: SessionListItemOutput["session"]["harness"];
  readonly project: string | null;
  readonly startMs: number;
  /** Its end, or its latest activity, or now while it runs. */
  readonly endMs: number;
  readonly isRunning: boolean;
  readonly status: SessionListItemOutput["session"]["status"];
  readonly tokens: number;
  readonly amounts: ReturnType<typeof dollarAmounts>;
  readonly childCount: number;
  readonly failedChildCount: number;
  readonly models: readonly string[];
}

function tokenTotal(tokens: {
  cache_read: number;
  cache_write_1h: number;
  cache_write_unspecified: number;
  cache_write_5m: number;
  input_uncached: number;
  output: number;
}): number {
  return (
    tokens.cache_read +
    tokens.cache_write_1h +
    tokens.cache_write_unspecified +
    tokens.cache_write_5m +
    tokens.input_uncached +
    tokens.output
  );
}

function laneOf(row: SessionListItemOutput, nowMs: number, title: string): Lane {
  const { session, tree } = row;
  const startMs = Date.parse(session.start);
  const lastMs = session.end ?? session.last_activity_at;
  const settledMs = lastMs === null ? startMs : Date.parse(lastMs);
  const endMs = session.is_running ? nowMs : settledMs;
  return {
    id: session.id,
    title,
    isPrompt: session.first_prompt !== null,
    harness: session.harness,
    project: session.project,
    startMs,
    endMs: Math.max(endMs, startMs),
    isRunning: session.is_running,
    status: session.status,
    tokens: tokenTotal(tree.tokens),
    amounts: dollarAmounts(tree.cost_estimated_nano_usd),
    childCount: tree.child_session_count,
    failedChildCount: tree.failed_child_session_count,
    models: session.models,
  };
}

const PLOT_STYLE: PlotStyle = { "--plot": `${String(CHART_PX)}px` };

/** A key swatch's colour, which its `bg-(--fill)` class reads. */
interface FillStyle extends CSSProperties {
  "--fill": string;
}

/** The peak label's place, which its `left-(--x)` and `bottom-(--y)` classes read. */
interface PeakStyle extends GridStyle {
  "--x": string;
}

/** A session bar's place, which its `left-(--x)` and `w-(--w)` classes read. */
interface BarStyle extends WidthStyle {
  "--x": string;
}

function repositoryOf(lane: Lane): string {
  return lane.project?.split("/").at(-1) ?? "No repository";
}

/** The lanes by repository, the repository with the most sessions first. */
function groupByRepository(lanes: readonly Lane[]): Array<[string, Lane[]]> {
  const groups = new Map<string, Lane[]>();
  for (const lane of lanes) {
    const key = repositoryOf(lane);
    const group = groups.get(key);
    if (group === undefined) groups.set(key, [lane]);
    else group.push(lane);
  }
  return [...groups].toSorted((a, b) => b[1].length - a[1].length);
}

interface SessionSwimlanesProps {
  timeWindow: TimeWindow;
  /** The loader's instant, which keys the read; the axis follows each read's own. */
  nowMs: number;
}

/**
 * Home's sessions on the page's ruler (web/DESIGN.md "Charts"). Over a long range, one
 * stacked step chart of how many sessions ran at once, a band per repository, its peak labelled;
 * zoomed to a day or less, a lane per repository with a bar per session from start to end, failures
 * in red, each bar opening its trace.
 */
export function SessionSwimlanes({ timeWindow, nowMs }: SessionSwimlanesProps) {
  const [hovered, setHovered] = useState<Lane | null>(null);
  // The readout follows the shared cursor out: leaving, scrolling, Escape or a hidden tab clear it.
  useEffect(
    () =>
      onTimeCursor((cursor) => {
        if (cursor === null) setHovered(null);
      }),
    [],
  );
  const [ref, hasShown] = useHasShown();
  const sessions = useQuery({
    ...homeSessionsOptions(timeWindow, nowMs, "chart"),
    enabled: hasShown,
  });
  // The axis ends when the sessions were read, so each refetch moves it, and a running bar ends
  // there; until the first read lands, at the loader's instant.
  const readMs = sessions.dataUpdatedAt === 0 ? nowMs : sessions.dataUpdatedAt;
  const span = rangeSpan(timeWindow.range, readMs);
  const { startMs, durationMs } = span;
  const endMs = startMs + durationMs;
  const rows = sessions.data?.data.items ?? [];
  const parallel = parallelSessionNames(rows);
  const lanes = rows.map((row) =>
    laneOf(row, readMs, parallel.get(row.session.id) ?? sessionName(row.session)),
  );
  const sessionCount = sessions.data?.data.session_count ?? lanes.length;
  // When the read stops at its limit, the chart starts at the oldest session it returned; the
  // range before that is drawn as not read, rather than as idle.
  const cutoffMs =
    lanes.length < sessionCount && lanes.length > 0
      ? Math.min(...lanes.map((lane) => lane.startMs))
      : null;
  const runningCount = lanes.filter((lane) => lane.isRunning).length;
  const failedCount = lanes.filter((lane) => lane.status === "error").length;
  const isLanes = durationMs <= LANES_UP_TO_MS;
  let chart: ReactNode;
  if (sessions.data === undefined) chart = sessions.isPending && <ChartSkeleton />;
  else if (lanes.length === 0) chart = <EmptyLanes startMs={startMs} endMs={endMs} />;
  else if (isLanes)
    chart = (
      <RepositoryLanes
        lanes={lanes}
        startMs={startMs}
        endMs={endMs}
        cutoffMs={cutoffMs}
        onHover={setHovered}
      />
    );
  else
    chart = <ConcurrencyChart lanes={lanes} startMs={startMs} endMs={endMs} cutoffMs={cutoffMs} />;

  return (
    <section
      ref={ref}
      id="activity"
      tabIndex={-1}
      aria-labelledby="swimlanes-title"
      className="flex min-w-0 scroll-mt-top-bar flex-col focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
    >
      <header className="section-head max-sm:min-h-16 max-sm:flex-wrap max-sm:content-start max-sm:gap-y-0.5 max-sm:py-2">
        <span className="flex items-center gap-1">
          <h2 id="swimlanes-title" className="section-title">
            Session activity
          </h2>
          <InfoTip label="About the sessions chart">
            {isLanes
              ? "A bar per session from start to end, failures in red, running ones in blue. Click a bar to open its trace."
              : "Sessions running at once, stacked by repository. Click the chart or drag the ruler to zoom into a day."}
          </InfoTip>
          {lanes.length < sessionCount && (
            <WarningTip
              message={`The chart draws the newest ${formatCount(lanes.length)} of ${formatCount(sessionCount)} sessions; older sessions in the range are left out, and the range before the drawn sessions is shaded.`}
            />
          )}
        </span>
        {sessions.data !== undefined && (
          <span className="shrink-0 text-xs/5 text-muted-foreground max-sm:order-last max-sm:w-full">
            <Link
              from="/"
              to="/sessions"
              className="rounded-sm hover:text-foreground hover:underline focus-visible:outline-2 focus-visible:outline-ring"
            >
              {formatCount(sessionCount)} top-level {sessionCount === 1 ? "session" : "sessions"}
            </Link>
            {runningCount > 0 && ` · ${runningCount} running`}
            {failedCount > 0 && (
              <>
                {" · "}
                <Link
                  from="/"
                  to="/sessions"
                  search={{ status: ["error"] }}
                  className="rounded-sm text-critical underline decoration-critical/40 underline-offset-2 hover:decoration-critical focus-visible:outline-2 focus-visible:outline-ring"
                >
                  {failedCount} failed
                </Link>
              </>
            )}
          </span>
        )}
        <p aria-live="polite" className="ml-auto min-w-0 truncate text-xs text-muted-foreground">
          {hovered !== null && <Readout lane={hovered} />}
        </p>
      </header>
      {sessions.isError && <SessionsError query={sessions} />}
      {/* One cursor crosses the ruler and chart, ending above the section foot. */}
      <div className="relative">
        {/* A failed first read hides the axis row; its error row stands in for the chart. */}
        {!(sessions.isError && sessions.data === undefined) && <RangeRuler span={span} />}
        {chart}
        <div aria-hidden="true" className="pointer-events-none absolute inset-x-0 top-0 bottom-4">
          <TimeCursorColumn span={span} />
        </div>
      </div>
    </section>
  );
}

/** The failed read's error row, over the chart it keeps when an earlier read loaded. */
function SessionsError({ query }: { query: Parameters<typeof failedPanel>[0] }) {
  const { message, detail, lastGoodTime, onRetry } = failedPanel(query);
  return (
    <PanelError
      message={message}
      detail={detail ?? null}
      lastGoodTime={lastGoodTime}
      onRetry={onRetry}
    />
  );
}

// The loading key reserves the rows its five repository controls will occupy.
const REPOSITORY_KEY_CLASS =
  "flex min-w-0 flex-col justify-start gap-1.5 pr-8 pl-5 max-sm:grid max-sm:grid-cols-2 max-sm:gap-x-5 max-sm:gap-y-1 max-sm:px-0 max-sm:pb-6";

/** The chart's frame while the sessions load: the key in the gutter, the plot at its height. */
function ChartSkeleton() {
  return (
    <output className="grid grid-cols-gutter pt-3 pr-5 pb-4 max-sm:grid-cols-1 max-sm:pl-5">
      <span className="sr-only">Loading sessions</span>
      <span aria-hidden="true" className={REPOSITORY_KEY_CLASS}>
        {(["3/5", "1/2", "2/3", "2/5", "4/5"] as const).map((width) => (
          <Skeleton key={width} className="my-0.5 h-3 max-sm:my-1.5" width={width} />
        ))}
      </span>
      <Skeleton aria-hidden="true" shape="plot" className="h-(--plot)" style={PLOT_STYLE} />
    </output>
  );
}

function EmptyLanes({ startMs, endMs }: { startMs: number; endMs: number }) {
  const importing = useImportingMessage();
  return (
    <div className="grid grid-cols-gutter pt-3 pr-5 pb-4">
      <p className="py-6 pr-4 pl-5 text-xs text-muted-foreground max-sm:col-span-2">
        {importing ?? (
          <>
            No sessions in this range. Try a wider time range or check{" "}
            <Link
              from="/"
              to="/settings/pipeline"
              className="rounded-sm text-primary underline underline-offset-2 focus-visible:outline-2 focus-visible:outline-ring"
            >
              System health
            </Link>
            .
          </>
        )}
      </p>
      <TimeTrack
        span={{ startMs, durationMs: endMs - startMs }}
        hideCursor
        className="h-20 shadow-axis-bottom max-sm:hidden"
      />
    </div>
  );
}

interface Band {
  readonly name: string;
  readonly fill: string;
  readonly sessionCount: number;
  /** Sessions running at once in each cell. */
  readonly counts: readonly number[];
}

/** The repositories' bands, biggest first, the ones past `BAND_COUNT` folded into "Other". */
function bandsOf(lanes: readonly Lane[], startMs: number, endMs: number): Band[] {
  const ranked = groupByRepository(lanes);
  const groups: Array<{ name: string; fill: string; lanes: Lane[] }> = ranked
    .slice(0, BAND_COUNT)
    .map(([name, members], index) => ({
      name,
      fill: BAND_FILLS[index] ?? OTHER_FILL,
      lanes: members,
    }));
  const rest = ranked.slice(BAND_COUNT);
  const [last] = rest;
  if (last !== undefined) {
    // The last band can name the repository when there is only one left.
    groups.push({
      name: rest.length === 1 ? last[0] : `${rest.length} other repositories`,
      fill: OTHER_FILL,
      lanes: rest.flatMap(([, members]) => members),
    });
  }
  const cellMs = (endMs - startMs) / STEP_CELLS;
  return groups.map((group) => ({
    name: group.name,
    fill: group.fill,
    sessionCount: group.lanes.length,
    counts: Array.from({ length: STEP_CELLS }, (_, index) => {
      const from = startMs + index * cellMs;
      const to = from + cellMs;
      return group.lanes.filter((lane) => lane.startMs < to && lane.endMs >= from).length;
    }),
  }));
}

/** The step outline of `tops` over `bottoms`, one column per cell, as an SVG path. */
function stepPath(tops: readonly number[], bottoms: readonly number[]): string {
  const up = tops.map((value, index) => `L${index} ${-value}L${index + 1} ${-value}`).join("");
  const down = bottoms
    .map((value, index) => ({ value, index }))
    .toReversed()
    .map(({ value, index }) => `L${index + 1} ${-value}L${index} ${-value}`)
    .join("");
  return `M0 ${-(bottoms[0] ?? 0)}${up}${down}Z`;
}

/** A tick step for counts, so the axis carries two or three round lines. */
function countStep(max: number): number {
  if (max <= 4) return 1;
  if (max <= 10) return 2;
  if (max <= 25) return 5;
  return (
    10 ** Math.floor(Math.log10(max / 2)) * (max / 10 ** Math.floor(Math.log10(max)) > 5 ? 5 : 2)
  );
}

/** The concurrency chart's drawing of `bands`: each stacked on the ones before it, on a count scale. */
function concurrencyPlot(bands: readonly Band[]) {
  const totals = Array.from({ length: STEP_CELLS }, (_, index) =>
    bands.reduce((sum, band) => sum + (band.counts[index] ?? 0), 0),
  );
  const peak = Math.max(1, ...totals);
  const step = countStep(peak);
  const yMax = Math.ceil((peak * 1.18) / step) * step;
  // Each band stacks on the ones before it.
  const paths: Array<{ band: Band; path: string }> = [];
  let floor = Array.from({ length: STEP_CELLS }, () => 0);
  for (const band of bands) {
    const tops = floor.map((value, index) => value + (band.counts[index] ?? 0));
    paths.push({ band, path: stepPath(tops, floor) });
    floor = tops;
  }
  return {
    totals,
    peak,
    peakIndex: totals.indexOf(peak),
    yMax,
    ticks: Array.from({ length: Math.floor(yMax / step) + 1 }, (_, index) => index * step),
    paths,
  };
}

// The cursor's source while the keyboard steps the concurrency chart.
const CONCURRENCY_KEYS = "concurrency-keys";

/**
 * How many sessions ran at once across the range, one stacked step band per repository, with the
 * peak labelled and the repositories keyed in the gutter: hovering a key dims the other bands, and
 * clicking one hides or shows its band. Clicking the plot, or Enter on it, zooms to the day around
 * the moment; arrow keys step the cursor, whose counts the key reads.
 */
function ConcurrencyChart({
  lanes,
  startMs,
  endMs,
  cutoffMs,
}: {
  lanes: readonly Lane[];
  startMs: number;
  endMs: number;
  cutoffMs: number | null;
}) {
  const navigate = useNavigate();
  const rootRef = useRef<HTMLDivElement>(null);
  const [hidden, toggleHidden] = useHiddenSeries();
  const allBands = bandsOf(lanes, startMs, endMs);
  const plot = concurrencyPlot(allBands.filter((band) => !hidden.has(band.name)));
  const { totals, peak, peakIndex } = plot;
  const cellMs = (endMs - startMs) / STEP_CELLS;
  const isBeforeCutoff = (cell: number | null) =>
    cell !== null && cutoffMs !== null && startMs + (cell + 0.5) * cellMs < cutoffMs;
  // The cell under the shared cursor: a move re-renders only the key's counts and the readout.
  const cursorCell = useTimeCursorSelect((cursor) =>
    cursor === null || cursor.timeMs < startMs || cursor.timeMs > endMs
      ? null
      : Math.min(STEP_CELLS - 1, Math.floor((cursor.timeMs - startMs) / cellMs)),
  );
  // The count a band's key shows: its sessions in range, or at the cursor those running then,
  // blank inside the shade.
  const bandCount = (band: Band) => {
    if (cursorCell === null) return band.sessionCount;
    return isBeforeCutoff(cursorCell) ? "" : (band.counts[cursorCell] ?? 0);
  };
  const zoomTo = (atMs: number) => {
    const from = Math.max(startMs, Math.min(endMs - ZOOM_MS, atMs - ZOOM_MS / 2));
    // A failed navigation renders in the route's error component.
    void navigate({
      to: ".",
      search: (previous) => ({
        ...previous,
        range: rangeSearchValue({
          kind: "absolute",
          startMs: Math.floor(from),
          durationMs: Math.min(ZOOM_MS, endMs - startMs),
        }),
      }),
    });
  };

  return (
    // 12px under the ruler, so the top tick's label and the peak's clear it; 16px under the axis.
    // A key's hover dims the other bands through data attributes, outside React render.
    <div
      ref={rootRef}
      className="group/bands grid grid-cols-gutter pt-3 pr-5 pb-4 max-sm:grid-cols-1 max-sm:pl-5"
    >
      <ul aria-label="Repositories" className={REPOSITORY_KEY_CLASS}>
        {allBands
          .map((band) => {
            const swatch: FillStyle = { "--fill": band.fill };
            return (
              <li key={band.name} className="flex min-w-0 max-sm:min-h-6">
                <button
                  type="button"
                  data-series={band.name}
                  aria-pressed={!hidden.has(band.name)}
                  className={cn(
                    "-mx-1 flex min-w-0 flex-1 items-center gap-2 rounded-sm px-1 text-xs text-muted-foreground group-data-focusing/bands:not-data-focused:opacity-40 hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring",
                    hidden.has(band.name) && "line-through opacity-40",
                  )}
                  onPointerEnter={() => focusSeries(rootRef.current, band.name)}
                  onPointerLeave={() => focusSeries(rootRef.current, null)}
                  onFocus={() => focusSeries(rootRef.current, band.name)}
                  onBlur={() => focusSeries(rootRef.current, null)}
                  onClick={() => toggleHidden(band.name)}
                >
                  <span
                    aria-hidden="true"
                    className="size-2.5 shrink-0 bg-(--fill)"
                    style={swatch}
                  />
                  <span className="min-w-0 flex-1 truncate text-left">{band.name}</span>
                  <span className="tabular-nums">{bandCount(band)}</span>
                </button>
              </li>
            );
          })
          .toReversed()}
        {/* The counts are sessions in range, which add up to the header's; at the cursor, the
            sessions running then, or, inside the shade, that the range wasn't read (the shade has
            no counts to give, and zero would claim nothing ran). The row keeps its height so the
            key doesn't jump; the not-read text wraps below it, into the padding under the key. */}
        <li className="flex h-4 items-start gap-2 text-2xs leading-3.5 text-muted-foreground">
          {cursorCell !== null &&
            (isBeforeCutoff(cursorCell) ? (
              <span className="min-w-0 flex-1 sm:-mr-12">
                Not read: older than the {formatCount(lanes.length)} newest sessions
              </span>
            ) : (
              <>
                <span className="flex-1">Running then</span>
                <span className="text-foreground tabular-nums">{totals[cursorCell] ?? 0}</span>
              </>
            ))}
        </li>
      </ul>
      <TimeTrack
        span={{ startMs, durationMs: endMs - startMs }}
        hideCursor
        className="cursor-zoom-in"
      >
        {/* oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- the chart's arrow keys and click step and zoom its cursor, as a canvas chart's do */}
        <figure
          // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- a drawn chart has no image source, so role=img gives it one name
          role="img"
          // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- the chart's arrow keys step its cursor, as a canvas chart's do
          tabIndex={0}
          data-bucket-count={STEP_CELLS}
          aria-label={`Sessions running at once, peaking at ${peak} on ${formatAxisMoment(startMs + peakIndex * cellMs, endMs - startMs)}. Arrow keys step through time, Enter zooms in.`}
          className="focus-frame relative h-(--plot)"
          style={PLOT_STYLE}
          onClick={(event) => {
            const box = event.currentTarget.getBoundingClientRect();
            zoomTo(startMs + ((event.clientX - box.left) / box.width) * (endMs - startMs));
          }}
          onKeyDown={(event) => {
            const cursor = getTimeCursor();
            if (event.key === "Enter" && cursor !== null) {
              zoomTo(cursor.timeMs);
              return;
            }
            if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
            event.preventDefault();
            const step = event.key === "ArrowRight" ? 1 : -1;
            const cell = Math.min(
              STEP_CELLS - 1,
              Math.max(0, (cursorCell ?? (step === 1 ? -1 : STEP_CELLS)) + step),
            );
            setTimeCursor(startMs + (cell + 0.5) * cellMs, CONCURRENCY_KEYS);
          }}
          onBlur={() => setTimeCursor(null, CONCURRENCY_KEYS)}
        >
          <ConcurrencyMarks plot={plot} startMs={startMs} endMs={endMs} cutoffMs={cutoffMs} />
        </figure>
      </TimeTrack>
    </div>
  );
}

/** The concurrency chart's marks: its gridlines, their counts, the stacked bands and the peak. */
function ConcurrencyMarks({
  plot: { ticks, yMax, paths, peak, peakIndex },
  startMs,
  endMs,
  cutoffMs,
}: {
  plot: {
    ticks: number[];
    yMax: number;
    paths: Array<{ band: Band; path: string }>;
    peak: number;
    peakIndex: number;
  };
  startMs: number;
  endMs: number;
  cutoffMs: number | null;
}) {
  const peakShare = (peakIndex + 0.5) / STEP_CELLS;
  const peakStyle: PeakStyle = {
    "--x": `${String(peakShare * 100)}%`,
    "--y": `${String((peak / yMax) * 100)}%`,
  };
  return (
    <>
      {ticks.map((tick) => (
        <GridLine key={tick} tick={tick} yMax={yMax} label={String(tick)} />
      ))}
      <svg
        aria-hidden="true"
        className="absolute inset-0 size-full overflow-visible"
        viewBox={`0 ${-yMax} ${STEP_CELLS} ${yMax}`}
        preserveAspectRatio="none"
      >
        {paths.map(({ band, path }) => (
          <path
            key={band.name}
            data-series={band.name}
            d={path}
            fill={band.fill}
            className="group-data-focusing/bands:not-data-focused:opacity-25"
          />
        ))}
      </svg>
      <span
        aria-hidden="true"
        className="pointer-events-none absolute bottom-(--y) left-(--x) flex -translate-x-1/2 flex-col items-center"
        style={peakStyle}
      >
        {/* Near an end, the label turns inward so it stays inside the plot's edges. */}
        <span
          className={cn(
            "mb-0.5 text-2xs whitespace-nowrap text-foreground tabular-nums",
            peakShare > 0.95 && "-translate-x-1/2",
            peakShare < 0.05 && "translate-x-1/2",
          )}
        >
          peak {peak}
        </span>
        <span className="h-1.5 w-px bg-foreground" />
      </span>
      <NotRead startMs={startMs} endMs={endMs} cutoffMs={cutoffMs} />
    </>
  );
}

/**
 * A lane per repository, its sessions packed into as few rows as fit them, each a bar from start to
 * end in one neutral tone, failures in solid red, running ones ending in the accent.
 */
function RepositoryLanes({
  lanes,
  startMs,
  endMs,
  cutoffMs,
  onHover,
}: {
  lanes: readonly Lane[];
  startMs: number;
  endMs: number;
  cutoffMs: number | null;
  onHover: (lane: Lane | null) => void;
}) {
  return (
    // With each lane's own 6px, 12px under the ruler; a rule between repositories, none under the ruler.
    <div className="flex flex-col pt-1.5 pb-2.5">
      {groupByRepository(lanes).map(([name, members]) => (
        <PackedGroup
          key={name}
          name={name}
          lanes={members}
          startMs={startMs}
          endMs={endMs}
          cutoffMs={cutoffMs}
          onHover={onHover}
        />
      ))}
    </div>
  );
}

/** Packs lanes into rows greedily by start, leaving `gapMs` between neighbours in a row. */
function packRows(lanes: readonly Lane[], gapMs: number): Lane[][] {
  const rows: Lane[][] = [];
  const ends: number[] = [];
  for (const lane of lanes.toSorted((a, b) => a.startMs - b.startMs)) {
    const index = ends.findIndex((end) => end + gapMs <= lane.startMs);
    if (index === -1) {
      rows.push([lane]);
      ends.push(lane.endMs);
    } else {
      rows[index]?.push(lane);
      ends[index] = lane.endMs;
    }
  }
  return rows;
}

// The rows a closed group keeps; the rest show on opening it.
const PACKED_ROWS_CLOSED = 5;

function PackedGroup({
  name,
  lanes,
  startMs,
  endMs,
  cutoffMs,
  onHover,
}: {
  name: string;
  lanes: readonly Lane[];
  startMs: number;
  endMs: number;
  cutoffMs: number | null;
  onHover: (lane: Lane | null) => void;
}) {
  const [isOpen, setIsOpen] = useState(false);
  const basis = useSpendBasis();
  const rows = packRows(lanes, (endMs - startMs) * 0.003);
  const shownRows = isOpen ? rows : rows.slice(0, PACKED_ROWS_CLOSED);
  const failedCount = lanes.filter((lane) => lane.status === "error").length;
  return (
    <div className="row-rule grid grid-cols-gutter pr-5 max-sm:grid-cols-1">
      <div className="flex min-w-0 items-start gap-3 py-1.5 pr-12 pl-5">
        <TruncatedText className="flex-1 text-sm text-foreground">{name}</TruncatedText>
        <span className="flex shrink-0 gap-2 pt-0.5 text-2xs text-muted-foreground tabular-nums">
          {failedCount > 0 && <span className="text-critical">{failedCount} failed</span>}
          <span>{lanes.length}</span>
        </span>
      </div>
      <TimeTrack
        span={{ startMs, durationMs: endMs - startMs }}
        hideCursor
        className="flex flex-col justify-center gap-0.5 py-1.5"
      >
        <NotRead startMs={startMs} endMs={endMs} cutoffMs={cutoffMs} />
        {shownRows.map((row, index) => (
          // oxlint-disable-next-line react/no-array-index-key -- a packed row is a position
          <div key={index} className="relative h-2.5">
            {row.map((lane) => {
              const left = timeShare(lane.startMs, startMs, endMs);
              const right = timeShare(lane.endMs, startMs, endMs);
              const bar: BarStyle = {
                "--x": `${String(left * 100)}%`,
                "--w": `max(2px, ${String((right - left) * 100)}%)`,
              };
              return (
                <Link
                  from="/"
                  key={lane.id}
                  to="/sessions/$sessionId"
                  params={{ sessionId: lane.id }}
                  aria-label={laneLabel(lane, basis)}
                  className={cn(
                    "absolute inset-y-0 left-(--x) w-(--w) hover:z-1 hover:outline-1 hover:outline-foreground focus-visible:z-1 focus-visible:outline-2 focus-visible:outline-ring",
                    lane.status === "error" ? "bg-critical" : "bg-neutral-3",
                    lane.isRunning && "bg-cursor",
                  )}
                  style={bar}
                  onPointerEnter={() => onHover(lane)}
                  onPointerLeave={() => onHover(null)}
                  onFocus={() => onHover(lane)}
                  onBlur={() => onHover(null)}
                />
              );
            })}
          </div>
        ))}
        {rows.length > PACKED_ROWS_CLOSED && (
          <button
            type="button"
            aria-expanded={isOpen}
            className="self-start text-2xs text-primary hover:underline"
            onClick={() => setIsOpen(!isOpen)}
          >
            {isOpen ? "Fewer rows" : `${rows.length - PACKED_ROWS_CLOSED} more rows`}
          </button>
        )}
      </TimeTrack>
    </div>
  );
}

function laneLabel(lane: Lane, basis: SpendBasis): string {
  return `${lane.title}: ${formatDuration(lane.endMs - lane.startMs)}, ${formatCount(lane.tokens)} tokens, ${spendText(lane.amounts, basis)}${lane.isRunning ? ", running" : ""}${lane.status === "error" ? ", failed" : ""}`;
}

/** The hovered session's facts, as the lanes' readout line. */
function Readout({ lane }: { lane: Lane }) {
  const basis = useSpendBasis();
  return (
    <span>
      <span className="font-medium text-foreground">
        <SessionName isPrompt={lane.isPrompt}>{lane.title}</SessionName>
      </span>
      {" · "}
      {harnessName(lane.harness)}
      {lane.project !== null && ` · ${lane.project.split("/").at(-1)}`}
      {" · "}
      {formatDuration(lane.endMs - lane.startMs)}
      {" · "}
      {formatCount(lane.tokens)} tokens
      {" · "}
      {spendText(lane.amounts, basis)}
      {lane.childCount > 0 && ` · ${lane.childCount} subagents`}
      {lane.isRunning && " · running"}
      {lane.status === "error" && <span className="text-critical"> · failed</span>}
    </span>
  );
}

/**
 * The part of the range before the drawn sessions, shaded as not read; the caveat sits in the
 * section title row's warning icon.
 */
function NotRead({
  startMs,
  endMs,
  cutoffMs,
}: {
  startMs: number;
  endMs: number;
  cutoffMs: number | null;
}) {
  if (cutoffMs === null || cutoffMs <= startMs) return null;
  const shade: WidthStyle = { "--w": `${String(timeShare(cutoffMs, startMs, endMs) * 100)}%` };
  return (
    <span
      aria-hidden="true"
      className="pointer-events-none absolute inset-y-0 left-0 z-1 w-(--w) coverage-shade"
      style={shade}
    />
  );
}
