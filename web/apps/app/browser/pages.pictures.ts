import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";
import { answer, initialEdits } from "../dev-data/api.ts";
import { buildWorld } from "../dev-data/world.ts";
import type { SessionTab } from "../src/routes/sessions/$sessionId/-components/session-queries";
import { comparePictures, PICTURES } from "./compare-pictures";
import { checkTheme, load, setTheme } from "./pages";

const NOW = Date.parse("2026-12-16T18:13:00Z");
const world = buildWorld("typical", NOW);
const session = [...world.sessions.values()].find((row) => row.childIds.length > 0);
if (session === undefined) throw new Error("no session with children");

// A flame graph uses the timeline panel. A new tab must name its panel here too.
const PANELS = {
  conversation: "conversation",
  timeline: "timeline",
  flame: "timeline",
  tail: "tail",
  statistics: "statistics",
  cost: "cost",
  tree: "tree",
} satisfies Record<SessionTab, SessionTab>;

const PAGES = [
  ...["Home", "Sessions", "Usage", "Tools", "Latency", "Monitors", "Settings"].map((name) => ({
    name,
    path: name === "Home" ? "/" : `/${name.toLowerCase()}`,
    panel: null,
  })),
  ...Object.entries(PANELS).map(([tab, panel]) => ({
    name: `Session-${tab}`,
    path: `/sessions/${session.summary.id}?tab=${tab}`,
    panel,
  })),
];

// Every run reads the same world at the browser's instant, with fresh edits per page.
async function fixData(page: Page): Promise<void> {
  await page.clock.setFixedTime(NOW);
  const edits = initialEdits(world);
  // Window history adds the dashed pace lines when resets arrive. If it has already
  // painted the readings, the lines can stack in a different order at crossings.
  const resets = new Promise<void>((resolve) => {
    page.on("requestfinished", (request) => {
      if (new URL(request.url()).pathname === "/api/v0/metrics/quota.resets_at") resolve();
    });
  });
  await page.route(
    (url) => url.pathname.startsWith("/api/"),
    async (route) => {
      const request = route.request();
      const url = new URL(request.url());
      if (url.pathname === "/api/v0/live") return route.continue();
      if (url.pathname === "/api/v0/metrics/quota.used_percent") await resets;
      const { status, body } = answer(world, edits, request.method(), url, request.postDataJSON());
      return route.fulfill({ status, json: body });
    },
  );
}

for (const { name, path, panel } of PAGES) {
  for (const theme of ["light", "dark"]) {
    for (const width of [390, 1440]) {
      const picture = `${name}-${theme}-${String(width)}`;
      test(picture, async ({ page }, { project }) => {
        // Resize to the requested width after the data and fonts arrive. This makes even
        // off-screen canvases redraw with their measured labels and all series present.
        await page.setViewportSize({ width: width + 8, height: 900 });
        await setTheme(page, theme);
        await fixData(page);
        const faults = await load(page, path, "typical");
        await checkTheme(page, theme);
        expect(faults).toEqual({ consoleErrors: [], failedReads: [] });
        if (panel !== null) await page.locator(`#session-tab-panel-${panel}`).waitFor();
        // The chart engine loads after its figure mounts, independently of the API reads.
        // A panel can also be waiting to start its first read, with only skeleton rows.
        const pending = page.locator(
          'output:visible:has-text("Loading"), output[aria-label^="Loading"]:visible, [data-slot="skeleton"].rounded-none:visible, figure.focus-frame[aria-describedby]:visible:not(:has(canvas))',
        );
        // A growing panel can push another past the viewport during the initial scroll.
        await expect
          .poll(
            () =>
              pending.evaluateAll((panels) => {
                panels[0]?.scrollIntoView({ block: "center" });
                return panels.length;
              }),
            { timeout: 30_000 },
          )
          .toBe(0);
        // An answer a page can't read fails no request, only the panel that wanted it.
        await expect(page.getByRole("alert")).toHaveCount(0);
        await page.evaluate(async () => {
          window.scrollTo(0, 0);
          await Promise.all([
            document.fonts.load('14px "IBM Plex Sans Variable"'),
            document.fonts.load('12px "IBM Plex Mono"'),
          ]);
          await document.fonts.ready;
        });
        // Keep the whole document in view while it paints. Expanding only for the
        // screenshot can catch a chart between losing its width and measuring again.
        const height = await page.evaluate(() => document.documentElement.scrollHeight);
        await page.setViewportSize({ width, height });
        const revision = project.name;
        // Wait for two identical paints, independently of the other revision's image.
        const capture = () =>
          page.screenshot({
            fullPage: true,
            animations: "disabled",
            path: `${PICTURES}/${revision}/${picture}.png`,
          });
        let pixels = await capture();
        await expect
          .poll(
            async () => {
              const previous = pixels;
              pixels = await capture();
              return previous.equals(pixels);
            },
            { timeout: 30_000 },
          )
          .toBe(true);
        if (revision === "after") await comparePictures(page, picture, pixels);
      });
    }
  }
}
