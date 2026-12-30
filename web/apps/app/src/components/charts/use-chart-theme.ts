import { useSyncExternalStore } from "react";
import { readChartTheme } from "./palette";
import type { ChartTheme } from "./palette";

// The theme script and setAppearance switch the theme and Raised/Matte through these attributes
// on <html>, so watching them catches every change, whoever makes it.
const THEME_ATTRIBUTES = ["class"];

let cachedKey: string | null = null;
let cachedTheme: ChartTheme | null = null;

function themeSnapshot(): ChartTheme {
  const root = document.documentElement;
  const key = THEME_ATTRIBUTES.map((name) => root.getAttribute(name) ?? "").join("|");
  if (cachedTheme === null || key !== cachedKey) {
    cachedKey = key;
    cachedTheme = readChartTheme(root);
  }
  return cachedTheme;
}

function subscribe(onChange: () => void): () => void {
  const observer = new MutationObserver(onChange);
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: THEME_ATTRIBUTES,
  });
  return () => {
    observer.disconnect();
  };
}

/** The chart tokens for the current theme and panel setting, re-rendering when either changes. */
export function useChartTheme(): ChartTheme {
  return useSyncExternalStore(subscribe, themeSnapshot);
}
