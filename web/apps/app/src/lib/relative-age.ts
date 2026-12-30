const AGE_UNITS = [
  ["day", 86_400_000],
  ["hour", 3_600_000],
  ["minute", 60_000],
] as const satisfies ReadonlyArray<readonly [Intl.RelativeTimeFormatUnit, number]>;

const relativeTimeFormat = new Intl.RelativeTimeFormat(undefined, { numeric: "auto" });

/**
 * How long ago, from elapsed milliseconds, such as "5 minutes ago"; a newest row stamped ahead of
 * this clock reads as now.
 */
export function relativeAge(ms: number): string {
  const [unit, unitMs] = AGE_UNITS.find((row) => ms >= row[1]) ?? (["second", 1000] as const);
  return relativeTimeFormat.format(-Math.floor(Math.max(0, ms) / unitMs), unit);
}
