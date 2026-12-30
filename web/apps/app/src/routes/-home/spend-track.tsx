import { cn } from "cn";
import { useEffect, useRef, useState } from "react";
import ChartNoAxesCombinedIcon from "lucide-react/icons/chart-no-axes-combined";
import type { CSSProperties, ReactNode } from "react";
import { modelLineColors, OTHER_MODELS_ID, seriesColor } from "#/components/charts/palette";
import { sumOf } from "#/components/charts/series";
import type { ChartSeries } from "#/components/charts/series";
import { trendPath } from "#/components/charts/trend-path";
import { useAppearance } from "#/lib/appearance";
import { useChartTheme } from "#/components/charts/use-chart-theme";
import { ModelMark, SeriesMark } from "#/components/ui/harness-logo";
import { isHarness } from "#/lib/harness";
import { useImportingMessage } from "#/lib/history-import";
import { Swatch } from "#/components/ui/swatch";
import { TruncatedText } from "#/components/ui/truncated-text";
import { formatAxisMoney, formatCount, formatTooltipTime } from "#/components/charts/format";
import { TimeTrack } from "#/components/trace/time-track";
import { RangeRuler } from "#/components/trace/time-ruler";
import { HOVER_CARD } from "#/components/ui/hover-card";
import type { MoneyKind } from "#/lib/billing";
import { InfoTip } from "#/components/ui/info-tip";
import { Button } from "#/components/ui/button";
import { PanelError } from "#/components/ui/panel-error";
import { Skeleton } from "#/components/ui/skeleton";
import {
  compactMoneyText,
  moneyText,
  SPEND_BASIS_EMPTY_PHRASES,
  SPEND_BASIS_NAMES,
  useSpendBasis,
} from "#/lib/billing";
import { useIsPhone } from "#/lib/breakpoints";
import { bucketedTimes, bucketsPhrase, metricTotal } from "#/lib/metric-reads";
import { failureOf } from "#/lib/refresh-failure";
import {
  anchorKeyboardCard,
  clearTimeCursor,
  setTimeCursor,
  timeShare,
  useTimeCursorSelect,
} from "#/lib/time-cursor";
import { pointEndMs } from "#/lib/time-range";
import type { TimeSpan, TimeWindow } from "#/lib/time-range";
import { basisAnswer, newTokensAnswer, overallValues } from "#/routes/usage/-components/usage-data";
import { figureAnswer, FIGURE_METRIC_IDS } from "#/routes/usage/-components/usage-queries";
import { useHomeFigures } from "./home-queries";
import { GridLine } from "./chart-track";
import type { GridStyle } from "./chart-track";
import { HOME_GROUPS, homeLines, sessionCounts } from "./home-trend";
import type { HomeMetric, HomeGroup } from "./home-trend";
import { OTHER_SURFACE_ID, useSurface } from "./surface";

const MONEY_KEYS = "money-keys";
const READOUT_LIMIT = 5;
const PLOT_HEIGHT = "h-60 sm:h-76";
const GROUP_COLORS = [
  "var(--series-2)",
  "var(--series-3)",
  "var(--series-4)",
  "var(--series-1)",
] as const;
/** Keep the peak clear of the top gridline before rounding up to a whole interval. */
const MAX_PEAK_SHARE = 0.97;
/** A round tick step for the trend, so the axis carries four to six lines. */
function tickStep(max: number): number {
  const magnitude = 10 ** Math.floor(Math.log10(max / 4));
  const scaled = max / 4 / magnitude;
  if (scaled >= 7) return magnitude * 10;
  if (scaled >= 3.5) return magnitude * 5;
  return magnitude * (scaled >= 1.5 ? 2 : 1);
}

function shareText(share: number): string {
  if (share < 0.001) return "<0.1%";
  if (share > 0.9995 && share < 1) return ">99.9%";
  return `${(share * 100).toFixed(1)}%`;
}

interface DotStyle extends GridStyle {
  "--x": string;
}
interface ShareStyle extends CSSProperties {
  "--share": string;
  "--color": string;
}

interface SpendTrackProps {
  timeWindow: TimeWindow;
  nowMs: number;
  timeZone: string | undefined;
  span: TimeSpan;
  metric: HomeMetric;
  group: HomeGroup;
  /** Grouping control beside Inspect peak in the title row. */
  actions: ReactNode;
}

/** One plot and one ranked key. Isolating a series rescales the plot, keeping the range totals. */
export function SpendTrack({
  timeWindow,
  nowMs,
  timeZone,
  span,
  metric,
  group,
  actions,
}: SpendTrackProps) {
  const [picked, setPicked] = useState<{ group: HomeGroup; id: string } | null>(null);
  const [isExpanded, setExpanded] = useState(false);
  const importing = useImportingMessage();
  const figuresQuery = useHomeFigures(timeWindow, nowMs, timeZone);
  const basis = useSpendBasis();
  const theme = useChartTheme();
  const figures = figuresQuery.data?.data;
  const isPhone = useIsPhone();
  const isMoney = metric === "spend";
  const answer = figures === undefined ? undefined : figureAnswer(figures, metric);
  const period =
    answer === undefined
      ? undefined
      : (isMoney ? basisAnswer(answer, basis) : newTokensAnswer(answer)).current;
  const surface = useSurface({
    response: group === "surface" ? period?.buckets : undefined,
    metric,
    basis,
  });
  const sessions = figures?.figures.find(
    (item) => item.metric === FIGURE_METRIC_IDS.sessions,
  )?.current;
  const counts = sessionCounts(sessions, group);
  const bucketed = period === undefined ? null : bucketedTimes(period.buckets);
  const startMs = period === undefined ? span.startMs : Date.parse(period.buckets.from);
  const endMs = period === undefined ? startMs + span.durationMs : Date.parse(period.buckets.to);
  const windowSpan = { startMs, durationMs: endMs - startMs };
  // Each bucket's end, so the cursor's selector only binary-searches.
  const ends =
    bucketed === null
      ? []
      : bucketed.times.map((_, index) => pointEndMs(bucketed.times, index, bucketed.bucket));
  // The bucket under the shared cursor: a move re-renders only the key's values and the dots.
  const cursorIndex = useTimeCursorSelect((cursor) => {
    if (bucketed === null || cursor === null || cursor.timeMs < startMs || cursor.timeMs > endMs) {
      return -1;
    }
    const { times } = bucketed;
    const last = times.length - 1;
    // The range's first and last buckets, often a few minutes of an hour, each keep a target at
    // least a two-hundredth of the range wide, so the pointer reaches them.
    const edgeMs = cursor.source === MONEY_KEYS ? 0 : (endMs - startMs) / 200;
    if (last >= 0 && cursor.timeMs >= Math.min(times[last] ?? endMs, endMs - edgeMs)) return last;
    if (last >= 0 && cursor.timeMs < Math.max(ends[0] ?? startMs, startMs + edgeMs)) return 0;
    let low = 0;
    let high = times.length - 1;
    while (low < high) {
      const middle = (low + high + 1) >> 1;
      if ((times[middle] ?? 0) <= cursor.timeMs) low = middle;
      else high = middle - 1;
    }
    return (times[low] ?? Infinity) <= cursor.timeMs && cursor.timeMs < (ends[low] ?? 0) ? low : -1;
  });

  const times = bucketed?.times ?? [];
  const all =
    period !== undefined && group !== "surface"
      ? homeLines(period, group, times.length, { isExpanded })
      : (surface.data ?? []);
  const positive = all.filter((line) => (line.overall ?? 0) > 0);
  // Model and surface series already rank the named entries and keep Other last.
  const lines =
    group === "model" || group === "surface"
      ? positive
      : positive.toSorted(
          (a, b) => (b.overall ?? 0) - (a.overall ?? 0) || a.id.localeCompare(b.id),
        );
  const modelColors =
    group === "model"
      ? modelLineColors(
          lines.map((line) => line.id),
          theme,
          "ranked",
        )
      : [];
  const colors = lines.map((line, index) => {
    if (group === "harness") return seriesColor("harness", line.id, index, theme);
    if (group === "surface" && line.id === OTHER_SURFACE_ID) return theme.fg3;
    if (line.id === "") return theme.neutralSteps[1] ?? theme.fg3;
    return (
      modelColors[index] ??
      GROUP_COLORS[index] ??
      theme.neutralSteps[index - GROUP_COLORS.length + 2] ??
      theme.fg1
    );
  });
  const mark = (id: string, index: number) => {
    const color = colors[index] ?? theme.fg3;
    if (group === "model") return <ModelMark model={id} color={color} />;
    if (group === "harness" && isHarness(id)) return <SeriesMark color={color} logo={id} />;
    return <Swatch color={color} />;
  };
  const selected = lines.findIndex((line) => picked?.group === group && line.id === picked.id);
  const active = lines[selected];
  // Keep the readout and shares on the same snapshot while a surface refresh lands.
  let whole = period === undefined ? [] : overallValues(period.buckets, times.length);
  if (group === "surface")
    whole = times.map((_, i) => sumOf(lines.map((line) => line.values[i] ?? 0)));
  const values = (active?.values ?? whole).map((v) => v ?? 0);
  // Inspect peak follows the highest visible point. The interval readout includes
  // the total across all series until the reader isolates one.
  const visible = active ? [active] : lines;
  const heights =
    visible.length === 0
      ? values
      : times.map((_, i) => Math.max(...visible.map((line) => line.values[i] ?? 0)));
  const max = Math.max(0, ...heights);
  const ceiling = max / MAX_PEAK_SHARE;
  const step = max === 0 ? 1 : Math.max(isMoney ? 0.01 : 1, tickStep(ceiling));
  const intervals = Math.max(1, Math.ceil(ceiling / step));
  const yMax = intervals * step;
  const ticks = Array.from({ length: intervals + 1 }, (_, index) => index * step);
  const xs = times.map(
    (time, index) =>
      (timeShare(time, startMs, endMs) + timeShare(ends[index] ?? time, startMs, endMs)) / 2,
  );
  const rangeTotal = period === undefined ? 0 : metricTotal(period.total);
  const total = group === "surface" ? sumOf(whole) : rangeTotal;
  const dot: DotStyle | null =
    cursorIndex < 0
      ? null
      : {
          "--x": `${String((xs[cursorIndex] ?? 0) * 100)}%`,
          "--y": `${String(((heights[cursorIndex] ?? 0) / yMax) * 100)}%`,
        };
  const title = isMoney ? "Money over time" : "New tokens over time";
  const label = isMoney ? SPEND_BASIS_NAMES[basis] : "New tokens";
  const reading = (n: number, kind: MoneyKind = basis) =>
    isMoney ? moneyText(kind, n) : n.toLocaleString();
  const peakButton = useRef<HTMLButtonElement>(null);
  const isInspecting = useTimeCursorSelect((cursor) => cursor?.source === MONEY_KEYS);
  const peak = heights.indexOf(max);
  const isPeak = isInspecting && peak >= 0 && cursorIndex === peak;
  const failure = failureOf(group === "surface" ? [figuresQuery, surface] : [figuresQuery]);
  const hasOther = lines.some((line) => line.id === OTHER_MODELS_ID);
  const inspect = (index: number) => {
    const time = times[index];
    if (time === undefined) return;
    anchorKeyboardCard();
    setTimeCursor(
      (Math.max(time, startMs) + Math.min(ends[index] ?? endMs, endMs)) / 2,
      MONEY_KEYS,
    );
  };
  useEffect(() => {
    const release = (event: PointerEvent) => {
      if (event.target instanceof Node && peakButton.current?.contains(event.target) === true)
        return;
      clearTimeCursor({ source: MONEY_KEYS });
    };
    document.addEventListener("pointerdown", release, true);
    return () => {
      document.removeEventListener("pointerdown", release, true);
      clearTimeCursor({ source: MONEY_KEYS });
    };
  }, []);
  const head = (
    <div className="section-head max-sm:gap-1">
      <span className="flex items-center gap-1">
        <h3 className="section-title" aria-label={title}>
          {isMoney ? "Money" : "New tokens"}
          <span className="max-[390px]:hidden"> over time</span>
        </h3>
        <InfoTip label="About the trend">
          Select a row to isolate its trend. Arrow keys step through intervals. The table keeps
          totals for the whole range. A session can use several models.
        </InfoTip>
      </span>
      <span className="text-xs text-muted-foreground max-sm:sr-only">
        {period === undefined
          ? failure === null && <Skeleton className="h-3 w-20" />
          : bucketsPhrase(period.buckets)}
      </span>
      <div className="ml-auto flex min-w-0 items-center gap-2 max-sm:gap-1">
        {(max > 0 || period === undefined) && (
          <Button
            className={cn(period === undefined && "invisible")}
            variant="ghost"
            size="icon-phone"
            ref={peakButton}
            aria-pressed={isPeak}
            onClick={() => (isPeak ? clearTimeCursor({ source: MONEY_KEYS }) : inspect(peak))}
            onBlur={() => setTimeCursor(null, MONEY_KEYS)}
          >
            <ChartNoAxesCombinedIcon className="sm:hidden" aria-hidden="true" />
            <span className="max-sm:sr-only">Inspect peak</span>
          </Button>
        )}
        {actions}
      </div>
    </div>
  );
  if (
    period === undefined ||
    bucketed === null ||
    (group === "surface" && surface.data === undefined)
  ) {
    return (
      <>
        {head}
        {failure === null ? (
          <div className="px-5 pt-4" aria-label="Loading trend">
            <div className="sm:pl-8">
              <Skeleton shape="plot" className={PLOT_HEIGHT} />
            </div>
            <div className="pt-16 pb-11 max-sm:pb-20">
              {[1, 2, 3, 4, 5].map((i) => (
                <div
                  key={i}
                  className="flex h-8 items-center justify-between max-sm:h-11 pointer-coarse:h-11"
                >
                  <Skeleton className="h-4 w-24" />
                  <Skeleton className="h-4 w-16" />
                </div>
              ))}
            </div>
          </div>
        ) : (
          <PanelError {...failure} />
        )}
      </>
    );
  }
  if (total === 0)
    return (
      <>
        {head}
        <p className="px-5 py-3 text-sm text-muted-foreground">
          {importing ??
            `${isMoney ? SPEND_BASIS_EMPTY_PHRASES[basis] : "No new tokens"} in this range`}
        </p>
      </>
    );
  const isGrouped = group === "harness" || group === "model";
  // Keep the series under the dot visible even when its range total ranks below the cutoff.
  // Carry its original index so the colour still matches the table.
  const readout = cursorIndex < 0 || active !== undefined ? [] : [...lines.entries()];
  if (readout.length > READOUT_LIMIT) {
    const highest = readout.findIndex(
      ([, line]) => line.values[cursorIndex] === heights[cursorIndex],
    );
    if (highest >= READOUT_LIMIT) {
      const promoted = readout.splice(highest, 1);
      readout.splice(READOUT_LIMIT - 1, 0, ...promoted);
    }
  }
  return (
    <div className="min-w-0">
      {head}
      {failure !== null && <PanelError {...failure} />}
      <div className="px-5 pt-4 sm:pl-13">
        <TimeTrack span={windowSpan}>
          {/* oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- the chart's arrow keys step its cursor */}
          <figure
            // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- the arrow keys inspect one bucket
            tabIndex={0}
            aria-label={`${title}. Arrow keys step through time.`}
            data-bucket-count={times.length}
            className={cn("focus-frame relative touch-pan-y", PLOT_HEIGHT)}
            onKeyDown={(event) => {
              if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
              event.preventDefault();
              const direction = event.key === "ArrowRight" ? 1 : -1;
              const from = cursorIndex === -1 && direction < 0 ? times.length : cursorIndex;
              inspect(Math.min(times.length - 1, Math.max(0, from + direction)));
            }}
            onBlur={() => setTimeCursor(null, MONEY_KEYS)}
            onClick={(event) => {
              const box = event.currentTarget.getBoundingClientRect();
              if (box.width === 0) return;
              anchorKeyboardCard();
              setTimeCursor(
                startMs + ((event.clientX - box.left) / box.width) * (endMs - startMs),
                MONEY_KEYS,
              );
            }}
          >
            <TrendMarks
              description={`${title}: ${active?.name ?? label} ${reading(active?.overall ?? total, active?.moneyKind)}`}
              ticks={ticks}
              yMax={yMax}
              values={values}
              xs={xs}
              series={visible}
              colors={active ? [colors[selected] ?? theme.accent] : colors}
              isMoney={isMoney}
            />
            {dot !== null && (
              <span
                aria-hidden="true"
                className="pointer-events-none absolute bottom-(--y) left-(--x) z-20 size-1.5 -translate-x-1/2 translate-y-1/2 rounded-full bg-foreground"
                style={dot}
              />
            )}
          </figure>
          {dot !== null && (
            <output
              aria-live={isInspecting ? "polite" : "off"}
              className={cn(
                HOVER_CARD.surface,
                "pointer-events-none absolute top-1 z-30 w-56 max-w-full tabular-nums max-sm:w-48",
                (xs[cursorIndex] ?? 0) < 0.5 ? "right-0" : "left-0",
              )}
            >
              <span className={cn(HOVER_CARD.title, "block")}>
                {formatTooltipTime(times[cursorIndex] ?? startMs, {
                  bucket: bucketed.bucket,
                  spanMs: endMs - startMs,
                  endMs: Math.min(endMs, ends[cursorIndex] ?? endMs),
                })}
              </span>
              {readout.slice(0, READOUT_LIMIT).map(([i, line]) => (
                <span key={line.id} className="flex items-center gap-2">
                  {mark(line.id, i)}
                  <span className="min-w-0 flex-1 truncate">{line.name}</span>
                  {reading(line.values[cursorIndex] ?? 0, line.moneyKind)}
                </span>
              ))}
              {readout.length > READOUT_LIMIT && (
                <span className="flex justify-between gap-2">
                  <span>Remaining {readout.length - READOUT_LIMIT}</span>
                  {reading(
                    sumOf(
                      readout.slice(READOUT_LIMIT).map(([, line]) => line.values[cursorIndex] ?? 0),
                    ),
                  )}
                </span>
              )}
              <span
                className={cn(
                  "flex justify-between gap-2 font-medium",
                  active === undefined && HOVER_CARD.divider,
                )}
              >
                <span className="truncate">{active?.name ?? label}</span>
                {reading(values[cursorIndex] ?? 0, active?.moneyKind)}
              </span>
            </output>
          )}
        </TimeTrack>
      </div>
      <RangeRuler span={windowSpan} className="static! max-sm:pl-5 sm:home-axis" label={<span />} />
      {lines.length === 0 ? (
        <ul aria-label="Lines" className="px-5 py-2">
          <li className="flex justify-between">
            <span>{label}</span>
            <span>{reading(total)}</span>
          </li>
        </ul>
      ) : (
        <div className="text-xs tabular-nums">
          <div className={cn(ROW, "h-8 text-muted-foreground")}>
            <span>{HOME_GROUPS[group]}</span>
            <span className="text-right max-sm:hidden">{isGrouped && "Sessions"}</span>
            <span className="max-sm:hidden">Share</span>
            <span className="text-right sm:hidden">Share</span>
            <span className="text-right max-sm:hidden" />
            <span className="text-right">{label}</span>
          </div>
          {lines.map((line, index) => {
            const amount = line.overall ?? sumOf(line.values);
            const count = counts.get(line.id);
            const share = amount / total;
            const style: ShareStyle = {
              "--share": `${String(share * 100)}%`,
              "--color": colors[index] ?? theme.fg3,
            };
            return (
              <button
                type="button"
                key={line.id}
                aria-pressed={line.id === active?.id}
                className={cn(
                  ROW,
                  "min-h-8 pressable border-t border-line py-1 hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring aria-pressed:bg-active max-sm:min-h-11 pointer-coarse:min-h-11",
                )}
                onClick={() => setPicked(line.id === active?.id ? null : { group, id: line.id })}
              >
                <span className="flex min-w-0 items-center gap-2">
                  {mark(line.id, index)}
                  <span className="min-w-0">
                    <TruncatedText>{line.name}</TruncatedText>
                    {count !== undefined && (
                      <span className="block text-2xs text-muted-foreground sm:hidden">
                        {formatCount(count)} {count === 1 ? "session" : "sessions"}
                      </span>
                    )}
                  </span>
                </span>
                <span className="text-right text-muted-foreground max-sm:hidden">
                  {isGrouped && (count?.toLocaleString() ?? "–")}
                </span>
                <span
                  className="h-1.5 overflow-clip rounded-xs bg-muted max-sm:hidden"
                  style={style}
                >
                  <span className="block h-full w-(--share) bg-(--color)" />
                </span>
                <span className="text-right text-muted-foreground">{shareText(share)}</span>
                <span className="text-right font-medium max-sm:wrap-anywhere">
                  {isMoney
                    ? (isPhone ? compactMoneyText : moneyText)(line.moneyKind ?? basis, amount)
                    : formatCount(amount)}
                </span>
              </button>
            );
          })}
          <div className="flex min-h-11 flex-wrap items-center justify-between gap-x-3 gap-y-1 border-t border-line px-5 py-2">
            {group === "model" && (hasOther || isExpanded) && (
              <Button
                size="default"
                variant="ghost"
                className="-ml-2"
                onClick={() => {
                  setExpanded(!isExpanded);
                  setPicked(null);
                }}
              >
                {isExpanded ? "Group smaller models" : "Show all models"}
              </Button>
            )}
            <span className="text-muted-foreground max-sm:order-last max-sm:w-full">
              {group === "model" && "A session can use several models. "}
              {group === "surface" && "Unknown means no session entry point was recorded. "}
              {group === "started_by" && "Some turns have no recorded starter. "}
              {active === undefined
                ? "Select a row to isolate its trend."
                : `Showing ${active.name}.`}
            </span>
            {active !== undefined && (
              <Button
                size="default"
                variant="ghost"
                className="-mr-2 ml-auto"
                onClick={() => setPicked(null)}
              >
                Show all series
              </Button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}

const ROW =
  "grid w-full grid-cols-home-share-phone items-center gap-2 px-5 text-left sm:grid-cols-home-share sm:gap-4";
/** Overlay each series at its own reading. Only an unsplit response needs a total line. */
function TrendMarks({
  description,
  ticks,
  yMax,
  values,
  xs,
  series,
  colors,
  isMoney,
}: {
  description: string;
  isMoney: boolean;
  series: readonly ChartSeries[];
  colors: readonly string[];
  ticks: readonly number[];
  yMax: number;
  values: readonly number[];
  xs: readonly number[];
}) {
  const { chartStyle } = useAppearance();
  const isSmooth = chartStyle.lines === "smooth";
  // A single reading spans the whole interval.
  const indices = values.length === 1 ? [0, 1] : values.map((_, i) => i);
  const x = (i: number) => (values.length === 1 ? i : (xs[i] ?? 0));
  const plots = series.length === 0 ? [{ id: "total", values }] : series;
  const paths = plots.map((line, index) => {
    const y = (i: number) => 1 - (line.values[values.length === 1 ? 0 : i] ?? 0) / yMax;
    const { stroke, fill } = trendPath(indices, x, y, { isSmooth, lower: () => 1 });
    return { id: line.id, color: colors[index] ?? "var(--fg-1)", stroke, fill };
  });
  return (
    <>
      {ticks.map((tick) => (
        <GridLine
          key={tick}
          tick={tick}
          yMax={yMax}
          label={isMoney ? formatAxisMoney(tick, yMax) : formatCount(tick)}
        />
      ))}
      <svg
        role="img"
        aria-label={description}
        className="absolute inset-0 size-full overflow-visible"
        viewBox="0 0 1 1"
        preserveAspectRatio="none"
      >
        {paths.map(({ id, fill, color }) => (
          <g key={id} color={color}>
            <path d={fill} className="fill-current opacity-10 dark:opacity-15" />
          </g>
        ))}
        {/* Paint the leading series last so overlapping lines never hide it. */}
        {paths.toReversed().map(({ id, stroke, color }) => (
          <path
            key={id}
            d={stroke}
            fill="none"
            stroke={color}
            strokeWidth={1.5}
            strokeLinejoin="round"
            vectorEffect="non-scaling-stroke"
          />
        ))}
      </svg>
    </>
  );
}
