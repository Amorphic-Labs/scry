// A query's moments read to the second, in the reader's locale.
const QUERY_TIME = {
  year: "numeric",
  month: "numeric",
  day: "numeric",
  hour: "numeric",
  minute: "numeric",
  second: "numeric",
} as const satisfies Intl.DateTimeFormatOptions;

// Built once per zone: the reader's under `undefined`, and each zone a result was read in.
const queryTimeByZone = new Map<string | undefined, Intl.DateTimeFormat>();

/** A moment of a query to the second, such as when it ran, in `timeZone` or else the reader's. */
export function formatQueryTime(timeMs: number, timeZone?: string): string {
  const cached = queryTimeByZone.get(timeZone);
  if (cached !== undefined) return cached.format(timeMs);
  const format = new Intl.DateTimeFormat(undefined, {
    ...QUERY_TIME,
    ...(timeZone === undefined ? {} : { timeZone }),
  });
  queryTimeByZone.set(timeZone, format);
  return format.format(timeMs);
}
