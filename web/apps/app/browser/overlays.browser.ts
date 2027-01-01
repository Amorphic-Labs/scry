import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";
import { accessibilityFaults } from "./accessibility";
import { checkTheme, load, setTheme } from "./pages";
import { PATHS_VARIABLE, parseParameterPaths } from "./route-paths";

for (const width of [390, 1440]) {
  test.describe(`open controls at ${String(width)} px`, () => {
    test.use({ viewport: { width, height: 900 } });
    test.beforeEach(async ({ page }, { project }) => {
      await setTheme(page, project.name);
    });

    test("Home command palette", async ({ page }) => {
      await load(page, "/", "typical");
      await page.keyboard.press("Control+k");
      await page.getByText("Running and recent sessions").waitFor();
      await check(page, "/");
    });

    test("session timeline step panel", async ({ page }) => {
      const path = parseParameterPaths(process.env[PATHS_VARIABLE])["typical"]?.[
        "/sessions/$sessionId/"
      ];
      if (path === undefined) throw new Error("no link the warm-up followed reaches a session");
      await load(page, `${path}?tab=timeline`, "typical");
      await page.getByRole("treeitem").nth(1).click();
      await page.getByRole("region", { name: "Selected step" }).waitFor();
      await check(page, path);
    });

    test("Latency filter menu", async ({ page }) => {
      await load(page, "/latency/", "typical");
      await page.getByRole("button", { name: "Add filter" }).click();
      // A mouse opens a submenu by moving over it. Playwright's single move can come before the new
      // menu listens, which the many moves of a hand can't.
      await page.getByRole("menuitem", { name: "Harness" }).press("ArrowRight");
      await page.getByRole("menuitemradio").first().waitFor();
      await check(page, "/latency/");
    });

    test("Home notifications dialog", async ({ page }) => {
      await load(page, "/", "typical");
      await page.getByRole("button", { name: "Notifications", exact: true }).click();
      await page.getByRole("dialog", { name: "Notifications" }).getByText("Needs action").waitFor();
      // Notifications leaves the underlying Home controls in the accessibility tree.
      await check(page, "/", "typical");
    });
  });
}

async function check(page: Page, path: string, background?: "typical"): Promise<void> {
  await checkTheme(page, test.info().project.name);
  expect(await accessibilityFaults(page, path, background), "accessibility faults").toEqual([]);
}
