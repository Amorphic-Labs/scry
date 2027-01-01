import { chromium } from "@playwright/test";
import type { FullConfig } from "@playwright/test";
import { DATASETS, crawl } from "./pages";
import { PATHS_VARIABLE } from "./route-paths";

/** Hands the checks the paths the built app links to for routes with path parameters. */
// oxlint-disable-next-line import/no-default-export -- Playwright loads a global setup from its default export
export default async function warmUp(config: FullConfig): Promise<void> {
  const baseURL = process.env["PLAYWRIGHT_TEST_BASE_URL"];
  if (baseURL === undefined) throw new Error("missing preview URL");
  const browser = await chromium.launch();
  const context = await browser.newContext({ baseURL });
  const paths: Record<string, Record<string, string>> = {};
  try {
    // Vite compiles Settings on first navigation. Keep that work outside the phone's
    // menu interaction, as the route crawl did when all checks ran on the dev server.
    const dev = config.projects.find(({ name }) => name === "dev")?.use.baseURL;
    if (dev !== undefined) {
      const tab = await browser.newPage({ baseURL: dev });
      await tab.goto("/settings?dataset=typical");
      await tab.getByRole("navigation", { name: "Settings sections" }).waitFor();
      await tab.close();
    }
    const tabs = await Promise.all(Array.from({ length: config.workers }, () => context.newPage()));
    for (const dataset of DATASETS) {
      // oxlint-disable-next-line no-await-in-loop -- all tabs share the data set cookie
      paths[dataset] = await crawl(tabs, dataset);
    }
  } finally {
    await browser.close();
  }
  // Playwright's workers inherit the global setup's environment.
  process.env[PATHS_VARIABLE] = JSON.stringify(paths);
}
