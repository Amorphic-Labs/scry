/**
 * The windows a name gives the length of, as Codex's labels and Claude Code's keys name them.
 * It mirrors the naming in Rust, so edit them together: scry-schema's
 * `QuotaWindow::NOMINAL_MINUTES` declares these names and lengths, and `QuotaWindow::from_minutes`
 * the `minutes_` rule. The page can't take the lengths from the server: it labels the windows the
 * metrics' `window` dimension and the route hint name, which carry no length.
 */
const NAMED_MINUTES = [
  ["five_hour", 300],
  ["one_day", 1_440],
  ["seven_day", 10_080],
  ["thirty_day", 43_200],
  ["one_year", 525_600],
] as const;

const MINUTES_PREFIX = "minutes_";

/**
 * How many minutes the window `name` covers: a named length, its prefix (Claude Code's
 * `seven_day_opus` is a seven-day window), or `minutes_4320`'s exact length; null when the name
 * gives none, as for a window the server added (`added_window`) or a slot (`primary`).
 */
export function windowMinutes(name: string): number | null {
  const named = NAMED_MINUTES.find(([prefix]) => name === prefix || name.startsWith(`${prefix}_`));
  if (named !== undefined) return named[1];
  if (!name.startsWith(MINUTES_PREFIX)) return null;
  const digits = name.slice(MINUTES_PREFIX.length);
  return /^\d+$/.test(digits) ? Number(digits) : null;
}

/** A length in minutes as a window's label names it: `5-hour`, `7-day`, `90-minute`. */
function lengthLabel(minutes: number): string {
  if (minutes > 0 && minutes % 1_440 === 0) return `${minutes / 1_440}-day`;
  if (minutes > 0 && minutes % 60 === 0) return `${minutes / 60}-hour`;
  return `${minutes}-minute`;
}

/**
 * The window `name` as a person reads it: by its length when the name gives one, with what it
 * narrows to after (`7-day Opus`), else by its name with spaces (`added window`).
 */
export function windowLabel(name: string): string {
  const minutes = windowMinutes(name);
  if (minutes === null) return name.replaceAll("_", " ");
  const named = NAMED_MINUTES.find(([prefix]) => name.startsWith(`${prefix}_`));
  const narrowed = named === undefined ? "" : name.slice(named[0].length + 1).replaceAll("_", " ");
  const suffix = narrowed === "" ? "" : ` ${narrowed.charAt(0).toUpperCase()}${narrowed.slice(1)}`;
  return `${lengthLabel(minutes)}${suffix}`;
}
