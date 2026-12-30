import { useSyncExternalStore } from "react";
import { z } from "zod";

// Each setting's values, written once; the types below, the stored-value schema and the settings
// page's options all read them.
/** The color themes: follow the system, or fix light or dark. */
export const THEMES = ["system", "light", "dark"] as const;
/** How a time chart joins its points. */
export const LINE_STYLES = ["smooth", "straight"] as const;
/** Which gridlines a chart draws: horizontal only, or both ways. */
export const GRIDLINES = ["horizontal", "both"] as const;
/** Where a chart names its series: a key line, a table, a list, or labels at the lines' ends. */
export const LEGENDS = ["key", "table", "list", "labels"] as const;

/** How a time chart draws (web/DESIGN.md "Charts"): a preset sets all five fields. */
export interface ChartStyle {
  readonly lines: (typeof LINE_STYLES)[number];
  readonly area: boolean;
  readonly points: boolean;
  readonly gridlines: (typeof GRIDLINES)[number];
  readonly legend: (typeof LEGENDS)[number];
}

/** The chart style presets, in the order the settings page offers them. */
export const CHART_STYLE_PRESET_NAMES = ["default", "labelled", "detailed"] as const;
type ChartStylePreset = (typeof CHART_STYLE_PRESET_NAMES)[number];

/** The chart style each preset sets. */
export const CHART_STYLE_PRESETS = {
  default: {
    lines: "smooth",
    area: false,
    points: false,
    gridlines: "horizontal",
    legend: "key",
  },
  labelled: {
    lines: "straight",
    area: false,
    points: false,
    gridlines: "horizontal",
    legend: "labels",
  },
  detailed: { lines: "straight", area: false, points: true, gridlines: "both", legend: "list" },
} as const satisfies Record<ChartStylePreset, ChartStyle>;

/** The reader's appearance settings, kept in this browser (Settings → Appearance). */
export interface Appearance {
  readonly theme: (typeof THEMES)[number];
  readonly chartStyle: ChartStyle;
  /**
   * Whether the shortcuts without Ctrl or ⌘ (`?`, `G` then a letter, `/`, `J`, `K` and a session's
   * keys) work; off, a stray key from speech input fires nothing (WCAG 2.1.4).
   */
  readonly hasSingleKeyShortcuts: boolean;
}

/** The localStorage key; `THEME_SCRIPT` reads it before first paint. */
export const APPEARANCE_KEY = "scry.appearance";

/**
 * The inline script `__root.tsx` runs in <head> before first paint: it sets `dark` on <html> as
 * `apply` would from the stored settings, falling back to the dark theme when storage is missing,
 * malformed or blocked.
 */
export const THEME_SCRIPT = `(() => {
  let stored = null;
  try { stored = JSON.parse(localStorage.getItem(${JSON.stringify(APPEARANCE_KEY)})); } catch {}
  const theme = stored?.theme, root = document.documentElement;
  root.classList.toggle("dark", theme !== "light" && (theme !== "system" || matchMedia("(prefers-color-scheme: dark)").matches));
})()`;

const DEFAULTS: Appearance = {
  theme: "dark",
  chartStyle: CHART_STYLE_PRESETS.default,
  hasSingleKeyShortcuts: true,
};

// Stored settings come from an older build or another tab: each field that fails its check falls
// back on its own.
const chartStyleSchema = z.object({
  lines: z.enum(LINE_STYLES).catch(DEFAULTS.chartStyle.lines),
  area: z.boolean().catch(DEFAULTS.chartStyle.area),
  points: z.boolean().catch(DEFAULTS.chartStyle.points),
  gridlines: z.enum(GRIDLINES).catch(DEFAULTS.chartStyle.gridlines),
  legend: z.enum(LEGENDS).catch(DEFAULTS.chartStyle.legend),
}) satisfies z.ZodType<ChartStyle>;

const appearanceSchema = z.object({
  theme: z.enum(THEMES).catch(DEFAULTS.theme),
  chartStyle: chartStyleSchema.catch(DEFAULTS.chartStyle),
  hasSingleKeyShortcuts: z.boolean().catch(DEFAULTS.hasSingleKeyShortcuts),
}) satisfies z.ZodType<Appearance>;

const listeners = new Set<() => void>();
let current = read();

/** The stored settings, each field checked; a missing, unreadable or stale field falls back. */
function read(): Appearance {
  let stored: unknown = {};
  try {
    stored = JSON.parse(globalThis.localStorage.getItem(APPEARANCE_KEY) ?? "{}");
  } catch {
    // Unreadable storage or JSON: the defaults hold.
  }
  // Anything but an object holds no settings, so every default holds.
  return appearanceSchema.safeParse(stored).data ?? DEFAULTS;
}

/**
 * Sets `dark` on <html>, as the theme script does before first paint, at once:
 * a theme switch is a state change, so no hover fade replays it on every control (web/DESIGN.md
 * "Motion").
 */
function apply({ theme }: Appearance): void {
  const dark =
    theme === "dark" ||
    (theme === "system" && globalThis.matchMedia("(prefers-color-scheme: dark)").matches);
  const freeze = document.head.appendChild(document.createElement("style"));
  freeze.textContent = "*,*::before,*::after{transition:none!important}";
  document.documentElement.classList.toggle("dark", dark);
  // Reading a style flushes the swap while transitions are off; they return on the next task.
  getComputedStyle(document.documentElement).getPropertyValue("color");
  setTimeout(() => freeze.remove(), 0);
}

/** Makes `next` the current settings: applies it to the page and re-renders every reader. */
function adopt(next: Appearance): void {
  current = next;
  apply(current);
  for (const listener of listeners) listener();
}

/** Saves a change, applies it to the page and re-renders every reader. */
export function setAppearance(change: Partial<Appearance>): void {
  const next = { ...current, ...change };
  try {
    globalThis.localStorage.setItem(APPEARANCE_KEY, JSON.stringify(next));
  } catch {
    // Blocked or full storage: the change still holds until the page reloads.
  }
  adopt(next);
}

/** Switches to the opposite of the theme on screen, light or dark. */
export function switchTheme(): void {
  setAppearance({ theme: document.documentElement.classList.contains("dark") ? "light" : "dark" });
}

/**
 * Takes up the settings another tab saves, so this tab neither shows nor later saves stale ones;
 * returns the function that stops following them, so it can be an Effect.
 */
export function followOtherTabs(): () => void {
  const handleStorage = (event: StorageEvent) => {
    if (event.key === APPEARANCE_KEY) adopt(read());
  };
  globalThis.addEventListener("storage", handleStorage);
  return () => globalThis.removeEventListener("storage", handleStorage);
}

/**
 * Re-applies the theme when the system's changes while the setting is `system`; returns the
 * function that stops following it, so it can be an Effect.
 */
export function followSystemTheme(): () => void {
  const query = globalThis.matchMedia("(prefers-color-scheme: dark)");
  const handleChange = () => {
    if (current.theme === "system") apply(current);
  };
  query.addEventListener("change", handleChange);
  return () => query.removeEventListener("change", handleChange);
}

/** The preset whose every field `style` matches, or `custom` when it matches none. */
export function chartStylePreset(style: ChartStyle): ChartStylePreset | "custom" {
  const fields = chartStyleSchema.keyof().options;
  const match = CHART_STYLE_PRESET_NAMES.find((name) =>
    fields.every((field) => CHART_STYLE_PRESETS[name][field] === style[field]),
  );
  return match ?? "custom";
}

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** The current appearance settings, for a listener outside React; components use `useAppearance`. */
export function currentAppearance(): Appearance {
  return current;
}

/** The current appearance settings, re-rendering on every change. */
export function useAppearance(): Appearance {
  return useSyncExternalStore(
    subscribe,
    () => current,
    () => DEFAULTS,
  );
}
