import { MetricResponse } from "@scry/api/model";
import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";
import { failNextRead, holdReads, load } from "./pages";

function holdFigures(page: Page): Promise<() => void> {
  return holdReads(page, "**/api/v0/usage/figures?**");
}

for (const [route, width] of [
  ["/latency", 640],
  ["/usage", 768],
] as const) {
  test(`${route} makes its live reads only when the header has room`, async ({ page }) => {
    await page.setViewportSize({ width: width - 1, height: 840 });
    const live: string[] = [];
    page.on("request", (request) => {
      const { pathname, searchParams } = new URL(request.url());
      if (pathname === "/api/v0/sessions") live.push("sessions");
      if (!pathname.startsWith("/api/v0/metrics/")) return;
      const span =
        Date.parse(searchParams.get("to") ?? "") - Date.parse(searchParams.get("from") ?? "");
      if (span === 60 * 60_000) live.push(pathname.slice("/api/v0/metrics/".length));
    });
    await page.goto(`${route}?dataset=typical`);
    const figure = page.getByRole("tab", { selected: true });
    await figure.waitFor();
    await expect(figure).toContainText(/\d/u);
    // Only Usage keeps its last hour of spend beside the chart on small screens.
    if (route === "/usage") {
      await expect(page.getByText(/last hour/u).filter({ visible: true })).toBeVisible();
    }
    expect(live).toEqual(route === "/usage" ? ["usage.cost_estimated"] : []);
    await page.setViewportSize({ width, height: 840 });
    await expect
      .poll(() => live.toSorted())
      .toEqual(
        route === "/usage"
          ? ["sessions", "usage.cost_estimated"]
          : ["latency.coverage", "latency.request_ms", "sessions"],
      );
  });
}

test("the Latency chart stays put when the figures arrive at the tablet breakpoint", async ({
  page,
}) => {
  await page.setViewportSize({ width: 640, height: 840 });
  const metrics = "**/api/v0/metrics/**";
  const release = await holdReads(page, metrics);
  const figures = page.getByRole("tablist", { name: "Latency figures" });
  const bottom = () => figures.evaluate((row) => row.getBoundingClientRect().bottom);
  let pending: number;
  try {
    // The document can finish loading before the lazy route starts its first read.
    await Promise.all([page.waitForRequest(metrics), page.goto("/latency?dataset=typical")]);
    await expect(figures.locator('[data-slot="skeleton"]').first()).toBeVisible();
    pending = await bottom();
  } finally {
    release();
  }
  await expect(figures.locator('[data-slot="skeleton"]')).toHaveCount(0);
  await expect(figures.locator('[data-slot="metric-value"]').first()).toBeVisible();
  expect(await bottom()).toBe(pending);
});

test("a failed last hour leaves the date range readable and retries on demand", async ({
  page,
}) => {
  await page.setViewportSize({ width: 768, height: 840 });
  const path = "/api/v0/metrics/usage.cost_estimated";
  const responses: number[] = [];
  page.on("response", (response) => {
    if (new URL(response.url()).pathname === path) responses.push(response.status());
  });
  await failNextRead(page, `**${path}?**`);
  await page.goto("/usage?dataset=typical&range=2026-12-10T08:00:00Z/2026-12-12T08:00:00Z");
  const header = page.getByRole("banner");
  const warning = header.getByRole("button", { name: /^Last hour's spend couldn't load/u });
  await warning.waitFor();
  const range = header.getByRole("button", { name: /^Time range/u }).locator(".truncate");
  await expect(range).toBeVisible();
  expect(await range.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  await expect(header.getByRole("button", { name: "Notifications", exact: true })).toBeInViewport({
    ratio: 1,
  });
  expect(responses).toEqual([500]);
  await warning.click();
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(header).toContainText("in the last hour");
  await expect(warning).toHaveCount(0);
  expect(responses).toEqual([500, 200]);
});

test("a closed phone menu makes no badge reads and opens with live counts", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  const badges: string[] = [];
  page.on("request", (request) => {
    const { pathname } = new URL(request.url());
    if (pathname === "/api/v0/sessions" || pathname === "/api/v0/attention/inbox") {
      badges.push(pathname);
    }
  });
  await page.goto("/usage?dataset=typical");
  await page.getByRole("tab", { selected: true }).waitFor();
  expect(badges).toEqual([]);
  await page.getByRole("button", { name: "Pages", exact: true }).click();
  const pages = page.getByRole("navigation", { name: "Pages" });
  await expect(pages.getByRole("link", { name: /^Sessions/u })).toContainText(/\d/u);
  await expect(pages.getByRole("link", { name: /^Monitors/u })).toContainText(/\d/u);
});

test("Home waits for the phone reader to reach quota, recent sessions and spending", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 800 });
  const recentLimits: Array<string | null> = [];
  const panels: string[] = [];
  const spending: string[] = [];
  page.on("request", (request) => {
    const { pathname, searchParams } = new URL(request.url());
    if (pathname === "/api/v0/sessions" && searchParams.get("running_first") === "false") {
      recentLimits.push(searchParams.get("limit"));
    } else if (pathname === "/api/v0/usage/sessions" || pathname === "/api/v0/quota/route-hint") {
      panels.push(pathname);
    } else if (
      pathname === "/api/v0/metrics/tools.attributed_cost" ||
      pathname === "/api/v0/query"
    ) {
      spending.push(pathname);
    }
  });
  await page.goto("/?dataset=typical");
  await page.getByRole("img", { name: /^Money over time/u }).waitFor();
  expect(panels).toEqual([]);
  expect(recentLimits).toEqual([]);
  expect(spending).toEqual([]);
  await page.getByRole("heading", { name: "Quota", exact: true }).scrollIntoViewIfNeeded();
  await expect.poll(() => panels).toEqual(["/api/v0/quota/route-hint"]);
  const recent = page.locator("section").filter({
    has: page.getByRole("heading", { name: "Recent sessions", exact: true }),
  });
  await recent.getByRole("heading").scrollIntoViewIfNeeded();
  await expect(recent.locator("tbody tr")).toHaveCount(12);
  expect(recentLimits).toEqual(["12"]);
  await page.getByRole("heading", { name: "Costliest sessions" }).scrollIntoViewIfNeeded();
  await expect.poll(() => panels).toEqual(["/api/v0/quota/route-hint", "/api/v0/usage/sessions"]);
  await page.getByRole("heading", { name: "Where the money went" }).scrollIntoViewIfNeeded();
  await expect
    .poll(() => spending.toSorted())
    .toEqual(["/api/v0/metrics/tools.attributed_cost", "/api/v0/query"]);
});

test("Usage loads phone diagrams in place as they come into view", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 800 });
  const reads: string[] = [];
  page.on("request", (request) => {
    const { pathname, searchParams } = new URL(request.url());
    if (
      pathname === "/api/v0/metrics/scry.tokens" ||
      (pathname === "/api/v0/usage/sessions" && searchParams.get("tree") === "true") ||
      pathname === "/api/v0/metrics/quota.extra_usage_spent" ||
      pathname === "/api/v0/quota/extra-usage" ||
      pathname === "/api/v0/quota/route-hint"
    ) {
      reads.push(pathname);
    }
  });
  await page.goto("/usage?dataset=typical");
  const section = (name: string) =>
    page.locator("section").filter({ has: page.getByRole("heading", { name, exact: true }) });
  const flow = section("Token flow");
  const map = section("Spend map");
  const heights = () =>
    flow.or(map).evaluateAll((panels) => panels.map((panel) => panel.clientHeight));
  await section("Extra usage").waitFor();
  const pending = await heights();
  expect(reads).toEqual([]);
  await flow.scrollIntoViewIfNeeded();
  const cache = flow.getByRole("button", { name: /^Cache read/u });
  await cache.click();
  await expect(cache).toHaveAttribute("aria-pressed", "true");
  await map.scrollIntoViewIfNeeded();
  await expect(map.getByRole("navigation")).toBeVisible();
  expect(await heights()).toEqual(pending);
  await section("Quota").scrollIntoViewIfNeeded();
  await expect(section("Quota").getByRole("table")).toBeVisible();
  await section("Extra usage").scrollIntoViewIfNeeded();
  await expect
    .poll(() => reads.toSorted())
    .toEqual([
      "/api/v0/metrics/quota.extra_usage_spent",
      "/api/v0/metrics/scry.tokens",
      "/api/v0/quota/extra-usage",
      "/api/v0/quota/route-hint",
      "/api/v0/usage/sessions",
    ]);
});

test("quota waits on Data Saver and retries once for both panels", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "connection", { value: { saveData: true } });
  });
  const reads: string[] = [];
  page.on("request", (request) => {
    const { pathname } = new URL(request.url());
    if (pathname.startsWith("/api/v0/quota/") || pathname.startsWith("/api/v0/metrics/quota.")) {
      reads.push(pathname);
    }
  });
  const hint = "/api/v0/quota/route-hint";
  await failNextRead(page, `**${hint}`);
  await page.goto("/usage?dataset=typical");
  await page.getByRole("heading", { name: "Extra usage", exact: true }).waitFor();
  await expect(page.getByRole("tab", { selected: true })).toContainText(/\d/u);
  expect(reads).toEqual([]);

  const quota = page.locator("#quota");
  await quota.scrollIntoViewIfNeeded();
  const retry = quota.getByRole("button", { name: "Retry" });
  await expect(retry).toBeVisible();
  await page.getByRole("heading", { name: "Window history" }).scrollIntoViewIfNeeded();
  await expect.poll(() => reads.includes("/api/v0/metrics/quota.used_percent")).toBe(true);
  await retry.click();
  await expect(quota.getByRole("table")).toBeVisible();
  expect(reads.filter((path) => path === hint)).toHaveLength(2);
});

test("Home’s quota link lands below the sticky header on Usage", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  await page.goto("/?dataset=typical");
  const quota = page.locator("section").filter({
    has: page.getByRole("heading", { name: "Quota", exact: true }),
  });
  await quota.getByRole("link", { name: "Usage", exact: true }).click();
  const title = page.locator("#quota").getByRole("heading", { name: "Quota", exact: true });
  await expect(title).toBeInViewport({ ratio: 1 });
  const bar = page.getByRole("banner");
  expect(await title.evaluate((node) => node.getBoundingClientRect().top)).toBeGreaterThanOrEqual(
    await bar.evaluate((node) => node.getBoundingClientRect().bottom),
  );
});

test("resizing keeps Home's chart and interval until the finer readings arrive", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/?dataset=typical");
  const chart = page.getByRole("img", { name: /^Money over time/u });
  const header = page
    .getByRole("heading", { name: "Money over time", exact: true })
    .locator("../..");
  await chart.waitFor();
  await expect(chart).toBeVisible();
  await expect(header).toContainText("4-hour buckets");
  const release = await holdFigures(page);
  try {
    const next = page.waitForRequest("**/api/v0/usage/figures?**");
    await page.setViewportSize({ width: 1280, height: 844 });
    expect(new URL((await next).url()).searchParams.get("bucket")).toBe("1h");
    await expect(chart).toBeVisible();
    await expect(header).toContainText("4-hour buckets");
  } finally {
    release();
  }
  await expect(header).toContainText("1-hour buckets");
});

test("a chart loaded under the pointer responds on the first move inside it", async ({ page }) => {
  const release = await holdReads(page, (url) => url.pathname.includes("/echarts-engine."));
  const plot = page.getByRole("tabpanel").getByRole("figure");
  try {
    await page.goto("/latency?dataset=typical", { waitUntil: "domcontentloaded" });
    await plot.hover();
    await expect(plot.locator("canvas")).toHaveCount(0);
  } finally {
    release();
  }
  await expect(plot.locator("canvas").first()).toBeVisible();
  const bounds = await plot.boundingBox();
  if (bounds === null) throw new Error("the latency plot has no bounds");
  await plot.hover({ position: { x: bounds.width * 0.6, y: bounds.height / 2 } });
  const card = page.locator("body > .bg-popover").filter({ visible: true });
  await expect(card).toContainText("All calls");
  await page.keyboard.press("Escape");
  await expect(card).toHaveCount(0);
});

test("keyboard inspection includes quiet buckets and Escape closes the readout", async ({
  page,
}) => {
  await page.route("**/api/v0/metrics/latency.request_ms?**", async (route) => {
    const response = await route.fetch();
    const json = MetricResponse.parse(await response.json());
    // Make the second interval quiet regardless of the current time of day.
    for (const { points } of json.series) {
      const quiet = points[1];
      if (quiet === undefined) continue;
      quiet.samples = 0;
      quiet.values.fill(null);
    }
    await route.fulfill({ response, json });
  });
  await load(page, "/latency?compare=off", "typical");
  const plot = page.getByRole("tabpanel").getByRole("figure");
  // The engine appends a card to the body for each linked chart, but shows only one.
  const card = page.locator("body > .bg-popover").filter({ visible: true });
  await plot.press("ArrowRight");
  await expect(card).toContainText("All calls");
  const title = card.locator(":scope > div").first();
  const start = await title.innerText();
  await plot.press("ArrowRight");
  await expect(title).not.toHaveText(start);
  await expect(card).toContainText("All calls–");
  await page.keyboard.press("Escape");
  await expect(card).toHaveCount(0);
  await expect(plot).toBeFocused();
  // A read the handler still fetches when the page closes would fail the test.
  await page.unrouteAll({ behavior: "wait" });
});

test.describe("tapping a scrolled chart", () => {
  test.use({ hasTouch: true, isMobile: true, viewport: { width: 320, height: 568 } });

  test("a tapped readout clears on an outside tap and on scroll", async ({ page }) => {
    await page.goto("/usage?dataset=typical");
    const plot = page.getByRole("tabpanel").getByRole("figure");
    await plot.locator("canvas").first().waitFor();
    await plot.evaluate((node) => node.scrollIntoView({ block: "center" }));
    // Touch browsers need not focus a tapped figure. Suppress Chromium's mouse
    // focus so a later blur can't dismiss the card on behalf of the outside tap.
    await plot.evaluate((node) =>
      node.addEventListener("mousedown", (event) => event.preventDefault(), { once: true }),
    );
    await plot.tap();
    // A touch pointer leaves on release. Give the shared cursor its two frames to settle.
    await page.evaluate(
      () =>
        new Promise<void>((resolve) => {
          requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
        }),
    );
    const card = page.locator("body > .bg-popover").filter({ visible: true });
    await expect(card).toContainText("Total");
    await expect(card).toBeInViewport({ ratio: 1 });
    // Tap the page gutter without moving the plot or opening a control.
    const scrollTop = await page.evaluate(() => window.scrollY);
    await page.touchscreen.tap(5, 284);
    await expect(card).toHaveCount(0);
    expect(await page.evaluate(() => window.scrollY)).toBe(scrollTop);
    await plot.tap();
    await expect(card).toContainText("Total");
    await page.evaluate(() => window.scrollBy(0, 40));
    await expect(card).toHaveCount(0);
  });
});

test("a phone can read the full card when crossing from the legend into the plot", async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 812 });
  await load(page, "/usage", "typical");
  const panel = page.getByRole("tabpanel");
  const plot = panel.getByRole("figure");
  await plot.evaluate((node) => node.scrollIntoView({ block: "center" }));
  const total = panel.getByRole("button", { name: "Total", exact: true });
  await total.hover();
  const bounds = await plot.boundingBox();
  if (bounds === null) throw new Error("the usage plot has no bounds");
  // One move must suffice, even when clearing the legend highlight redraws the chart.
  await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
  const card = page.locator("body > .bg-popover").filter({ visible: true });
  await expect(card).toContainText("Total");
  await expect(card).toBeInViewport({ ratio: 1 });
  expect(await card.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
  await page.mouse.move(0, 0);
  await expect(card).toHaveCount(0);
});

test("a phone keeps the model table in place as the charts load", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 812 });
  const release = await holdFigures(page);
  const models = page.locator("section").filter({
    has: page.getByRole("heading", { name: "Models", exact: true }),
  });
  // Check the space reserved for the chart key separately from the plots inside Models.
  const chart = page.getByRole("tabpanel");
  const chartHeight = () => chart.evaluate((node) => node.clientHeight);
  const offset = () =>
    models
      .getByRole("columnheader")
      .first()
      .evaluate((cell) => {
        const panel = cell.closest("section");
        if (panel === null) throw new Error("the model table has no panel");
        return cell.getBoundingClientRect().top - panel.getBoundingClientRect().top;
      });
  let before: number;
  let pendingHeight: number;
  try {
    await page.goto("/usage?dataset=typical&figure=tokens");
    // The dev server can still be loading the route module. Measure only after its panel mounts.
    await models.waitFor();
    await expect(models.locator('[data-slot="skeleton"]').first()).toBeVisible();
    pendingHeight = await chartHeight();
    before = await offset();
  } finally {
    release();
  }
  await expect(models.getByRole("list", { name: /by model/u })).toBeVisible();
  expect(await offset()).toBe(before);
  const total = chart
    .getByRole("listitem")
    .filter({ has: page.getByRole("button", { name: "Total", exact: true }) });
  await expect(total).toBeVisible();
  expect(await total.evaluate((row) => row.clientHeight)).toBeGreaterThanOrEqual(44);
  expect(await chartHeight()).toBe(pendingHeight);
  // The number on the lower line belongs to the button too, including its press feedback.
  await total.scrollIntoViewIfNeeded();
  expect(
    await total.evaluate((row) => {
      const value = row.lastElementChild?.getBoundingClientRect();
      if (value === undefined) throw new Error("the total has no value");
      return (
        document
          .elementFromPoint(value.x + value.width / 2, value.y + value.height / 2)
          ?.closest("button") === row.querySelector("button")
      );
    }),
  ).toBe(true);
  const box = models.locator('[data-slot="table-container"]');
  const metrics = models.getByRole("group", { name: "Chart metric" });
  const expectFit = async (name: string) => {
    const choice = metrics.getByRole("button", { name, exact: true });
    await choice.click();
    await expect(choice).toHaveAttribute("aria-pressed", "true");
    expect(await box.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
  };
  await expectFit("Tokens");
  await expectFit("Cost");
  await expectFit("Model calls");
  await page.getByRole("heading", { name: "Quota", exact: true }).scrollIntoViewIfNeeded();
  const quota = page.getByRole("table", { name: "Quota windows" });
  await quota.scrollIntoViewIfNeeded();
  await expect(quota.getByRole("columnheader", { name: "Resets" })).toBeInViewport({ ratio: 1 });
  const windowRow = quota.locator("tbody tr").first();
  await expect(windowRow).toHaveAttribute("tabindex", "0");
  await windowRow.focus();
  await page.keyboard.press("Shift+Tab");
  await page.keyboard.press("Tab");
  await expect(windowRow).toBeFocused();
  const timing = page.locator('[data-slot="tooltip-content"]').filter({ hasText: "Resets" });
  await expect(timing).toContainText("Opened");
  await page.keyboard.press("Escape");
  await expect(timing).toHaveCount(0);
  const used = quota.getByRole("meter").first();
  expect(
    await used.evaluate((meter) => {
      const cell = meter.closest("td");
      return cell !== null && cell.scrollWidth <= cell.clientWidth;
    }),
  ).toBe(true);
});

test("opening the phone filter loads tool counts without scrolling to the table", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const rankings: string[] = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.pathname === "/api/v0/metrics/tools.hook_runs" && !url.searchParams.has("bucket"))
      rankings.push(request.url());
  });
  await page.goto("/tools?dataset=typical");
  // The route module loads after the shared shell. Check the controls once Tools has mounted.
  await page.getByRole("heading", { name: "Tools", level: 1, exact: true }).waitFor();
  const filters = page.getByRole("button", { name: "Filter tools" });
  await expect(filters).toBeVisible();
  await expect(page.getByRole("tab", { name: /Tool calls.*\d/u })).toBeVisible();
  expect(rankings).toEqual([]);
  await filters.click();
  const facets = page.getByRole("region", { name: "Filter tools" });
  await expect(facets).toContainText(/Built-in\s*\d/u);
  expect(rankings.length).toBeGreaterThan(0);
});

test("phone Tools reads the daily trends only when selected and fits the chosen column", async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 812 });
  const daily: string[] = [];
  const isDaily = (url: URL) =>
    url.pathname.startsWith("/api/v0/metrics/tools.") && url.searchParams.get("bucket") === "1d";
  page.on("request", (request) => {
    if (isDaily(new URL(request.url()))) daily.push(request.url());
  });
  await load(page, "/tools", "typical");
  const tools = page.locator("section").filter({
    has: page.getByRole("heading", { name: "Tools", exact: true }),
  });
  const box = tools.locator('[data-slot="table-container"]').first();
  const name = box.getByRole("link", { name: "WebFetch", exact: true }).first();
  await name.scrollIntoViewIfNeeded();
  expect(await name.evaluate((node) => node.scrollWidth <= node.clientWidth)).toBe(true);
  expect(await box.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
  expect(daily).toEqual([]);
  const release = await holdReads(page, isDaily);
  try {
    await page.getByRole("button", { name: "Sort tools by" }).click();
    await page.getByRole("menuitemradio", { name: "7 days" }).click();
    await expect(page.getByRole("menu")).toBeHidden();
    await expect(page).toHaveURL(/[?&]sort=trend/u);
    await expect(box.getByRole("table")).toHaveAttribute("aria-busy", "true");
    await expect(name).toBeVisible();
    await expect(box.locator('td [data-slot="skeleton"]').first()).toBeVisible();
  } finally {
    release();
  }
  await expect(box.locator('[data-slot="skeleton"]')).toHaveCount(0);
  await expect(box.getByRole("columnheader", { name: /7 days/u })).toBeVisible();
  await expect(name).toBeVisible();
  expect(daily.length).toBeGreaterThan(0);
  expect(await box.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
  const scope = page.getByRole("group", { name: "Error groups to show" });
  await scope.scrollIntoViewIfNeeded();
  await expect(scope).toBeInViewport({ ratio: 1 });
  const all = scope.getByRole("button", { name: "All", exact: true });
  await all.click();
  await expect(all).toHaveAttribute("aria-pressed", "true");
});

test("the selected model latency stays visible on a phone", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.route("**/api/v0/metrics/latency.ttft_ms?**", async (route) => {
    const response = await route.fetch();
    const json = MetricResponse.parse(await response.json());
    if (json.dimensions.includes("model")) {
      const p95 = json.values.findIndex((value) => value.name === "p95");
      for (const series of json.series) {
        for (const point of series.points) point.values[p95] = 1234;
      }
    }
    await route.fulfill({ response, json });
  });
  await load(page, "/latency?compare=off", "typical");
  const heading = page.getByRole("heading", { name: "By model", exact: true });
  await heading.scrollIntoViewIfNeeded();
  const models = page.getByRole("table", { name: "Models" });
  const firstRow = models.locator("tbody tr").first();
  await expect(firstRow.getByRole("link")).toBeVisible();
  const p95 = firstRow.getByRole("cell").last();
  const duration = await p95.innerText();
  expect(duration).not.toBe("1.23 s");

  await page.getByRole("button", { name: "Measure: Duration" }).click();
  await page.getByRole("menuitemradio", { name: "Time to first token" }).click();
  await heading.scrollIntoViewIfNeeded();
  await expect(p95).toHaveText("1.23 s");
  await page.setViewportSize({ width: 1440, height: 900 });
  await expect(models.getByRole("columnheader", { name: /Duration p95/u })).toBeVisible();
  await expect(models.getByRole("cell", { name: duration, exact: true }).first()).toBeVisible();
  // A read the handler still fetches when the page closes would fail the test.
  await page.unrouteAll({ behavior: "wait" });
});

for (const route of ["/usage", "/latency"]) {
  test(`model links on ${route} keep a single keyboard stop and one tooltip`, async ({ page }) => {
    await load(page, route, "typical");
    const heading = page.getByRole("heading", {
      name: route === "/usage" ? "Models" : "By model",
      exact: true,
    });
    await heading.scrollIntoViewIfNeeded();
    const panel = page.locator("section").filter({ has: heading });
    const links = panel.getByRole("link", { name: /as primary model/u });
    await links.first().waitFor();
    const headingButtons = panel.locator("thead").getByRole("button");
    await headingButtons.last().focus();
    await page.keyboard.press("Tab");
    await expect(links.first()).toBeFocused();
    await links.nth(2).focus();
    const tip = page.locator('[data-slot="tooltip-content"]');
    await expect(tip).toHaveCount(1);
    await expect(tip).toContainText(route === "/usage" ? "This range" : "View sessions");
    await page.keyboard.press("Escape");
    await expect(tip).toHaveCount(0);
    await page.keyboard.press("Tab");
    await page.keyboard.press("Shift+Tab");
    await expect(links.nth(2)).toBeFocused();
    await page.keyboard.press("k");
    await expect(links.nth(1)).toBeFocused();
    await page.keyboard.press("j");
    await expect(links.nth(2)).toBeFocused();
  });
}

test("Usage shows Home’s figures while the comparison loads, then adds the previous period", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await load(page, "/", "typical");
  await expect(page.getByRole("button", { name: "New tokens trend" })).toBeVisible();
  const amount = await page.locator('[data-slot="metric-value"]').first().innerText();
  const release = await holdFigures(page);
  const previous = page.getByRole("tabpanel").getByText("Previous period", { exact: true });
  const reads: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/api/v0/usage/figures?")) reads.push(request.url());
  });
  try {
    const pages = page.getByRole("navigation", { name: "Pages" });
    await pages.getByRole("link", { name: "Usage", exact: true }).click();
    await expect(page.getByRole("tab", { name: /^Total/u })).toContainText(amount);
    await expect(previous).toBeHidden();
  } finally {
    release();
  }
  await expect(previous).toBeVisible();
  expect(reads).toHaveLength(1);
});

test("Home reuses the current period from Usage and refreshes just that period", async ({
  page,
}) => {
  const comparisons: boolean[] = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.pathname === "/api/v0/usage/figures") {
      comparisons.push(url.searchParams.has("compared_from"));
    }
  });
  await load(page, "/usage", "typical");
  const pages = page.getByRole("navigation", { name: "Pages" });
  await pages.getByRole("link", { name: "Home", exact: true }).click();
  await expect(page.getByRole("button", { name: "New tokens trend" })).toBeVisible();
  expect(comparisons).toEqual([true]);

  await page.getByRole("button", { name: /^Time range/u }).click();
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect.poll(() => comparisons).toEqual([true, false]);
});

test("returning to Home after a Usage refresh needs no extra figures read", async ({ page }) => {
  await load(page, "/", "typical");
  const pages = page.getByRole("navigation", { name: "Pages" });
  await pages.getByRole("link", { name: "Usage", exact: true }).click();
  await expect(
    page.getByRole("tabpanel").getByText("Previous period", { exact: true }),
  ).toBeVisible();
  const refreshed = page.waitForResponse("**/api/v0/usage/figures?**");
  await page.getByRole("button", { name: /^Time range/u }).click();
  await page.getByRole("button", { name: "Refresh", exact: true }).click();
  await (await refreshed).finished();
  await page.keyboard.press("Escape");
  const requests: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/api/v0/usage/figures?")) requests.push(request.url());
  });
  await pages.getByRole("link", { name: "Home", exact: true }).click();
  await expect(page.getByRole("button", { name: "New tokens trend" })).toBeVisible();
  expect(requests).toEqual([]);
});

for (const width of [390, 1440]) {
  test(`a Home trend keeps the neighbouring tile and seam intact at ${String(width)}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 900 });
    await load(page, "/", "typical");
    // Total tokens has a tile to its left at both widths.
    const trend = page.getByRole("button", { name: "Total tokens trend" });
    await trend.scrollIntoViewIfNeeded();
    const box = await trend.boundingBox();
    if (box === null) throw new Error("the trend has no bounds");
    // Sample the seam and the last two pixels of the plot to its left. Compare in the same
    // frame of reference so neither the trend's values nor the screen's scale need a fixture.
    const seam = () =>
      page.screenshot({
        clip: { x: Math.floor(box.x) - 3, y: Math.floor(box.y) + 6, width: 3, height: 12 },
      });
    const resting = await seam();
    await trend.focus();
    await expect(trend).toBeFocused();
    expect(await seam()).toEqual(resting);
    await trend.hover();
    expect(await seam()).toEqual(resting);
    await trend.click();
    await expect(page.getByRole("dialog")).toBeVisible();
    expect(await seam()).toEqual(resting);
    await page.keyboard.press("Escape");
    await expect(trend).toBeFocused();
  });
}
