import { expect, test } from "@playwright/test";

test.use({ hasTouch: true, viewport: { width: 320, height: 800 } });

test("Pages opens Settings and its appearance controls fit on a narrow phone", async ({ page }) => {
  await page.goto("/?dataset=typical");
  await page.getByRole("button", { name: "Pages", exact: true }).tap();
  const pages = page.getByRole("dialog", { name: "Pages" });
  await expect(pages.getByRole("link", { name: /System health/u })).toBeVisible();
  expect(await pages.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
  await pages.getByRole("link", { name: "Settings", exact: true }).tap();
  await expect(pages).toBeHidden();
  const sections = page.getByRole("navigation", { name: "Settings sections" });
  await expect(sections).toBeVisible();
  await page.evaluate(() => document.fonts.ready);
  expect(await sections.evaluate((nav) => nav.scrollWidth - nav.clientWidth)).toBe(0);
  const main = page.getByRole("main");
  await expect(main.getByRole("button", { name: "Custom", exact: true })).toBeVisible();
  expect(await main.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
  await main.getByRole("button", { name: "Detailed" }).tap();
  await page.reload();
  const detailed = page.getByRole("button", { name: "Detailed" });
  // Reload reaches the static shell first. Keep mount time outside the assertion timeout.
  await detailed.waitFor({ state: "attached" });
  await expect(detailed).toHaveAttribute("aria-pressed", "true");
});

test("a failed settings import can reload the same section", async ({ page }) => {
  await page.route("**/usage-cost-settings.tsx*", (route) => route.abort(), { times: 1 });
  await page.goto("/settings?dataset=typical#usage-usage-and-cost");
  await page.getByRole("button", { name: "Reload page" }).click();
  const edit = page.getByRole("button", { name: /^Change /u }).first();
  await edit.waitFor({ state: "attached" });
  await expect(edit).toBeVisible();
  await expect(page).toHaveURL(/#usage-usage-and-cost$/u);
});

test("the edit target next to Remove opens the intended person", async ({ page }) => {
  await page.goto("/settings?dataset=typical#usage-usage-and-cost");
  const edit = page.getByRole("button", { name: /^Change /u }).first();
  await edit.scrollIntoViewIfNeeded();
  const name = await edit.getAttribute("aria-label");
  const box = await edit.boundingBox();
  if (box === null || name === null) throw new Error("the edit button has no bounds or name");
  // A tap 16px to the right of the pencil is inside its 44px target, toward the trash button.
  await page.touchscreen.tap(box.x + box.width / 2 + 16, box.y + box.height / 2);
  const field = page
    .getByRole("form", { name: "Change a person" })
    .getByRole("textbox", { name: "Name" });
  await expect(field).toHaveValue(name.slice("Change ".length));
  await expect(field).toBeFocused();
  await page.getByRole("button", { name: "Cancel", exact: true }).tap();
  await expect(edit).toBeFocused();
});
