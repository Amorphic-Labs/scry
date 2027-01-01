import { defineConfig } from "@playwright/test";
import { z } from "zod";

// Each revision photographs its own build with its own sample data, since an older page can't read
// a newer API's answers.
const revision = z.enum(["before", "after"]).default("after").parse(process.env["SCRY_PICTURES"]);

export default defineConfig({
  name: revision,
  testDir: "browser",
  testMatch: "pages.pictures.ts",
  workers: 4,
  fullyParallel: true,
  forbidOnly: true,
  outputDir: "../../../.context/picture-results",
  timeout: 120_000,
  use: { timezoneId: "UTC", locale: "en-US", reducedMotion: "reduce" },
  globalSetup: "./browser/preview.ts",
});
