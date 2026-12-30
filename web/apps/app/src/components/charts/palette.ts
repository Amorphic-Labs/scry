import { isHarness } from "#/lib/harness";
import type { Harness } from "#/lib/harness";

/**
 * How a chart picks its series colors (web/DESIGN.md "Colour in charts and tables"): `harness`
 * series have the API's harness ids, `model` series have model ids, and `neutral` series take grey
 * steps in the order given. `accent` uses the accent hue for aggregate percentiles.
 */
export type ColorBy = "harness" | "model" | "neutral" | "accent";

/** The token values a canvas chart paints with, read from the page's CSS variables. */
export interface ChartTheme {
  readonly isDark: boolean;
  readonly card: string;
  readonly popover: string;
  readonly hover: string;
  readonly line: string;
  readonly lineStrong: string;
  /** The one line at 3:1, for marks rather than chrome. */
  readonly line3: string;
  readonly grid: string;
  readonly axis: string;
  readonly foreground: string;
  readonly fg1: string;
  readonly mutedForeground: string;
  readonly fg3: string;
  readonly accent: string;
  readonly critical: string;
  readonly warning: string;
  readonly criticalTint: string;
  readonly warningTint: string;
  readonly harnesses: Readonly<Record<Harness, string>>;
  /** Model shades by family: opus, sonnet, haiku, codex and other OpenAI models. */
  readonly modelShades: readonly string[];
  /** Grey steps for neutral series, strongest first, each at 3:1 or more on a panel. */
  readonly neutralSteps: readonly string[];
  readonly fontSans: string;
  readonly fontMono: string;
}

/** Harness colors as CSS variables for reports or resolved values for a canvas chart. */
export function harnessColors(token: (name: string) => string): ChartTheme["harnesses"] {
  return {
    "claude-code": token("--claude"),
    codex: token("--codex"),
    antigravity: token("--creator-google"),
    "grok-build": token("--creator-xai"),
  };
}

/** Reads the chart tokens off `root`, so a theme or Raised/Matte change takes a fresh read. */
export function readChartTheme(root: HTMLElement): ChartTheme {
  const styles = getComputedStyle(root);
  const token = (name: string): string => styles.getPropertyValue(name).trim();
  return {
    isDark: root.classList.contains("dark"),
    card: token("--card"),
    popover: token("--popover"),
    hover: token("--accent"),
    line: token("--line"),
    lineStrong: token("--input"),
    line3: token("--line-3"),
    grid: token("--grid"),
    axis: token("--axis"),
    foreground: token("--foreground"),
    fg1: token("--fg-1"),
    mutedForeground: token("--muted-foreground"),
    fg3: token("--fg-3"),
    accent: token("--primary"),
    critical: token("--critical"),
    warning: token("--warning"),
    criticalTint: token("--critical-tint"),
    warningTint: token("--warning-tint"),
    harnesses: harnessColors(token),
    modelShades: [...MODEL_SHADES.map(([, name]) => token(name)), token("--model-other")],
    neutralSteps: NEUTRAL_TOKENS.map(token),
    fontSans: token("--font-sans"),
    fontMono: token("--font-mono"),
  };
}

/** Model ids contain no NUL, so even a model named "other" stays separate from this subtotal. */
export const OTHER_MODELS_ID = "\u0000other";

/** Makers with both a colour ramp and a built-in logo. */
export type ModelCreator = "Anthropic" | "OpenAI";

// Model colours by creator (web/DESIGN.md "Colour"): Artificial Analysis's creator colours, read
// 2026-11-15, each creator's models in steps of its hue; a creator whose colour sits next to cobalt
// (DeepSeek, Kimi, Z AI, Meta) takes a lighter tint of its own hue, so it never reads as the accent.
// Each row pairs a creator's model ids with its token; an unknown creator draws neutral grey.
const MODEL_SHADES: ReadonlyArray<
  readonly [pattern: RegExp, token: string, creator?: ModelCreator]
> = [
  [/opus/u, "--model-opus", "Anthropic"],
  [/sonnet/u, "--model-sonnet", "Anthropic"],
  [/haiku|claude/u, "--model-haiku", "Anthropic"],
  [/codex/u, "--model-codex", "OpenAI"],
  [/(?:^|\/)gpt|(?:^|\/)o\d/u, "--model-gpt", "OpenAI"],
  [/openai|davinci|whisper/u, "--model-openai-3", "OpenAI"],
  [/gemini|gemma|palm/u, "--creator-google"],
  [/llama|muse|meta/u, "--creator-meta"],
  [/deepseek/u, "--creator-deepseek"],
  [/qwen|alibaba/u, "--creator-alibaba"],
  [/mistral|mixtral|codestral|magistral|devstral/u, "--creator-mistral"],
  [/grok|xai/u, "--creator-xai"],
  [/kimi|moonshot/u, "--creator-kimi"],
  [/glm|zai|z-ai|zhipu/u, "--creator-zai"],
  [/minimax|abab/u, "--creator-minimax"],
  [/nemotron|nvidia/u, "--creator-nvidia"],
];

const NEUTRAL_TOKENS = ["--neutral-1", "--neutral-2", "--neutral-3", "--neutral-4"];

function modelShadeIndex(model: string): number | null {
  if (model === OTHER_MODELS_ID) return MODEL_SHADES.length;
  const id = model.toLowerCase();
  const index = MODEL_SHADES.findIndex(([pattern]) => pattern.test(id));
  return index === -1 ? null : index;
}

/** The maker of a model whose chart key can use a built-in logo. */
export function modelCreator(model: string): ModelCreator | undefined {
  const shade = modelShadeIndex(model);
  return shade === null ? undefined : MODEL_SHADES[shade]?.[2];
}

/**
 * Keep each model family's usual shade for its leading version. A second version takes an
 * unclaimed shade from the same creator. In a ranked breakdown OpenAI's silver steps run
 * strongest first, so a smaller GPT version never draws brighter than its larger neighbour.
 */
export function modelLineColors(
  ids: readonly string[],
  theme: ChartTheme,
  order: "ranked" | "named",
): string[] {
  const shades = ids.map(modelShadeIndex);
  const reserved = new Set(shades);
  const assigned = new Map<string, number>();
  const used = new Set<number>();
  const colors: string[] = [];
  for (const [i, id] of ids.entries()) {
    const preferred = assigned.get(id) ?? shades[i];
    if (preferred === null || preferred === undefined) {
      colors.push(theme.fg3);
      continue;
    }
    let shade = preferred;
    const creator = MODEL_SHADES[preferred]?.[2];
    const byRank = order === "ranked" && creator === "OpenAI";
    if (creator !== undefined && (byRank || used.has(preferred)) && !assigned.has(id)) {
      const spare = MODEL_SHADES.findIndex(
        (row, index) => row[2] === creator && (byRank || !reserved.has(index)) && !used.has(index),
      );
      if (spare !== -1) shade = spare;
    }
    assigned.set(id, shade);
    used.add(shade);
    colors.push(theme.modelShades[shade] ?? theme.fg3);
  }
  return colors;
}

/**
 * Whether `id` names a harness or a model with a color of its own; `seriesColor` draws any other
 * in `fg-3`.
 */
export function hasSeriesColor(colorBy: "harness" | "model", id: string): boolean {
  return colorBy === "harness" ? isHarness(id) : modelShadeIndex(id) !== null;
}

/** The color of the series `id` at `index` in its chart, by the chart's color job. */
export function seriesColor(
  colorBy: ColorBy,
  id: string,
  index: number,
  theme: ChartTheme,
): string {
  switch (colorBy) {
    case "accent":
      return theme.accent;
    case "harness":
      return isHarness(id) ? theme.harnesses[id] : theme.fg3;
    case "model": {
      const shade = modelShadeIndex(id);
      return (shade === null ? undefined : theme.modelShades[shade]) ?? theme.fg3;
    }
    case "neutral": {
      const steps = theme.neutralSteps;
      // shortcut: a fifth neutral series repeats the faintest step; fold extras into "Other" before charting them.
      return steps[Math.min(index, steps.length - 1)] ?? theme.fg1;
    }
    default: {
      const unknown: never = colorBy;
      throw new Error(`cannot color series by ${String(unknown)}`);
    }
  }
}

/** `#rrggbb` with an alpha channel; the tokens in styles.css are all six-digit hex. */
export function withAlpha(hex: string, alpha: number): string {
  return `${hex}${Math.round(alpha * 255)
    .toString(16)
    .padStart(2, "0")}`;
}
