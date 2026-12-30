import { windowLabel, windowMinutes } from "#/lib/quota-window";
import type {
  ExtraUsageOutput,
  MetricResponseOutput,
  MetricSeriesOutput,
  RouteHintOutput,
  TightnessOutput,
  WindowOutlookOutput,
} from "@scry/api/model";
import type {
  BucketedTimes,
  ChartEvent,
  TimeSeriesData,
  TimeSeriesLine,
} from "#/components/charts/options";
import { formatSentenceDuration } from "#/components/charts/format";
import { NO_BILLING_AMOUNTS, basisAmount, isBillingKind, presentBillingKinds } from "#/lib/billing";
import type { BillingAmounts, SpendBasis } from "#/lib/billing";
import { isHarness } from "#/lib/harness";
import type { Harness } from "#/lib/harness";
import { modelName } from "#/lib/model-name";
import { bucketedTimes, pointValue } from "#/lib/metric-reads";
import { dimensionOf, seriesKey } from "#/lib/metric-pages";
import { DAY_MS, HOUR_MS, MINUTE_MS, nominalSpanMs, pointEndMs } from "#/lib/time-range";

/** The dimensions a quota reading is kept by: one line per login's window. */
export const WINDOW_DIMENSIONS = ["harness", "account", "email", "window"] as const;

/** The dimensions an extra-usage reading is kept by; money keeps its billing kind. */
export const EXTRA_USAGE_DIMENSIONS = ["harness", "account", "email", "billing_kind"] as const;

/** An account as a person reads it: its email, else its id's first 8 characters. */
export function accountLabel(account: string | null, email: string | null): string {
  if (email !== null) return email;
  if (account !== null) return account.slice(0, 8);
  return "Account unknown";
}

/** The key of a login: its harness and account, as [`Login`]'s `id`. */
function loginKey(harness: string, account: string | null): string {
  return `${harness}\u0000${account ?? ""}`;
}

/** A login, harness and account, as the page names it. */
interface Login {
  /** The login's key: harness, account. */
  readonly id: string;
  readonly harness: string;
  /** The harness when scry knows it, for the meter's color. */
  readonly knownHarness: Harness | null;
  /** The login's raw account id, or null when the reading had none. */
  readonly account: string | null;
  readonly name: string;
}

/** The login of `harness`'s `account`, named by `email`. */
function loginOf(harness: string, account: string | null, email: string | null): Login {
  return {
    id: loginKey(harness, account),
    harness,
    knownHarness: isHarness(harness) ? harness : null,
    account,
    name: accountLabel(account, email),
  };
}

/** How two logins sort: by harness, then name. */
function byHarnessThenName(
  a: Pick<Login, "harness" | "name">,
  b: Pick<Login, "harness" | "name">,
): number {
  return a.harness.localeCompare(b.harness) || a.name.localeCompare(b.name);
}

/** A window's used share, and where the current rate takes it by its reset. */
interface MeterShare {
  readonly usedPercent: number;
  /** The share projected at the reset at the current rate. */
  readonly projectedPercent: number;
}

/** One window of a login as the server judged it as of now, laid out for a meter. */
export interface WindowMeter {
  readonly window: string;
  readonly label: string;
  /** How close the server judged it to stopping work, which ranks it. */
  readonly tightness: TightnessOutput;
  /** Its share; null when its reading holds no used share. */
  readonly share: MeterShare | null;
  /** Where an even pace through the window stands now; null when its length or reset is unknown. */
  readonly pacePercent: number | null;
  /**
   * What happens next, such as "runs out in 1 h 20 m"; "no used share in the reading" when its
   * reading holds none.
   */
  readonly outlook: string;
  /** Whether it is used up or runs out before its reset: the case its meter turns `critical` for. */
  readonly isOutBeforeReset: boolean;
  /** When it resets, such as "in 3 h 3 min · Thu 06:00"; null when no reset is known. */
  readonly resetLabel: string | null;
}

/** A login's windows, shortest first. */
export interface LoginMeters extends Login {
  readonly windows: readonly WindowMeter[];
}

export interface QuotaClocks {
  readonly timeZone: string | undefined;
  readonly weekdayClock: Intl.DateTimeFormat;
  readonly clockOnly: Intl.DateTimeFormat;
  readonly monthDay: Intl.DateTimeFormat;
  readonly monthDayClock: Intl.DateTimeFormat;
}

const clocksByZone = new Map<string | undefined, QuotaClocks>();

/** Quota readings use the dashboard's display zone even when the browser is elsewhere. */
export function quotaClocks(timeZone: string | undefined): QuotaClocks {
  const cached = clocksByZone.get(timeZone);
  if (cached !== undefined) return cached;
  const time = { timeZone, hour: "2-digit", minute: "2-digit", hourCycle: "h23" } as const;
  const date = { timeZone, month: "short", day: "numeric" } as const;
  const clocks = {
    timeZone,
    weekdayClock: new Intl.DateTimeFormat("en-US", { ...time, weekday: "short" }),
    clockOnly: new Intl.DateTimeFormat("en-US", time),
    monthDay: new Intl.DateTimeFormat("en-US", date),
    monthDayClock: new Intl.DateTimeFormat("en-US", { ...date, ...time }),
  };
  clocksByZone.set(timeZone, clocks);
  return clocks;
}

export const { weekdayClock } = quotaClocks(undefined);

/** Clamps a percentage reading to 0–100 for a bar's width or tick position. */
export function clampPercent(percent: number): number {
  return Math.min(100, Math.max(0, percent));
}

/** A window's standing against even pace through its period. */
export type PaceState = "used up" | "ahead of pace" | "within pace";

/** A window's place against even pace: used up, ahead of it or within it; null when pace is unknown. */
export function paceState(meter: WindowMeter, usedPercent: number): PaceState | null {
  if (usedPercent >= 100) return "used up";
  if (meter.pacePercent === null) return null;
  return usedPercent > meter.pacePercent ? "ahead of pace" : "within pace";
}

export const PACE_TONE = {
  "used up": "critical",
  "ahead of pace": "warning",
  "within pace": "muted",
} as const satisfies Record<PaceState, "critical" | "warning" | "muted">;

export const PACE_FILL = {
  "used up": "bg-critical",
  "ahead of pace": "bg-warning",
  "within pace": "bg-neutral-2",
} as const satisfies Record<PaceState, string>;

/**
 * When a window's period nominally opened, in epoch milliseconds: `resetsAt` less the window's
 * nominal length; null when either the reset or the length is unknown.
 */
export function nominalWindowStartMs(window: string, resetsAt: string | null): number | null {
  const minutes = windowMinutes(window);
  if (resetsAt === null || minutes === null) return null;
  return Date.parse(resetsAt) - minutes * MINUTE_MS;
}

/** A wait in whole minutes as a reset names it: "3 h 3 min", "45 min", "6 d 4 h". */
export function waitText(ms: number): string {
  const minutes = Math.max(0, Math.round(ms / MINUTE_MS));
  const days = Math.floor(minutes / 1_440);
  const hours = Math.floor((minutes % 1_440) / 60);
  const rest = minutes % 60;
  if (days > 0) return hours === 0 ? `${days} d` : `${days} d ${hours} h`;
  if (hours > 0) return rest === 0 ? `${hours} h` : `${hours} h ${rest} min`;
  return `${rest} min`;
}

/**
 * When a window resets, seen from `nowMs`, its weekday and clock time in the reader's zone: "in 3
 * h 3 min · Thu 06:00".
 */
function resetLabel(resetsAt: string, nowMs: number, clock: Intl.DateTimeFormat): string {
  const resetMs = Date.parse(resetsAt);
  return `in ${waitText(resetMs - nowMs)} · ${clock.format(resetMs)}`;
}

/** What happens next to a window as `tightness` judges it; its reset reads apart. */
function outlookOf(tightness: TightnessOutput): string {
  switch (tightness.kind) {
    case "used_up":
      return "used up";
    case "runs_out_before_reset":
      return `runs out in ${formatSentenceDuration(tightness.runway_hours * HOUR_MS)}`;
    case "lasts": {
      const { runway_hours: runwayHours, resets_at: resetsAt } = tightness;
      if (runwayHours === null) return "not being used up";
      return resetsAt === null
        ? `runs out in ${formatSentenceDuration(runwayHours * HOUR_MS)} at the current rate`
        : "lasts at the current rate";
    }
    case "runway_unknown":
      return "rate unknown since its last reading";
    default: {
      const unknown: never = tightness;
      throw new Error(`cannot read window tightness ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * Hours from now until a window as `tightness` judges it runs out at the current rate; null when
 * it is used up, isn't being used up or its rate is unknown, so it stays at its share.
 */
function runwayHoursOf(tightness: TightnessOutput): number | null {
  switch (tightness.kind) {
    case "lasts":
    case "runs_out_before_reset":
      return tightness.runway_hours;
    case "used_up":
    case "runway_unknown":
      return null;
    default: {
      const unknown: never = tightness;
      throw new Error(`cannot read window tightness ${JSON.stringify(unknown)}`);
    }
  }
}

/** `window` as a meter, its pace and projection taken at `nowMs`, when the server judged it. */
function meterOf(
  window: WindowOutlookOutput,
  nowMs: number,
  clock: Intl.DateTimeFormat,
): WindowMeter {
  const minutes = windowMinutes(window.window);
  const { tightness, used_percent: used } = window;
  const leftMs = tightness.resets_at === null ? null : Date.parse(tightness.resets_at) - nowMs;
  const runwayHours = runwayHoursOf(tightness);
  return {
    window: window.window,
    label: windowLabel(window.window),
    tightness,
    share:
      used === null
        ? null
        : {
            usedPercent: used,
            // The rate that runs the window out in its runway, held to the reset.
            projectedPercent:
              leftMs === null || runwayHours === null
                ? used
                : used + ((100 - used) * leftMs) / (runwayHours * HOUR_MS),
          },
    pacePercent:
      minutes === null || leftMs === null
        ? null
        : Math.max(0, 100 - (leftMs / (minutes * MINUTE_MS)) * 100),
    outlook: used === null ? "no used share in the reading" : outlookOf(tightness),
    isOutBeforeReset: tightness.kind === "used_up" || tightness.kind === "runs_out_before_reset",
    resetLabel: tightness.resets_at === null ? null : resetLabel(tightness.resets_at, nowMs, clock),
  };
}

/**
 * One login per option of the route hint `hint`, its windows shortest first, then by name, without
 * a window of no length, such as Codex's `minutes_0` slot, which has no pace to show; logins sorted
 * by harness, then name. `nowMs` is when the hint was read, which its windows are judged as of.
 */
export function loginMeters(
  hint: RouteHintOutput,
  nowMs: number,
  clock = weekdayClock,
): LoginMeters[] {
  const byLength = (a: WindowMeter, b: WindowMeter) =>
    (windowMinutes(a.window) ?? Number.POSITIVE_INFINITY) -
      (windowMinutes(b.window) ?? Number.POSITIVE_INFINITY) || a.window.localeCompare(b.window);
  const meters = hint.options.map((option) => {
    const windows = option.windows
      .filter(({ window }) => windowMinutes(window) !== 0)
      .map((window) => meterOf(window, nowMs, clock));
    windows.sort(byLength);
    return { ...loginOf(option.harness, option.account, option.email), windows };
  });
  meters.sort(byHarnessThenName);
  return meters;
}

/** One login's extra-usage counter at its latest reading. */
export interface LoginExtraUsage {
  readonly id: string;
  readonly harness: string;
  readonly name: string;
  /** The counter: money spent past the plan's windows this billing period. */
  readonly spentUsd: number;
  /** When the hour of its latest reading started, in epoch milliseconds. */
  readonly readingHourMs: number;
}

/**
 * Each login's latest extra-usage counter in `history`, `quota.extra_usage_spent` per hour, by
 * harness then name; a login with no reading in it has none.
 */
export function latestExtraUsages(history: MetricResponseOutput): LoginExtraUsage[] {
  const { times } = bucketedTimes(history);
  const rows = history.series.flatMap((series) => {
    for (let index = series.points.length - 1; index >= 0; index -= 1) {
      const spentUsd = pointValue(history, series.points[index], "spent");
      const readingHourMs = times[index];
      if (spentUsd === null || readingHourMs === undefined) continue;
      const harness = dimensionOf(history, series, "harness") ?? "";
      const account = dimensionOf(history, series, "account");
      return [
        {
          id: loginKey(harness, account),
          harness,
          name: accountLabel(account, dimensionOf(history, series, "email")),
          spentUsd,
          readingHourMs,
        },
      ];
    }
    return [];
  });
  rows.sort(byHarnessThenName);
  return rows;
}

/** Why a login's extra usage is off, and since when. */
export interface ExtraUsageOff {
  /** When its first reading in this state was fetched, in epoch milliseconds; null when it held through every reading the state endpoint read. */
  readonly sinceMs: number | null;
  /** Why, in words, such as "organisation limit"; null when the reading names no reason. */
  readonly reason: string | null;
}

/** One login's extra usage as the panel lists it: its latest counter, and whether it is off. */
export interface ExtraUsageRow {
  readonly id: string;
  readonly harness: string;
  readonly name: string;
  /** Its latest counter in the lookback; null when it has none, as for a login that is off. */
  readonly latest: LoginExtraUsage | null;
  /** Why and since when it is off; null while it is on or its state is unknown. */
  readonly off: ExtraUsageOff | null;
}

/** Why an account's extra usage is off, in words, from its state's fields; null when none says. */
function offReason(state: ExtraUsageOutput["accounts"][number]): string | null {
  const reason = state.disabled_reason;
  if (reason?.startsWith("org_level") === true) return "organisation limit";
  if (state.is_user_disabled === true) return "switched off by its user";
  if (state.is_spend_limit_reached === true) return "spend limit reached";
  return reason === null ? null : reason.replaceAll("_", " ");
}

/**
 * Each login's extra usage: its latest counter in `history` (`latestExtraUsages`) and, from
 * `states` (`GET /quota/extra-usage`, Claude Code's accounts), whether it is off, so a counter the
 * usage cache stopped sending reads as off with its reason. A login that is off with no counter in
 * the lookback is listed too. By harness then name.
 */
export function extraUsageRows(
  history: MetricResponseOutput,
  states: ExtraUsageOutput,
): ExtraUsageRow[] {
  const offById = new Map(
    states.accounts
      .filter((state) => state.is_enabled === false)
      .map((state) => [
        loginKey("claude-code", state.account),
        {
          account: state.account,
          off: {
            sinceMs: state.since === null ? null : Date.parse(state.since),
            reason: offReason(state),
          },
        },
      ]),
  );
  const counted = latestExtraUsages(history).map((latest) => ({
    id: latest.id,
    harness: latest.harness,
    name: latest.name,
    latest,
    off: offById.get(latest.id)?.off ?? null,
  }));
  const uncounted = [...offById.entries()]
    .filter(([id]) => !counted.some((row) => row.id === id))
    .map(([id, { account, off }]) => ({
      id,
      harness: "claude-code",
      name: accountLabel(account, null),
      latest: null,
      off,
    }));
  const rows = [...counted, ...uncounted];
  rows.sort(byHarnessThenName);
  return rows;
}

/** A login's used share per chart bucket, one line per window, and its windows' resets. */
export interface LoginChart extends Login {
  /**
   * Each window's used share, and, where its resets loaded, the even pace of each window of known
   * length spanning at least `PACE_BUCKETS_MIN` buckets, dashed.
   */
  readonly lines: TimeSeriesData;
  /** A mark at each reset of its windows in the range. */
  readonly resets: readonly ChartEvent[];
}

/**
 * How far a window's reset may move between readings and still be the same period's: readings of
 * one reset differ by up to 5 s.
 */
const PERIOD_SHIFT_MS = 60_000;

/** One period of a window, from its readings of `quota.resets_at`. */
interface Period {
  /** The reset its readings name, which its even pace runs to, in epoch milliseconds. */
  readonly resetMs: number;
  /**
   * When it reset, in epoch milliseconds: its `resetMs`, or, when its limit is reset early, the
   * start of the bucket whose reading first names the next period.
   */
  readonly endMs: number;
}

/**
 * When the reading of bucket `index` of `times` was taken at the latest: the bucket's end, or
 * `nowMs` in the bucket now falls in.
 */
function readingMs(times: BucketedTimes, index: number, nowMs: number): number {
  return Math.min(pointEndMs(times.times, index, times.bucket), nowMs);
}

/**
 * The periods the readings of `resets`' `series` name, in the order they came, `nowMs` when they
 * were read: a reset more than `PERIOD_SHIFT_MS` from the last one starts a new period.
 */
function periodsOf(
  resets: MetricResponseOutput,
  series: MetricSeriesOutput,
  nowMs: number,
): Period[] {
  const times = bucketedTimes(resets);
  const minutes = windowMinutes(dimensionOf(resets, series, "window") ?? "");
  const periods: Array<{ resetMs: number; endMs: number }> = [];
  for (const [index, point] of series.points.entries()) {
    const seconds = pointValue(resets, point, "resets_at");
    if (seconds === null) continue;
    const resetMs = seconds * 1000;
    const last = periods.at(-1);
    if (last !== undefined && Math.abs(resetMs - last.resetMs) <= PERIOD_SHIFT_MS) {
      continue;
    }
    // A reading of the next period means the last one's limit was reset early, within this
    // bucket, when it was taken before the last period's reset or names a reset sooner than a
    // whole window after it; the second also catches a bucket that ends at the reset, whose
    // readings all predate it. The bucket's share is the new period's, so the old one ends where
    // the bucket starts, or at its own reset when an unseen start of the next period left the
    // bucket after it.
    const isEarly =
      last !== undefined &&
      (readingMs(times, index, nowMs) < last.resetMs ||
        (minutes !== null && resetMs < last.resetMs + minutes * MINUTE_MS - PERIOD_SHIFT_MS));
    if (isEarly) {
      last.endMs = Math.min(Date.parse(point.start), last.resetMs);
    }
    periods.push({ resetMs, endMs: resetMs });
  }
  return periods;
}

/**
 * How many of a chart's buckets a window's period spans at least for its even pace to draw: over
 * fewer, the pace is a zigzag.
 */
const PACE_BUCKETS_MIN = 4;

/**
 * An even pace through a window of `minutes` per bucket of `times`, from 0% at the start of each
 * of `periods` to 100% at its reset; null where no known period covers the bucket.
 */
function evenPace(
  times: BucketedTimes,
  periods: readonly Period[],
  minutes: number,
  nowMs: number,
): Array<number | null> {
  const lengthMs = minutes * MINUTE_MS;
  const byEnd = periods.toSorted((a, b) => a.endMs - b.endMs);
  return times.times.map((_, index) => {
    // A bucket's used share is its latest reading, so its pace is taken at the bucket's end, in
    // the period that ends on or after it, give or take the readings' jitter.
    const atMs = readingMs(times, index, nowMs);
    const period = byEnd.find((candidate) => candidate.endMs >= atMs - PERIOD_SHIFT_MS);
    if (period === undefined || atMs < period.resetMs - lengthMs) return null;
    return Math.min(100, ((atMs - (period.resetMs - lengthMs)) / lengthMs) * 100);
  });
}

/**
 * `quota.used_percent` per chart bucket, one chart per login keyed by its `id`, with one line per
 * window, named by its length; a chart never mixes two logins, since each has its own limits. With
 * `quota.resets_at` over the same buckets, `resets` adds a mark at each time a window reset up to
 * `nowMs`, when the chart was read, and a dashed even pace for each window of known length that
 * spans at least `PACE_BUCKETS_MIN` buckets.
 */
export function loginCharts(
  used: MetricResponseOutput,
  resets: MetricResponseOutput | undefined,
  nowMs: number,
): Map<string, LoginChart> {
  const times = bucketedTimes(used);
  const startMs = times.times[0] ?? nowMs;
  const periodsBySeries = new Map(
    resets === undefined
      ? []
      : resets.series.map((series) => [
          seriesKey(resets, series, WINDOW_DIMENSIONS),
          periodsOf(resets, series, nowMs),
        ]),
  );
  const charts = new Map<string, LoginChart>();
  for (const series of used.series) {
    const login = loginOf(
      dimensionOf(used, series, "harness") ?? "",
      dimensionOf(used, series, "account"),
      dimensionOf(used, series, "email"),
    );
    const window = dimensionOf(used, series, "window") ?? "";
    const label = windowLabel(window);
    const minutes = windowMinutes(window);
    const periods = periodsBySeries.get(seriesKey(used, series, WINDOW_DIMENSIONS)) ?? [];
    const chart = charts.get(login.id) ?? {
      ...login,
      lines: { ...times, series: [] },
      resets: [],
    };
    const share: TimeSeriesLine = {
      id: window,
      name: label,
      values: series.points.map((point) => pointValue(used, point, "used_percent")),
    };
    // A period of fewer buckets would draw its pace as a zigzag, such as a 5-hour window's in
    // 4-hour buckets.
    const pace: TimeSeriesLine[] =
      minutes === null ||
      minutes * MINUTE_MS < PACE_BUCKETS_MIN * nominalSpanMs(times.bucket) ||
      periods.length === 0
        ? []
        : [
            {
              id: `${window} pace`,
              name: `${label} even pace`,
              values: evenPace(times, periods, minutes, nowMs),
              reference: { seriesId: window },
              // A bucket no known period covers has no pace, so the line breaks there rather than
              // bridging two periods.
              isBrokenAtGaps: true,
            },
          ];
    charts.set(login.id, {
      ...chart,
      lines: { ...chart.lines, series: [...chart.lines.series, share, ...pace] },
      resets: [
        ...chart.resets,
        ...periods
          .filter(({ endMs }) => endMs >= startMs && endMs <= nowMs)
          .map(({ endMs }) => ({ timeMs: endMs })),
      ],
    });
  }
  return charts;
}

/** A login the page draws: its windows judged as of now, or null when the route hint has none. */
export interface QuotaLogin extends Login {
  readonly windows: readonly WindowMeter[] | null;
}

/**
 * Every login the route hint's `meters` or the range's `charts` name, by harness then name; a
 * login only the charts name, which has no reading in the days the route hint reads, has no
 * windows.
 */
export function quotaLogins(
  meters: readonly LoginMeters[],
  charts: ReadonlyMap<string, LoginChart>,
): QuotaLogin[] {
  const metered = new Set(meters.map((login) => login.id));
  const chartOnly = [...charts.values()]
    .filter((chart) => !metered.has(chart.id))
    .map(({ id, harness, knownHarness, account, name }) => ({
      id,
      harness,
      knownHarness,
      account,
      name,
      windows: null,
    }));
  const logins: QuotaLogin[] = [...meters, ...chartOnly];
  logins.sort(byHarnessThenName);
  return logins;
}

/** How many earlier periods an expanded window shows by default. */
const PERIOD_HISTORY_LIMIT = 3;

/** Days to search for a window's three most recent completed periods. */
export function periodHistoryDays(window: string): number {
  const minutes = windowMinutes(window);
  if (minutes === null) return 30;
  if (minutes < 180) return 7;
  if (minutes <= 1_440) return 14;
  if (minutes <= 10_080) return 35;
  if (minutes <= 43_200) return 150;
  return 1_460;
}

/** One login's window identity for matching per-window metric series. */
export interface WindowTarget {
  readonly harness: string;
  readonly account: string | null;
  readonly window: string;
}

/** One completed period of a login's quota window. */
export interface EarlierPeriod {
  /** Nominal period start in epoch milliseconds; null when the window has no known length. */
  readonly startMs: number | null;
  /** The reset its readings named, in epoch milliseconds. */
  readonly resetMs: number;
  /** When the period ended, in epoch milliseconds (earlier than `resetMs` on an early reset). */
  readonly endMs: number;
  /** Whether the limit reset before its named reset. */
  readonly isEarlyReset: boolean;
  /** The last provider-reported used share in the period, 0 to 100. */
  readonly usedPercent: number;
}

/** The first observation and last reported share for a provider reset instant. */
export interface PeriodReading {
  readonly firstMs: number;
  readonly lastUsedMs: number;
  readonly resetMs: number;
  readonly usedPercent: number | null;
}

/** Merge reset jitter and end each period at its scheduled reset or the first earlier reset. */
export function earlierWindowPeriods(
  readings: readonly PeriodReading[],
  window: string,
  { currentResetMs, nowMs }: { currentResetMs: number | null; nowMs: number },
): EarlierPeriod[] {
  const minutes = windowMinutes(window);
  const periods: PeriodReading[] = [];
  for (const reading of readings.toSorted((a, b) => a.firstMs - b.firstMs)) {
    const last = periods.at(-1);
    if (last !== undefined && Math.abs(reading.resetMs - last.resetMs) <= PERIOD_SHIFT_MS) {
      // The same reset timestamp can recur after a slightly different one. First seen
      // order then differs from the order of the final readings.
      if (reading.usedPercent !== null && reading.lastUsedMs > last.lastUsedMs) {
        periods[periods.length - 1] = {
          ...last,
          lastUsedMs: reading.lastUsedMs,
          usedPercent: reading.usedPercent,
        };
      }
    } else {
      periods.push(reading);
    }
  }

  const completed: EarlierPeriod[] = [];
  for (const [index, { resetMs, usedPercent }] of periods.entries()) {
    if (usedPercent === null) continue;
    if (currentResetMs !== null && Math.abs(resetMs - currentResetMs) <= PERIOD_SHIFT_MS) continue;
    const endMs = Math.min(resetMs, periods[index + 1]?.firstMs ?? resetMs);
    if (endMs > nowMs) continue;
    const startMs = minutes === null ? null : resetMs - minutes * MINUTE_MS;
    completed.push({ startMs, resetMs, endMs, isEarlyReset: endMs < resetMs, usedPercent });
  }
  return completed.slice(-PERIOD_HISTORY_LIMIT).toReversed();
}

/** One model's estimated cost during a window's current period, per billing kind in dollars. */
interface WindowModelSpend {
  readonly model: string | null;
  readonly label: string;
  readonly amounts: BillingAmounts;
}

/** A login's model cost breakdown for its current window on the selected basis. */
export interface WindowModelBreakdown {
  /** Models with positive cost on the selected basis, largest first. */
  readonly models: readonly WindowModelSpend[];
  /** Whether any billing kind had positive cost for this account in the window. */
  readonly hasAnySpend: boolean;
}

/**
 * Splits `usage.cost_estimated` (grouped by `account`, `harness`, `model`, `billing_kind`) into
 * per-model amounts for `target` on `basis`. A missing account (`account === null`) is never
 * attributed, and series whose `account` is null or belongs to another login are ignored.
 */
export function windowModelBreakdown(
  response: MetricResponseOutput,
  target: Pick<WindowTarget, "harness" | "account">,
  basis: SpendBasis,
): WindowModelBreakdown {
  if (target.account === null) return { models: [], hasAnySpend: false };

  const byModel = new Map<string | null, Record<keyof BillingAmounts, number>>();
  let hasAnySpend = false;

  for (const series of response.series) {
    const account = dimensionOf(response, series, "account");
    const harness = dimensionOf(response, series, "harness");
    if (account === null || account !== target.account || harness !== target.harness) continue;

    const kind = dimensionOf(response, series, "billing_kind");
    if (kind === null || !isBillingKind(kind)) continue;

    const dollars = pointValue(response, series.points[0], "cost_estimated") ?? 0;
    if (dollars <= 0) continue;

    hasAnySpend = true;
    const model = dimensionOf(response, series, "model");
    const current = byModel.get(model) ?? { ...NO_BILLING_AMOUNTS };
    current[kind] += dollars;
    byModel.set(model, current);
  }

  const models: WindowModelSpend[] = [];
  for (const [model, amounts] of byModel) {
    if (presentBillingKinds(amounts).length === 0) continue;
    if (basisAmount(amounts, basis) <= 0) continue;
    models.push({ model, label: modelName(model), amounts });
  }
  models.sort(
    (a, b) =>
      basisAmount(b.amounts, basis) - basisAmount(a.amounts, basis) ||
      a.label.localeCompare(b.label) ||
      (a.model ?? "").localeCompare(b.model ?? ""),
  );
  return { models, hasAnySpend };
}

/** The two ends of a short window share a date only when they fall on the same day in the selected zone. */
export function formatPeriodSpan(
  period: EarlierPeriod,
  minutes: number | null,
  nowMs: number,
  clocks: QuotaClocks,
): string {
  const stamp = nowMs - period.endMs < 6 * DAY_MS ? clocks.weekdayClock : clocks.monthDayClock;
  if (period.startMs === null) return `Ended ${stamp.format(period.endMs)}`;
  const start = clocks.monthDay.format(period.startMs);
  const end = clocks.monthDay.format(period.endMs);
  if (minutes !== null && minutes >= 1_440) return `${start}–${end}`;
  return `${stamp.format(period.startMs)}–${(start === end ? clocks.clockOnly : stamp).format(period.endMs)}`;
}

/** Mark older starts by date once the weekday alone could be ambiguous. */
export function formatWindowStart(startMs: number, nowMs: number, clocks: QuotaClocks): string {
  return (nowMs - startMs < 6 * DAY_MS ? clocks.weekdayClock : clocks.monthDayClock).format(
    startMs,
  );
}

/** Only exhausted windows and those ahead of pace tint the row. */
export function quotaRowLevel(state: PaceState | null): "critical" | "warning" | undefined {
  if (state === "used up") return "critical";
  if (state === "ahead of pace") return "warning";
  return undefined;
}
