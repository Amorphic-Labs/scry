import { act, renderHook } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { APPEARANCE_KEY, CHART_STYLE_PRESETS, THEME_SCRIPT, chartStylePreset } from "./appearance";

afterEach(() => {
  localStorage.clear();
  document.documentElement.className = "";
});

/** The settings a fresh page load reads from `stored`, through a new copy of the module. */
async function loadedFrom(stored: string) {
  localStorage.setItem(APPEARANCE_KEY, stored);
  vi.resetModules();
  const appearance = await import("./appearance");
  return { appearance, settings: renderHook(() => appearance.useAppearance()).result.current };
}

test("malformed storage falls back to every default", async () => {
  const { settings } = await loadedFrom("{not json");

  expect(settings).toEqual({
    theme: "dark",
    chartStyle: {
      lines: "smooth",
      area: false,
      points: false,
      gridlines: "horizontal",
      legend: "key",
    },
    hasSingleKeyShortcuts: true,
  });
});

test("each stored field that is missing or invalid falls back on its own", async () => {
  const { settings } = await loadedFrom(
    JSON.stringify({
      theme: "dark",
      chartStyle: { lines: "straight", area: 1 },
      hasSingleKeyShortcuts: "no",
    }),
  );

  expect(settings).toEqual({
    theme: "dark",
    chartStyle: {
      lines: "straight",
      area: false,
      points: false,
      gridlines: "horizontal",
      legend: "key",
    },
    hasSingleKeyShortcuts: true,
  });
});

test("setAppearance applies the theme to <html> and keeps it", async () => {
  const { appearance } = await loadedFrom("{}");

  appearance.setAppearance({ theme: "dark" });

  expect(document.documentElement.classList.contains("dark")).toBe(true);
  expect(JSON.parse(localStorage.getItem(APPEARANCE_KEY) ?? "null")).toMatchObject({
    theme: "dark",
  });

  appearance.setAppearance({ theme: "light" });

  expect(document.documentElement.classList.contains("dark")).toBe(false);
});

test("a theme switch turns transitions off until the swap has applied", async () => {
  const { appearance } = await loadedFrom("{}");
  vi.useFakeTimers({ toFake: ["setTimeout"] });
  const freezes = () =>
    [...document.head.querySelectorAll("style")].filter((style) =>
      style.textContent.includes("transition:none"),
    );

  // Earlier tests' switches lift theirs on real timers, so count this switch's own.
  const earlier = freezes().length;

  appearance.setAppearance({ theme: "dark" });
  expect(freezes()).toHaveLength(earlier + 1);
  vi.runAllTimers();
  expect(freezes()).toHaveLength(earlier);
  vi.useRealTimers();
});

test("a chart style matching no preset is custom", () => {
  expect(chartStylePreset(CHART_STYLE_PRESETS.detailed)).toBe("detailed");
  expect(chartStylePreset({ ...CHART_STYLE_PRESETS.detailed, points: false })).toBe("custom");
});

test("a setting another tab saves reaches this tab, so this tab's next save keeps it", async () => {
  const { appearance } = await loadedFrom("{}");
  const stopFollowing = appearance.followOtherTabs();
  const reader = renderHook(() => appearance.useAppearance());

  localStorage.setItem(APPEARANCE_KEY, JSON.stringify({ theme: "dark" }));
  act(() => {
    globalThis.dispatchEvent(new StorageEvent("storage", { key: APPEARANCE_KEY }));
  });
  expect(reader.result.current.theme).toBe("dark");
  expect(document.documentElement.classList.contains("dark")).toBe(true);

  appearance.setAppearance({ chartStyle: CHART_STYLE_PRESETS.detailed });
  expect(JSON.parse(localStorage.getItem(APPEARANCE_KEY) ?? "null")).toMatchObject({
    theme: "dark",
    chartStyle: CHART_STYLE_PRESETS.detailed,
  });
  stopFollowing();
});

test.each([
  { stored: JSON.stringify({ theme: "dark" }), systemDark: false, dark: true },
  { stored: "{not json", systemDark: true, dark: true },
  { stored: null, systemDark: false, dark: true },
  { stored: JSON.stringify({ theme: "light" }), systemDark: true, dark: false },
  { stored: JSON.stringify({ theme: "system" }), systemDark: true, dark: true },
  { stored: JSON.stringify({ theme: "system" }), systemDark: false, dark: false },
])(
  "the theme script sets <html> before first paint from $stored",
  ({ stored, systemDark, dark }) => {
    if (stored !== null) localStorage.setItem(APPEARANCE_KEY, stored);
    vi.stubGlobal("matchMedia", () => ({ matches: systemDark }));

    // Runs the script as the page's <head> does; happy-dom doesn't run inline scripts itself.
    // oxlint-disable-next-line no-new-func, typescript/no-implied-eval -- the script is the module's own constant
    Reflect.apply(new Function(THEME_SCRIPT), undefined, []);

    expect(document.documentElement.classList.contains("dark")).toBe(dark);
    vi.unstubAllGlobals();
  },
);
