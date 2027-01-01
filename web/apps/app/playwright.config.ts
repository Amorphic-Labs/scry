import { defineConfig, devices } from "@playwright/test";

// These files provoke dev-only hydration errors or intercept individual source module loads.
const DEV_TESTS = /(?:hydration|settings|trends)\.browser\.ts$/u;
const portText = process.env["PORT"] ?? "4173";
if (!/^\d+$/u.test(portText)) throw new Error(`cannot read PORT ${portText}`);
const port = Number(portText);
const baseURL = `http://127.0.0.1:${port}`;

export default defineConfig({
  testDir: "browser",
  testMatch: "*.browser.ts",
  globalSetup: ["./browser/preview.ts", "./browser/warm-up.ts"],
  // A page on the rough data set waits on reads that answer in up to 6 s, after each scroll.
  timeout: 3 * 60_000,
  workers: 4,
  fullyParallel: true,
  forbidOnly: process.env["CI"] !== undefined,
  retries: 0,
  reporter: process.env["CI"] === undefined ? "list" : [["list"], ["github"]],
  use: { trace: "retain-on-failure" },
  projects: [
    {
      name: "dark",
      testIgnore: DEV_TESTS,
      use: { ...devices["Desktop Chrome"], colorScheme: "dark" },
    },
    {
      name: "dev",
      testMatch: DEV_TESTS,
      use: { ...devices["Desktop Chrome"], baseURL, colorScheme: "dark" },
    },
    {
      name: "light",
      testMatch: /(?:routes|overlays)\.browser\.ts$/u,
      use: { ...devices["Desktop Chrome"], colorScheme: "light" },
    },
  ],
  webServer: {
    command: `vp dev --port ${String(port)} --strictPort --host 127.0.0.1`,
    url: baseURL,
    reuseExistingServer: false,
    timeout: 120_000,
  },
});
