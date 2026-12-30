import { expect, test } from "@playwright/test";
import { failNextRead, load } from "./pages";

test.use({ hasTouch: true });

test("tapping a monitor switch reaches the switch and a failed save rolls back", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await load(page, "/monitors", "typical");
  const listUrl = page.url();
  const control = page.getByRole("switch", { name: / runs$/u, checked: true }).first();
  await page.route("**/api/v0/monitors/*", async (route) => {
    if (route.request().method() !== "PATCH") {
      await route.continue();
      return;
    }
    await route.fulfill({
      status: 500,
      contentType: "application/problem+json",
      json: { type: "/problems/internal", title: "Internal error", status: 500, detail: null },
    });
  });
  const name = await control.getAttribute("aria-label");
  if (name === null) throw new Error("the monitor switch has no name");
  await control.tap();
  await expect(page.getByText("Couldn't save: Internal error")).toBeVisible();
  await expect(page.getByRole("switch", { name, exact: true })).toBeChecked();
  await expect(page).toHaveURL(listUrl);
});

test("failed metric units never turn dollar thresholds into raw numbers", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  const registry = "**/api/v0/metrics";
  const responses: number[] = [];
  page.on("response", (response) => {
    if (new URL(response.url()).pathname === "/api/v0/metrics") responses.push(response.status());
  });
  await failNextRead(page, registry);
  await page.goto("/monitors?dataset=typical");
  await page.getByRole("columnheader", { name: "Threshold" }).waitFor();
  const warning = page.getByRole("button", { name: /Metric units didn't load/u });
  await expect(page.getByText("Threshold unit unavailable").first()).toBeAttached();
  await expect(page.getByRole("cell", { name: /≥ \d+\.\d+B/u })).toHaveCount(0);
  expect(responses).toEqual([500]);
  await warning.tap();
  await page.getByRole("button", { name: "Retry", exact: true }).tap();
  await expect(page.getByRole("cell", { name: /≥ \$\d+/u }).first()).toBeVisible();
  await expect(warning).toHaveCount(0);
  expect(responses).toEqual([500, 200]);
});
