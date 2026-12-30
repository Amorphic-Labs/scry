import { ListSessionsParams } from "@scry/api/model";

/**
 * The harness ids the sessions API accepts, in picker order. Deriving them from
 * the generated enum makes a missing display name a type error.
 *
 * @public for feature pages that show every harness, such as a chart split by harness.
 */
export const HARNESSES = ListSessionsParams.shape.harness.unwrap().element.options;

/** A harness scry reads, by the id the API uses. */
export type Harness = (typeof HARNESSES)[number];

/** Each harness's name as the UI shows it, such as a badge's text or a chart series' name. */
export const HARNESS_NAMES = {
  "claude-code": "Claude Code",
  codex: "Codex",
  antigravity: "Antigravity",
  "grok-build": "Grok Build",
} as const satisfies Record<Harness, string>;

/** Whether `id`, such as the `harness` string an API response carries, names a harness scry reads. */
export function isHarness(id: string): id is Harness {
  return HARNESSES.some((harness) => harness === id);
}

/** A harness's name, such as "Codex", or its id when scry doesn't know it. */
export function harnessName(harness: string): string {
  return isHarness(harness) ? HARNESS_NAMES[harness] : harness;
}

/**
 * A harness's name as a chart's series or a table's text names it: `harnessName`, or "Unknown
 * harness" for none.
 */
export function harnessLabel(harness: string | null): string {
  return harness === null ? "Unknown harness" : harnessName(harness);
}
