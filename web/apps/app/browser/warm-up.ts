import { chromium } from "@playwright/test";
import type { FullConfig } from "@playwright/test";
import { DATASETS, crawl } from "./pages";
import { PATHS_VARIABLE } from "./route-paths";

/**
 * Crawls each data set (`crawl`) before any check runs, so the dev server has bundled every
 * dependency and built every world (a first visit makes Vite optimize newly found dependencies and
 * reload the page), and hands the checks the paths it found for the routes with path parameters.
 */
// oxlint-disable-next-line import/no-default-export -- Playwright loads a global setup from its default export
export default async function warmUp(config: FullConfig): Promise<void> {
  const baseURL = config.projects[0]?.use.baseURL;
  const browser = await chromium.launch();
  const page = await browser.newPage(baseURL === undefined ? {} : { baseURL });
  const paths: Record<string, Record<string, string>> = {};
  for (const dataset of DATASETS) {
    // oxlint-disable-next-line no-await-in-loop -- one page at a time, each warming the next
    paths[dataset] = await crawl(page, dataset);
  }
  await browser.close();
  // Playwright's workers inherit the global setup's environment.
  process.env[PATHS_VARIABLE] = JSON.stringify(paths);
}
