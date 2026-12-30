import type { Page } from "@playwright/test";
import { expect, test } from "@playwright/test";
import { load } from "./pages";
import { PATHS_VARIABLE, parseParameterPaths } from "./route-paths";

// A session's Cost by turn grows past a chart's least height where it sits beside Most expensive
// calls, and keeps that least height where the two stack.

/** Widths where Cost by turn stacks above Most expensive calls: a phone, a laptop and a desktop. */
const STACKED_WIDTHS = [390, 1280, 1440] as const;

/** A width where Cost by turn sits beside Most expensive calls, which is taller than its least. */
const SIDE_BY_SIDE_WIDTH = 1920;

/** The least height of a `fill` chart's plot (`ChartSize`), in px. */
const FILL_MIN_HEIGHT_PX = 220;

/**
 * Loads a session's Cost tab at the given width and returns the height in px of Cost by turn's
 * plot.
 */
async function loadCostByTurnHeight(page: Page, width: number): Promise<number | undefined> {
  const path = parseParameterPaths(process.env[PATHS_VARIABLE])["typical"]?.[
    "/sessions/$sessionId/"
  ];
  if (path === undefined) throw new Error("no link the warm-up followed reaches a session");
  await page.setViewportSize({ width, height: 900 });
  await load(page, `${path}?tab=cost`, "typical");
  return (await page.getByRole("figure", { name: /by turn$/u }).boundingBox())?.height;
}

for (const width of STACKED_WIDTHS) {
  test(`a session's Cost by turn keeps its least height at ${String(width)} px`, async ({
    page,
  }) => {
    const height = await loadCostByTurnHeight(page, width);
    expect(height, "the plot's height in px").toBeGreaterThanOrEqual(FILL_MIN_HEIGHT_PX);
  });
}

test(`a session's Cost by turn grows past its least height beside its neighbour at ${String(SIDE_BY_SIDE_WIDTH)} px`, async ({
  page,
}) => {
  const height = await loadCostByTurnHeight(page, SIDE_BY_SIDE_WIDTH);
  expect(height, "the plot's height in px").toBeGreaterThan(FILL_MIN_HEIGHT_PX);
});

test.describe("touch inspection", () => {
  test.use({ hasTouch: true });

  test("scrolling dismisses the selected turn even without a shared time cursor", async ({
    page,
  }) => {
    await loadCostByTurnHeight(page, 390);
    const plot = page.getByRole("figure", { name: /by turn$/u });
    await plot.evaluate((node) => node.scrollIntoView({ block: "center" }));
    // The column shade is painted on the canvas independently of the card.
    const pixels = () => plot.evaluate((node) => node.querySelector("canvas")?.toDataURL());
    const resting = await pixels();
    expect(resting).toBeDefined();
    await plot.tap();
    const card = page.locator("body > .bg-popover").filter({ visible: true });
    await expect(card).toContainText("Turn");
    await expect.poll(async () => (await pixels()) !== resting).toBe(true);
    await page.evaluate(() => window.scrollBy(0, -80));
    await expect(card).toHaveCount(0);
    await expect.poll(async () => (await pixels()) === resting).toBe(true);
  });
});
