/**
 * The sequential magnitude scale every map draws with (web/DESIGN.md "Colour"): seven cobalt
 * steps, low to high, each with the ink that reads on it in both themes.
 */
const STEPS = [
  "bg-map-1 text-map-ink-dark dark:text-map-ink-light",
  "bg-map-2 text-map-ink-dark dark:text-map-ink-light",
  "bg-map-3 text-map-ink-dark dark:text-map-ink-light",
  "bg-map-4 text-map-ink-dark dark:text-map-ink-light",
  "bg-map-5 text-map-ink-light dark:text-map-ink-light",
  "bg-map-6 text-map-ink-light dark:text-map-ink-dark",
  "bg-map-7 text-map-ink-light dark:text-map-ink-dark",
] as const;

/**
 * The step of `value` against `max`, on a square-root curve so small regions stay apart from the
 * ground while the largest take the brightest steps. Zero and below take the first step.
 */
function magnitudeStep(value: number, max: number): number {
  if (max <= 0 || value <= 0) return 0;
  return Math.min(STEPS.length - 1, Math.floor(Math.sqrt(value / max) * STEPS.length));
}

/** The background and ink classes of `value` against `max`. */
export function magnitudeClasses(value: number, max: number): string {
  return STEPS[magnitudeStep(value, max)] ?? STEPS[0];
}
