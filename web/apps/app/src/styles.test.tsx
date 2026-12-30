import { cleanup, render } from "@testing-library/react";
import { readFileSync } from "node:fs";
import { afterEach, expect, test } from "vite-plus/test";
import { magnitudeClasses } from "./components/map/map-scale";
import { Checkbox } from "./components/ui/checkbox";

afterEach(cleanup);

type Theme = "light" | "dark";
const THEMES: readonly Theme[] = ["light", "dark"];

/** The token values of one theme: the `:root` blocks, with the `.dark` block over them. */
function tokens(theme: Theme): Map<string, string> {
  const css = readFileSync(`${import.meta.dirname}/styles.css`, "utf8");
  const values = new Map<string, string>();
  for (const [, selector, body] of css.matchAll(/^(:root|\.dark) \{\n([\s\S]*?)^\}/gm)) {
    if (selector === ".dark" && theme === "light") continue;
    for (const [, name, value] of body?.matchAll(/^\s*(--[\w-]+): ([^;]+);/gm) ?? []) {
      if (name !== undefined && value !== undefined) values.set(name, value.trim());
    }
  }
  return values;
}

function color(theme: Theme, name: string): string {
  const set = tokens(theme);
  let value = set.get(`--${name}`);
  while (value?.startsWith("var(") === true) {
    value = set.get(value.slice(4, -1));
  }
  if (value === undefined || !/^#[0-9a-f]{6}$/.test(value)) {
    throw new Error(`--${name} is not a hex token in ${theme}: ${value}`);
  }
  return value;
}

function luminance(hex: string): number {
  const [r = 0, g = 0, b = 0] = [1, 3, 5].map((at) => {
    const channel = Number.parseInt(hex.slice(at, at + 2), 16) / 255;
    return channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
  });
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

/** The WCAG contrast ratio of two colours. */
function contrast(a: string, b: string): number {
  const [x, y] = [luminance(a), luminance(b)];
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}

const ratio = (theme: Theme, fg: string, bg: string) =>
  contrast(color(theme, fg), color(theme, bg));

test("every map step's ink reads at 4.5:1 on it in both themes", () => {
  for (const theme of THEMES) {
    for (let step = 0; step < 7; step++) {
      const classes = magnitudeClasses(((step + 0.5) / 7) ** 2, 1);
      const ink = (theme === "dark" ? /dark:text-(map-ink-\w+)/ : /(?<!:)text-(map-ink-\w+)/).exec(
        classes,
      )?.[1];
      expect(ink, `${theme} step ${step + 1}`).toBeDefined();
      expect(
        ratio(theme, ink ?? "", `map-${step + 1}`),
        `${theme} step ${step + 1}`,
      ).toBeGreaterThanOrEqual(4.5);
    }
  }
});

test("muted text on the prompt band reads at 4.5:1 in both themes", () => {
  for (const theme of THEMES) {
    expect(ratio(theme, "muted-foreground", "prompt-band"), theme).toBeGreaterThanOrEqual(4.5);
  }
});

test("dark surfaces stay neutral and the quietest labels stay readable on them", () => {
  const surfaces = ["card", "muted", "accent", "active", "row-selected", "popover", "pop-hover"];
  for (const surface of surfaces) {
    const rgb = color("dark", surface).slice(1);
    expect(rgb, surface).toBe(rgb.slice(0, 2).repeat(3));
    expect(ratio("dark", "fg-3", surface), surface).toBeGreaterThanOrEqual(4.5);
  }
});

test("an unchecked checkbox's border reaches 3:1 on the card and the sidebar", () => {
  const { container } = render(<Checkbox aria-label="Claude Code" />);
  expect(container.querySelector("input")?.className).toContain("border-line-3");
  for (const theme of THEMES) {
    for (const ground of ["card", "rail"]) {
      expect(ratio(theme, "line-3", ground), `${theme} ${ground}`).toBeGreaterThanOrEqual(3);
    }
  }
});

test("the trace, billing and waiting marks reach 3:1 on the card in both themes", () => {
  for (const theme of THEMES) {
    for (const mark of ["span-turn", "bill-unknown", "line-3"]) {
      expect(ratio(theme, mark, "card"), `${theme} ${mark}`).toBeGreaterThanOrEqual(3);
    }
  }
});

test("the money split's series tokens reach 3:1 on the card in both themes", () => {
  for (const theme of THEMES) {
    for (const series of ["series-1", "series-2", "series-3", "series-4"]) {
      expect(ratio(theme, series, "card"), `${theme} ${series}`).toBeGreaterThanOrEqual(3);
    }
  }
});

test("the money splits' neutral parts reach 3:1 on the card in both themes", () => {
  for (const theme of THEMES) {
    for (const part of ["neutral-1", "neutral-2", "neutral-3", "neutral-4"]) {
      expect(ratio(theme, part, "card"), `${theme} ${part}`).toBeGreaterThanOrEqual(3);
    }
  }
});
