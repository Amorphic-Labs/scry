import { defineConfig, devices } from "@playwright/test";

// The browser job: every route on the synthetic data sets in Chromium, against the dev server, the
// one build that serves them. `just web-browser` runs it on a port Portless picks; CI runs it on
// the default.
const portText = process.env["PORT"] ?? "4173";
if (!/^\d+$/u.test(portText)) throw new Error(`cannot read PORT ${portText}`);
const port = Number(portText);
const baseURL = `http://127.0.0.1:${port}`;

export default defineConfig({
  testDir: "browser",
  testMatch: "*.browser.ts",
  globalSetup: "./browser/warm-up.ts",
  // A page on the rough data set waits on reads that answer in up to 6 s, after each scroll.
  timeout: 3 * 60_000,
  // The dev server builds each data set's world once and then answers from memory, so a few pages
  // at a time keep it busy without starving it.
  workers: 4,
  fullyParallel: true,
  forbidOnly: process.env["CI"] !== undefined,
  retries: 0,
  reporter: process.env["CI"] === undefined ? "list" : [["list"], ["github"]],
  use: { baseURL, trace: "retain-on-failure" },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
  webServer: {
    command: `vp dev --port ${String(port)} --strictPort --host 127.0.0.1`,
    url: baseURL,
    reuseExistingServer: false,
    timeout: 120_000,
  },
});
