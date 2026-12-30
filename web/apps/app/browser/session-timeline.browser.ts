import { expect, test } from "@playwright/test";
import { load } from "./pages";
import { PATHS_VARIABLE, parseParameterPaths } from "./route-paths";

// A session's timeline draws its rows' gridlines under the ruler's clock ticks, so a line followed
// up to a label reads the time that label names.

// Playwright hides scrollbars, and the steps' own takes room beside the rows but not the ruler.
test.use({ launchOptions: { ignoreDefaultArgs: ["--hide-scrollbars"] } });

test("a session timeline's gridlines run under the ruler's ticks", async ({ page }) => {
  const path = parseParameterPaths(process.env[PATHS_VARIABLE])["typical"]?.[
    "/sessions/$sessionId/"
  ];
  if (path === undefined) throw new Error("no link the warm-up followed reaches a session");
  // Short enough that the steps scroll.
  await page.setViewportSize({ width: 1440, height: 700 });
  await load(page, `${path}?tab=timeline`, "typical");
  const trace = page.getByRole("region", { name: "Trace" });
  const steps = trace.locator("[data-scroll-frame]");
  const scrollbarPx = await steps.evaluate((box: HTMLElement) => box.offsetWidth - box.clientWidth);
  expect(scrollbarPx, "the steps' scrollbar, in px").toBeGreaterThan(0);
  // The ruler draws its ticks a frame after the steps, once it has measured itself.
  await trace.locator("[data-tick-label]").first().waitFor();
  // A tick near the ruler's end writes its label to its left, so its line is its right edge.
  const ruler = await trace
    .locator("[data-time-track] > :has([data-tick-label])")
    .evaluateAll((ticks) =>
      ticks.map((tick) => {
        const box = tick.getBoundingClientRect();
        return getComputedStyle(tick).borderLeftWidth === "0px" ? box.right : box.left;
      }),
    );
  const lines = await trace
    .locator("[role=treeitem]:last-child i.bg-grid")
    .evaluateAll((marks) => marks.map((mark) => mark.getBoundingClientRect().left));
  expect(ruler.length).toBeGreaterThan(1);
  expect(lines).toHaveLength(ruler.length);
  for (const [index, line] of lines.entries())
    expect(
      Math.abs(line - (ruler[index] ?? Number.NaN)),
      `tick ${String(index)}, in px`,
    ).toBeLessThan(1.5);
});
