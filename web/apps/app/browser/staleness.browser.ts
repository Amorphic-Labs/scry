import { expect, test } from "@playwright/test";
import type { SessionPage } from "@scry/api/model";
import { PARAMETER_ROUTES, STATIC_ROUTES, holdReads } from "./pages";
import { PATHS_VARIABLE, parseParameterPaths } from "./route-paths";

function pathOf(route: string): string {
  if (STATIC_ROUTES.includes(route)) return route;
  const path = parseParameterPaths(process.env[PATHS_VARIABLE])["typical"]?.[route];
  if (path === undefined) throw new Error(`no link reaches ${route}`);
  return path;
}

test("an empty Recent sessions panel can check again without reloading Home", async ({ page }) => {
  await page.route(
    (url) =>
      url.pathname === "/api/v0/sessions" && url.searchParams.get("running_first") === "false",
    (read) =>
      read.fulfill({
        json: {
          items: [],
          next_page_token: null,
          session_count: 0,
          facets: { harness: [], status: [], model: [], cwd: [], project: [] },
          as_of: "2026-01-01T00:00:00Z",
        } satisfies SessionPage,
      }),
    { times: 1 },
  );
  await page.goto("/?dataset=typical");
  const panel = page
    .locator("section")
    .filter({ has: page.getByRole("heading", { name: "Recent sessions" }) })
    .last();
  await panel.scrollIntoViewIfNeeded();
  await expect(panel.getByText("No sessions started in this range")).toBeVisible();
  await panel.getByRole("button", { name: "Check again" }).click();
  await expect(panel.getByRole("table")).toBeVisible();
});

test("six visible pages share one heartbeat and hand it over when its tab closes", async ({
  context,
  page,
}) => {
  let feeds = 0;
  context.on("request", (request) => {
    if (new URL(request.url()).pathname === "/api/v0/live") feeds += 1;
  });
  const first = page.waitForResponse("**/api/v0/live");
  await page.goto("/settings?dataset=typical");
  await first;
  const others = await Promise.all(
    Array.from({ length: 5 }, async () => {
      const tab = await context.newPage();
      await tab.goto("/settings?dataset=typical");
      await expect(tab.getByRole("button", { name: "Notifications" })).toBeEnabled();
      return tab;
    }),
  );
  expect(feeds).toBe(1);
  await page.close();
  await expect.poll(() => feeds).toBe(2);
  // test-wait: after the silence deadline, tabs without a connection must have received a tick.
  await new Promise((resolve) => setTimeout(resolve, 5000));
  expect(feeds).toBe(2);
  await Promise.all(
    others.map((tab) => expect(tab.getByText("scry stopped answering.")).toHaveCount(0)),
  );
});

test("on a narrow screen the sticky pipeline tabs stay below a wrapped warning", async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 360 });
  await page.route("**/api/v0/live", (read) => read.abort());
  await page.goto("/settings/pipeline?dataset=typical");
  const line = page.locator('[data-slot="server-status"]');
  const tabs = page.getByRole("navigation", { name: "Pipeline health tabs" });
  await expect(line.getByText(/Figures from/u)).toBeVisible();
  await expect(tabs).toBeVisible();
  // The tab contents can grow after the navigation is already visible.
  await expect
    .poll(() =>
      tabs.evaluate((element) => {
        window.scrollTo(0, document.body.scrollHeight);
        return element.getBoundingClientRect().top;
      }),
    )
    .toBe(await line.evaluate((element) => element.getBoundingClientRect().bottom));
});

for (const route of [...STATIC_ROUTES, ...PARAMETER_ROUTES]) {
  test(`${route} dates the figures within five seconds of silence and recovers on a tick`, async ({
    page,
  }) => {
    // Let ordinary reads finish, but keep even the first heartbeat from arriving.
    const release = await holdReads(page, "**/api/v0/live");
    const feed = page.waitForRequest("**/api/v0/live");
    await page.clock.install();
    await page.goto(`${pathOf(route)}?dataset=typical`);
    await feed;
    await expect(page.getByRole("button", { name: "Notifications" })).toHaveAccessibleDescription(
      /^(?:1 alert firing|5 items need action)$/u,
    );
    const warning = page.getByText("scry stopped answering.", { exact: true });
    await expect(warning).toHaveCount(0);
    // Stop the clock at the deadline. React can commit the due update, but a late timer cannot fire.
    await page.clock.pauseAt((await page.evaluate(() => Date.now())) + 5000);
    await expect(warning).toBeVisible();
    await expect(page.getByText(/Figures from \d\d:\d\d:\d\d \(\d+ s ago\)/u)).toBeInViewport();
    await page.clock.resume();
    release();
    await expect(warning).toHaveCount(0, { timeout: 10_000 });
  });

  test(`${route} distinguishes a slow read, failure, retry and empty answer in Notifications`, async ({
    page,
  }) => {
    let release = () => {};
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    let isFirst = true;
    await page.route("**/api/v0/attention/inbox?**", async (read) => {
      if (!isFirst) return read.fulfill({ json: { items: [] } });
      isFirst = false;
      await pending;
      return read.fulfill({
        status: 500,
        json: { type: "/problems/internal", title: "Internal error", status: 500 },
      });
    });
    await page.goto(`${pathOf(route)}?dataset=typical`);
    await page.getByRole("button", { name: "Notifications" }).click();
    const panel = page.getByRole("dialog", { name: "Notifications" });
    await expect(panel.getByText("Still loading. You can use the rest of the page.")).toBeVisible();
    await expect(panel.getByText("No alerts firing")).toHaveCount(0);
    release();
    await expect(panel.getByRole("alert")).toContainText("scry couldn't answer this.");
    await panel.getByRole("button", { name: "Retry" }).click();
    await expect(panel.getByText("No alerts firing")).toBeVisible();
    await expect(panel.getByRole("link", { name: "All in Monitors" })).toHaveAttribute(
      "href",
      "/monitors",
    );
    await expect(panel.getByRole("alert")).toHaveCount(0);
  });
}
