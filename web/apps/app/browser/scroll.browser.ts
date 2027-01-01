import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";
import { holdReads, load } from "./pages";

test("session names stay aligned as the rest of the page renders", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/?dataset=typical");
  const sessions = page.locator('nav a[href="/sessions"]');
  await page
    .getByRole("heading", { level: 1, name: "Home", exact: true })
    .waitFor({ state: "attached" });
  await expect(page.locator('nav a[href="/"]')).toHaveAttribute("aria-current", "page");
  // Observe both commits. Waiting for all 100 rows before measuring misses a wider
  // status in a later row pushing the first visible title sideways.
  const measurements = page.evaluate(
    () =>
      new Promise<Array<[number, number]>>((resolve) => {
        const left: Array<[number, number]> = [];
        const observer = new MutationObserver(() => {
          const body = document.querySelector('section[aria-label="Sessions"] tbody');
          const first = body?.querySelector("a.row-link");
          if (!body || !first) return;
          left.push([body.childElementCount, first.getBoundingClientRect().left]);
          if (body.childElementCount >= 100) {
            observer.disconnect();
            resolve(left);
          }
        });
        observer.observe(document.body, { childList: true, subtree: true });
      }),
  );
  await sessions.click();
  const positions = await measurements;
  expect(positions[0]?.[0]).toBe(30);
  expect(positions.at(-1)?.[0]).toBe(100);
  expect(new Set(positions.map(([, x]) => x)).size).toBe(1);
});

test("a phone shows when sessions started without a sideways scroll", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 812 });
  await load(page, "/sessions", "typical");
  const search = page.getByRole("searchbox", { name: "Search titles, ids, projects" });
  const filter = page.getByRole("button", { name: "Filter", exact: true });
  const box = await search.boundingBox();
  if (box === null) throw new Error("the search field has no bounds");
  expect(await filter.evaluate((button) => button.getBoundingClientRect().top)).toBeLessThan(
    box.y + box.height,
  );
  const started = page.getByRole("columnheader", { name: /Started/u });
  await expect(started).toBeInViewport({ ratio: 1 });
});

test("a failed copy and a running query keep the phone toolbar in view", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 812 });
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", { value: undefined });
  });
  await page.goto("/query?dataset=typical");
  const bell = page.getByRole("button", { name: "Notifications", exact: true });
  const more = page.getByRole("button", { name: "More query actions" });
  await more.click();
  await page.getByRole("menuitem", { name: "Copy link, relative time" }).click();
  await expect(page.getByText("Couldn't copy to the clipboard")).toBeInViewport();
  await expect(bell).toBeInViewport({ ratio: 1 });
  const run = page.getByRole("button", { name: "Run", exact: true });
  const release = await holdReads(page, "**/api/v0/query");
  try {
    await run.click();
    const cancel = page.getByRole("button", { name: "Cancel request" });
    await expect(cancel).toBeInViewport({ ratio: 1 });
    await expect(bell).toBeInViewport({ ratio: 1 });
    await cancel.click();
    await expect(run).toBeEnabled();
  } finally {
    release();
  }
  await page.setViewportSize({ width: 1024, height: 812 });
  await more.click();
  await expect(page.getByRole("menuitem", { name: "Threshold monitor" })).toBeVisible();
});

// A switch, tab or range that only rewrites the page's search keeps the scroll position, and a
// link to another page starts at the top (`getRouter`).

/** The page's vertical scroll position, in px. */
async function scrollTop(page: Page): Promise<number> {
  return page.evaluate(() => window.scrollY);
}

/** Waits two frames, by when the router has scrolled for the navigation it just rendered. */
async function waitForRender(page: Page): Promise<void> {
  await page.evaluate(
    () =>
      new Promise((resolve) => {
        requestAnimationFrame(() => requestAnimationFrame(resolve));
      }),
  );
}

/** Waits until the page titled `title` has rendered, past the URL that changes before it. */
async function waitForPage(page: Page, title: string): Promise<void> {
  await expect(page.getByRole("heading", { level: 1, name: title, exact: true })).toBeAttached();
  await waitForRender(page);
}

/** Loads Latency on the typical data set, scrolled so its "By harness" switch sits 300 px down. */
async function loadScrolled(page: Page): Promise<void> {
  await page.setViewportSize({ width: 1280, height: 900 });
  await load(page, "/latency", "typical");
  await page.getByRole("button", { name: "By harness", exact: true }).evaluate((element) => {
    window.scrollTo(0, element.getBoundingClientRect().top + window.scrollY - 300);
  });
  expect(await scrollTop(page), "the page scrolled before the click").toBeGreaterThan(0);
}

test("a switch that rewrites the search keeps the scroll position", async ({ page }) => {
  await loadScrolled(page);
  const top = await scrollTop(page);
  const control = page.getByRole("button", { name: "By harness", exact: true });
  await control.click();
  await expect(page).toHaveURL(/[?&]view=harness/u);
  await expect(control).toHaveAttribute("aria-pressed", "true");
  await waitForRender(page);
  expect(await scrollTop(page)).toBe(top);
});

/** Picks the last 30 days in the top bar's time range picker. */
async function pickThirtyDays(page: Page): Promise<void> {
  await page.getByRole("button", { name: /^Time range/u }).click();
  // A click from the page, since Playwright's own scrolls the popover's option into view first.
  await page.getByRole("button", { name: "30d", exact: true }).evaluate((option: HTMLElement) => {
    option.click();
  });
  await expect(page).toHaveURL(/[?&]range=30d/u);
}

test("picking a time range keeps the scroll position", async ({ page }) => {
  await loadScrolled(page);
  const top = await scrollTop(page);
  await pickThirtyDays(page);
  await waitForRender(page);
  expect(await scrollTop(page)).toBe(top);
});

test("Refresh stays under the pointer as the page beneath the time picker scrolls", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await loadScrolled(page);
  await page.getByRole("button", { name: /^Time range/u }).click();
  const refresh = page.getByRole("button", { name: "Refresh", exact: true });
  await expect(refresh).toBeInViewport({ ratio: 1 });
  // Check the hit target in the scroll frame, before a positioner can catch up.
  const stayedPut = await refresh.evaluate((button) => {
    const { x, y, width, height } = button.getBoundingClientRect();
    const top = window.scrollY;
    window.scrollTo(0, 0);
    const target = document.elementFromPoint(x + width / 2, y + height / 2);
    return window.scrollY < top && button.contains(target);
  });
  expect(stayedPut).toBe(true);
});

test("picking a time range on a tool page keeps the page while its reads load", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await load(page, "/tools", "typical");
  const toolPath = await page
    .locator('a[href^="/tools/"]')
    .first()
    .evaluate((link: HTMLAnchorElement) => new URL(link.href).pathname);
  await load(page, toolPath, "typical");
  await page.evaluate(() => {
    window.scrollTo(0, 300);
  });
  const top = await scrollTop(page);
  expect(top, "the page scrolled before the click").toBeGreaterThan(0);
  // Reads slower than the router's pending delay, which a loader that awaits
  // them would show in place of the page.
  let heldReads = 0;
  await page.route("**/api/v0/**", async (route) => {
    heldReads += 1;
    // test-wait: hold the response past the router's pending threshold.
    await new Promise((resolve) => setTimeout(resolve, 1_500));
    await route.continue();
    heldReads -= 1;
  });
  await pickThirtyDays(page);
  await expect.poll(() => heldReads).toBeGreaterThan(0);
  await expect.poll(() => heldReads).toBe(0);
  await waitForRender(page);
  expect(await scrollTop(page)).toBe(top);
});

/** Keep the comparison queries from competing with the route chunk on the shared preview server. */
async function visitUsage(page: Page, action: "click" | "dblclick"): Promise<void> {
  const release = await holdReads(page, "**/api/v0/**");
  try {
    await page.getByRole("link", { name: "Usage", exact: true }).first()[action]();
    await waitForPage(page, "Usage");
  } finally {
    release();
  }
}

test("a link to another page starts at the top", async ({ page }) => {
  await loadScrolled(page);
  await visitUsage(page, "click");
  expect(await scrollTop(page)).toBe(0);
});

test("a link clicked twice before its page renders starts at the top", async ({ page }) => {
  await loadScrolled(page);
  await visitUsage(page, "dblclick");
  expect(await scrollTop(page)).toBe(0);
});

test("Back to a page restores the scroll position it left", async ({ page }) => {
  await loadScrolled(page);
  // The router records a position from the scroll event, which fires on the next frame.
  await waitForRender(page);
  const top = await scrollTop(page);
  await visitUsage(page, "click");
  expect(await scrollTop(page)).toBe(0);
  await page.goBack();
  await waitForPage(page, "Latency");
  expect(await scrollTop(page)).toBe(top);
});

test("a session filter uses the whole row and marks selection at its end", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/sessions?dataset=typical");
  const filter = page.getByRole("checkbox", { name: "Claude Code", exact: true });
  const row = page.locator("label").filter({ has: filter });
  await filter.waitFor({ state: "attached" });
  await expect(filter).toHaveCSS("opacity", "0");
  await row.getByText("Claude Code", { exact: true }).click();
  await expect(filter).toBeChecked();
  await expect(filter).toHaveCSS("opacity", "1");
  expect(
    await row.evaluate((node) => {
      const mark = node.querySelector("svg");
      const check = node.querySelector("input");
      return (
        mark && check && mark.getBoundingClientRect().right < check.getBoundingClientRect().left
      );
    }),
  ).toBe(true);
  await filter.press("Space");
  await expect(filter).not.toBeChecked();
  await expect(filter).toHaveCSS("opacity", "0");
});
