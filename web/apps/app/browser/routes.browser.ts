import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";
import type { MockDataset } from "../dev-data/datasets.ts";
import { accessibilityFaults } from "./accessibility";
import { DATASETS, PARAMETER_ROUTES, STATIC_ROUTES, checkTheme, load, setTheme } from "./pages";
import { PATHS_VARIABLE, parseParameterPaths } from "./route-paths";

// Every route on the typical and rough synthetic data sets, at a phone's width, a laptop's and a
// desktop's: no sideways scroll, no control cut off by a clipping box, no accessibility fault, no
// console error and no failed mock read. Each check waits on the page's own readiness (no read in
// flight, no loading marker), never on a fixed delay.

/** A phone, the laptop width the Backtest header overflowed at, and a desktop. */
const WIDTHS = [390, 1280, 1440] as const;

test.beforeEach(async ({ page }, { project }) => {
  await setTheme(page, project.name);
});

/**
 * The visible controls that stick out of the nearest box that clips them sideways, as the
 * Backtest header's button did, which scroll width alone misses: each as its text and how far.
 */
async function clippedControls(page: Page): Promise<string[]> {
  return page.evaluate(() => {
    const controls = document.querySelectorAll<HTMLElement>(
      "button, a[href], input, select, textarea, [role=button], [role=tab]",
    );
    return [...controls].flatMap((control) => {
      const box = control.getBoundingClientRect();
      if (box.width <= 1 || box.height <= 1 || control.closest(".sr-only") !== null) return [];
      let parent = control.parentElement;
      while (parent !== null) {
        const overflow = getComputedStyle(parent).overflowX;
        // A box that scrolls lets its content past its edge on purpose.
        if (overflow === "auto" || overflow === "scroll") return [];
        if (overflow === "hidden" || overflow === "clip") break;
        parent = parent.parentElement;
      }
      if (parent === null) return [];
      const edge = parent.getBoundingClientRect();
      const past = Math.max(edge.left - box.left, box.right - edge.right);
      const name = (control.getAttribute("aria-label") ?? control.textContent).trim().slice(0, 60);
      return past > 1
        ? [`${control.tagName.toLowerCase()} "${name}" ${String(Math.round(past))}px`]
        : [];
    });
  });
}

/** Checks the page `path` on `dataset` at `width`. */
async function checkPage(
  page: Page,
  path: string,
  dataset: MockDataset,
  width: number,
): Promise<void> {
  await page.setViewportSize({ width, height: 900 });
  const faults = await load(page, path, dataset);
  await checkTheme(page, test.info().project.name);
  const overflow = await page.evaluate(
    () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
  );
  expect.soft(overflow, "sideways scroll in px").toBeLessThanOrEqual(0);
  expect.soft(await clippedControls(page), "controls past a clipping edge").toEqual([]);
  expect.soft(await accessibilityFaults(page, path, dataset), "accessibility faults").toEqual([]);
  expect.soft(faults.consoleErrors, "console errors").toEqual([]);
  expect.soft(faults.failedReads, "failed mock reads").toEqual([]);
}

for (const dataset of DATASETS) {
  test.describe(`the ${dataset} data set`, () => {
    for (const route of STATIC_ROUTES) {
      for (const width of WIDTHS) {
        test(`${route} at ${String(width)} px`, async ({ page }) => {
          await checkPage(page, route, dataset, width);
        });
      }
    }

    for (const route of PARAMETER_ROUTES) {
      for (const width of WIDTHS) {
        test(`${route} at ${String(width)} px`, async ({ page }) => {
          const path = parseParameterPaths(process.env[PATHS_VARIABLE])[dataset]?.[route];
          expect(path, `no link the warm-up followed reaches ${route}`).toBeDefined();
          if (path !== undefined) await checkPage(page, path, dataset, width);
        });
      }
    }
  });
}
