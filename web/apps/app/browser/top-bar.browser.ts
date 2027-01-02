import { expect, test } from "@playwright/test";

test.use({ hasTouch: true, viewport: { width: 320, height: 568 } });

test("a custom range stays legible and a tap near the bottom of a preset picks that preset", async ({
  page,
}) => {
  await page.goto(
    "/usage?dataset=typical&range=2026-12-10T08:00:00Z/2026-12-12T08:00:00Z&zone=UTC",
  );
  const time = page.getByRole("button", { name: /^Time range/u });
  // Under load the button can appear after the name assertion would time out.
  await time.waitFor();
  await expect(time).toHaveAccessibleName(/Dec 10, 08:00.*Dec 12, 08:00/u);
  await time.tap();
  const picker = page.getByRole("dialog");
  await expect(picker.getByText(/Dec 10, 08:00.*Dec 12, 08:00/u)).toBeInViewport({ ratio: 1 });
  const preset = picker.getByRole("button", { name: "15m", exact: true });
  const box = await preset.boundingBox();
  if (box === null) throw new Error("the preset has no bounds");
  await preset.tap({ position: { x: box.width / 2, y: box.height - 3 } });
  await expect(time).toHaveAccessibleName(/Last 15 minutes/u);
});

test("the palette ranks all sessions, reveals more on scroll and opens a pasted id", async ({
  page,
}) => {
  await page.goto("/usage?dataset=typical");
  await page.getByRole("button", { name: "Search or jump to", exact: true }).tap();
  const input = page.getByRole("combobox", { name: "Search" });
  await expect(input).toBeFocused();
  await expect(page.getByText("Running and recent sessions")).toBeAttached();
  const list = page.getByRole("listbox");
  const sessions = list.getByRole("group", { name: "Sessions", exact: true }).getByRole("option");
  await input.fill("s");
  await expect(sessions.first()).toBeAttached();
  const firstCount = await sessions.count();
  await list.evaluate((el) => el.scrollTo(0, el.scrollHeight));
  await expect.poll(() => sessions.count()).toBeGreaterThan(firstCount);
  const scrolledCount = await sessions.count();
  await input.press("End");
  expect(await sessions.count()).toBeGreaterThan(scrolledCount);
  await expect(list.getByRole("option").last()).toHaveAttribute("aria-selected", "true");
  const last = await sessions.last().getAttribute("data-value");
  const id = last?.split(" ").at(-1);
  if (id === undefined || id === "") throw new Error("the last session has no id");

  await input.fill("z".repeat(90));
  await expect(list.getByText(/No pages or actions match/u)).toBeVisible();
  expect(await list.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  await input.fill(id);
  await expect(sessions).toHaveCount(1);
  await input.press("Enter");
  await expect.poll(() => new URL(page.url()).pathname).toBe(`/sessions/${id}`);
});

test("the palette still opens keyboard shortcuts without the Settings menu", async ({ page }) => {
  await page.goto("/?dataset=typical");
  await page.getByRole("button", { name: "Search or jump to" }).tap();
  await page.getByRole("combobox", { name: "Search" }).fill("shortcuts");
  await page.getByRole("option", { name: /keyboard shortcuts/iu }).tap();
  await expect(page.getByRole("dialog", { name: "Keyboard shortcuts" })).toBeVisible();
});

test("closing a seen wait returns focus to Notifications after its row disappears", async ({
  page,
}) => {
  // Keep the dev server's shared inbox intact for other pages.
  await page.route("**/api/v0/sessions/*/looked?**", async (route) => {
    await page.route("**/api/v0/attention/inbox?**", (read) =>
      read.fulfill({ json: { items: [] } }),
    );
    await route.fulfill({ status: 204 });
  });
  await page.goto("/?dataset=typical");
  const bell = page.getByRole("button", { name: "Notifications", exact: true });
  await expect(bell).toHaveAccessibleDescription("5 items need action");
  await bell.press("Enter");
  const panel = page.getByRole("dialog", { name: "Notifications" });
  await expect(panel).toBeFocused();
  await panel.getByRole("button", { name: /Asked a question/u }).press("Enter");
  await expect(page.getByLabel("Open session").first()).toBeVisible();
  await expect(page.getByText("No alerts firing", { exact: true })).toBeAttached();
  await page.keyboard.press("Escape");
  await expect(panel).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(bell).toBeFocused();
});

test("the phone bell picks up alerts outside Home without opening Pages", async ({ page }) => {
  await page.clock.install();
  await page.goto("/usage?dataset=typical");
  await page.getByRole("tab", { selected: true }).waitFor();
  const bell = page.getByRole("button", { name: "Notifications", exact: true });
  await page.clock.fastForward(30_000);
  await expect(bell).toHaveAccessibleDescription("5 items need action");
});

test("the bell opens alerts and their actions without taking up space on Home", async ({
  page,
}) => {
  await page.goto("/?dataset=typical");
  const bell = page.getByRole("button", { name: "Notifications", exact: true });
  // The static shell shows a disabled bell before the alert count can load.
  await bell.tap({ trial: true });
  await expect(bell).toHaveAccessibleDescription("5 items need action");
  await expect(page.getByRole("main").getByText("Needs action")).toHaveCount(0);
  await bell.tap();
  const notifications = page.getByRole("dialog", { name: "Notifications" });
  await expect(notifications.getByText("Needs action")).toBeVisible();
  expect(await notifications.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
  await notifications.getByRole("button", { name: /Tool failing/u }).tap();
  await expect(page.getByRole("button", { name: /Acknowledge/u }).first()).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(notifications).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(notifications).toBeHidden();
  await expect(bell).toBeFocused();
});
