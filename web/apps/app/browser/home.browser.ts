import { UsageFigures } from "@scry/api/model";
import { expect, test } from "@playwright/test";

for (const width of [320, 1280]) {
  test(`Home shares one trend across metrics and aligns the ruler at ${width}px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 800 });
    let figures = 0;
    let surfaces = 0;
    page.on("request", (request) => {
      const path = new URL(request.url()).pathname;
      if (path === "/api/v0/usage/figures") figures++;
      if (path === "/api/v0/query" && request.postData()?.includes(" AS surface_points") === true)
        surfaces++;
    });
    await page.goto("/?dataset=typical");
    const chart = page.getByRole("img", { name: /^Money over time/u });
    await chart.waitFor({ state: "attached" });
    await expect(chart).toBeVisible();
    const main = page.getByRole("main");
    const toolbar = page.getByRole("banner");
    await expect(toolbar.getByRole("button", { name: "Cost", exact: true })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    await expect(toolbar.getByRole("button", { name: "Tokens", exact: true })).toBeInViewport({
      ratio: 1,
    });
    await expect(toolbar.getByRole("button", { name: "Activity" })).toHaveCount(0);
    await expect(main.getByRole("tablist")).toHaveCount(0);
    // Every coloured series has its own smooth outline, with no extra total stroke.
    const colors = await chart
      .locator("g[color]")
      .evaluateAll((groups) => groups.map((group) => group.getAttribute("color")));
    expect(colors.length).toBeGreaterThan(1);
    const strokes = chart.locator("path[stroke]");
    await expect(strokes).toHaveCount(colors.length);
    expect(
      await strokes.evaluateAll((paths) => paths.map((path) => path.getAttribute("stroke"))),
    ).toEqual(colors.toReversed());
    expect(
      await strokes.evaluateAll((paths) =>
        paths.every((path) => path.getAttribute("d")?.includes("C") === true),
      ),
    ).toBe(true);
    const fill = chart.locator("g[color] path").first();
    const opacity = await fill.evaluate((node) => Number(getComputedStyle(node).opacity));
    expect(opacity).toBeGreaterThan(0);
    expect(opacity).toBeLessThan(0.5);
    const ruler = main.locator("[data-time-track][role=presentation]").first();
    const plot = await chart.boundingBox();
    const ticks = await ruler.boundingBox();
    if (plot === null || ticks === null) throw new Error("Home plot or ruler has no bounds");
    expect(ticks.x).toBeCloseTo(plot.x, 0);
    expect(ticks.width).toBeCloseTo(plot.width, 0);

    const model = main.getByRole("button", { name: /Opus 5\.5/u }).first();
    await model.hover();
    const bounds = await model.boundingBox();
    await page.mouse.down();
    await expect(model).toHaveCSS("opacity", "0.8");
    await expect(model).toHaveCSS("scale", "none");
    expect(await model.boundingBox()).toEqual(bounds);
    await page.mouse.up();
    await expect(model).toHaveAttribute("aria-pressed", "true");
    await expect(chart).toHaveAccessibleName(/Opus 5\.5/u);
    await page.getByRole("button", { name: "Inspect peak" }).click();
    const readout = main.locator("[data-time-track] output");
    await expect(readout).toContainText("Opus 5.5");
    await page.keyboard.press("Escape");
    await expect(readout).toHaveCount(0);
    await page.getByRole("button", { name: "Show all series" }).click();
    await page.getByRole("button", { name: "Show all models" }).click();
    await expect(page.getByRole("button", { name: "Group smaller models" })).toBeVisible();
    await page.getByRole("button", { name: "Tokens", exact: true }).click();
    await expect(main.getByRole("img", { name: /^New tokens over time/u })).toBeVisible();
    expect(surfaces).toBe(0);
    await page.getByRole("button", { name: "By model" }).click();
    await page.getByRole("menuitemradio", { name: "Surface" }).click();
    await expect(main.getByRole("button", { name: /^CLI/u }).first()).toBeVisible();
    await page.getByRole("button", { name: "Cost", exact: true }).click();
    await expect(chart).toBeVisible();
    await expect(main.getByRole("button", { name: /^CLI/u }).first()).toBeVisible();
    expect(surfaces).toBe(1);
    expect(figures).toBe(1);
    expect(await main.evaluate((node) => node.scrollWidth - node.clientWidth)).toBeLessThanOrEqual(
      0,
    );
  });
}

test("Inspect peak names the model behind a spike even when it ranks sixth overall", async ({
  page,
}) => {
  await page.route("**/api/v0/usage/figures?**", async (route) => {
    const response = await route.fetch();
    const json = UsageFigures.parse(await response.json());
    const spend = json.figures.find((figure) => figure.metric === "usage.cost_estimated")?.current;
    const count = spend?.buckets.series[0]?.points.length ?? 0;
    if (!spend || count <= 6) throw new Error("missing weekly cost buckets");
    for (const answer of [spend.total, spend.buckets]) {
      const sample = answer.series[0];
      if (!sample) throw new Error("missing cost series");
      // Five flat lines and a single $6 spike. The busiest model by hour ranks last by week.
      answer.dimensions = ["model", "billing_kind"];
      const hours = answer === spend.total ? count : 1;
      answer.series = [5, 4, 3, 2, 1, 0].map((hourly) => ({
        dimensions: [hourly === 0 ? "gemini-helium-high" : `model-${hourly}`, "metered"],
        points: sample.points.map((point, i) => ({
          ...point,
          values: [1e9 * (hourly === 0 && i === 0 ? 6 : hourly * hours)],
        })),
      }));
    }
    await route.fulfill({ response, json });
  });
  await page.goto("/?dataset=typical&range=7d");
  await page.getByRole("button", { name: "Show all models" }).click();
  const lines = page.getByRole("img", { name: /^Money over time/u }).locator("path[stroke]");
  await expect(lines).toHaveCount(6);
  const boxes = await lines.evaluateAll((paths) =>
    paths.map((path) => path.getBoundingClientRect().height),
  );
  expect(boxes.filter((height) => height === 0)).toHaveLength(5);
  expect(Math.max(...boxes)).toBeGreaterThan(0);
  await page.getByRole("button", { name: "Inspect peak" }).click();
  const readout = page.locator("[data-time-track] output");
  await expect(readout).toContainText(/Gemini Helium High.*\$6\.00/u);
  await expect(readout).toContainText(/Remaining 1.*\$1\.00/u);
  await expect(readout).toContainText(/Total.*\$21\.00/u);
  // A read the handler still fetches when the page closes would fail the test.
  await page.unrouteAll({ behavior: "wait" });
});

test("Home keeps the billing split across a session visit and labels the inspected prices", async ({
  page,
}) => {
  await page.goto("/?dataset=typical&group=billing");
  const plot = page.getByRole("figure", { name: /^Money over time/u });
  await plot.press("ArrowRight");
  const readout = page.locator("[data-time-track] output");
  await expect(readout).toContainText(/API\s*\$/u);
  await expect(readout).toContainText(/Plan value\s*≈\$/u);
  await page.keyboard.press("Escape");
  await expect(readout).toHaveCount(0);
  await page.getByRole("button", { name: "Tokens", exact: true }).click();
  await page.getByRole("link", { name: /sessions · .*running now/u }).click();
  await expect(page).toHaveURL(/\/sessions/u);
  await page.goBack();
  await expect(page.getByRole("button", { name: "By billing" })).toBeVisible();
  await expect(page.getByRole("img", { name: /^New tokens over time/u })).toBeVisible();
  await expect(page.getByRole("button", { name: "Activity", exact: true })).toHaveCount(0);
  const activity = page.getByRole("region", { name: "Session activity" });
  await expect(activity).toBeVisible();
  await expect(page.getByRole("heading", { name: "Running now" })).toBeVisible();
  await page.getByRole("link", { name: "Activity", exact: true }).press("Enter");
  await expect(activity).toBeFocused();
  await expect(activity.getByRole("img", { name: /^Sessions running at once/u })).toBeInViewport();
  await expect(activity.getByRole("link", { name: /top-level sessions/u })).toBeVisible();
  await expect(activity.getByRole("heading")).toBeInViewport({ ratio: 1 });
  await page.keyboard.press("Tab");
  await expect(activity.getByRole("button", { name: "About the sessions chart" })).toBeFocused();
  await expect(page.getByRole("img", { name: /^New tokens over time/u })).toBeVisible();
  await expect(page.getByRole("button", { name: "By billing" })).toBeVisible();
});

test("Home shows session activity before the lists and restores it after a session visit", async ({
  page,
}) => {
  await page.goto("/?dataset=typical&range=24h");
  const lanes = page.getByRole("region", { name: "Session activity" });
  const recent = page.getByRole("heading", { name: "Recent sessions" });
  await lanes.waitFor({ state: "attached" });
  await expect(lanes).toBeVisible();
  expect(await lanes.evaluate((node) => node.getBoundingClientRect().bottom)).toBeLessThan(
    await recent.evaluate((node) => node.getBoundingClientRect().top),
  );
  await lanes.scrollIntoViewIfNeeded();
  const session = lanes.getByRole("link", { name: / tokens, /u }).first();
  // Scroll before the click so the router can record the chart's position before navigating.
  await session.scrollIntoViewIfNeeded();
  await expect(session).toBeInViewport();
  await session.click();
  await expect(page.getByRole("tab", { name: "Live tail" })).toBeVisible();
  await page.goBack();
  await expect(session).toBeInViewport();
  await page.reload();
  await lanes.waitFor({ state: "attached" });
  await expect(lanes).toBeVisible();
  await expect(page.getByRole("button", { name: "Activity", exact: true })).toHaveCount(0);
});

for (const width of [320, 640]) {
  test(`Home shows cents for each part of a large total at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 800 });
    await page.goto("/?dataset=rough");
    const figures = page.locator("section").filter({
      has: page.getByRole("heading", { name: /^Headline figures/u }),
    });
    // Rough data can delay the time zone list longer than an assertion waits for the figures.
    await figures.getByRole("button", { name: "Total trend", exact: true }).waitFor();
    await expect(figures).toContainText(/Spent\$[\d,]+\.\d{2}/u);
    await expect(figures).toContainText(/Plan value ≈\$[\d,]+\.\d{2}/u);
    await expect(figures).toContainText(/Billing unknown \?\$[\d,]+\.\d{2}/u);
    expect(await figures.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
  });
}

test.describe("Home before hydration", () => {
  test.use({ javaScriptEnabled: false, viewport: { width: 360, height: 800 } });

  test("the shell keeps Search and Notifications at the right edge", async ({ page }) => {
    await page.goto("/?dataset=typical");
    const header = page.getByRole("banner");
    const bell = header.getByRole("button", { name: "Notifications" });
    await expect(bell).toBeVisible();
    const right = (node: Element) => node.getBoundingClientRect().right;
    expect((await header.evaluate(right)) - (await bell.evaluate(right))).toBeCloseTo(8, 0);
  });
});

test.describe("Home on touch screens", () => {
  test.use({ hasTouch: true, viewport: { width: 320, height: 800 } });

  test("Home keeps the full cost and its label inside the leading tile", async ({ page }) => {
    await page.route("**/api/v0/usage/figures?**", async (route) => {
      const response = await route.fetch();
      const json = UsageFigures.parse(await response.json());
      const spend = json.figures.find((figure) => figure.metric === "usage.cost_estimated");
      const first = spend?.current.total.series[0];
      const point = first?.points[0];
      if (!spend || !first || !point) throw new Error("Missing cost figure");
      point.values = [1_234_567_890_120_000_000];
      spend.current.total.series = [first];
      await route.fulfill({ response, json });
    });
    await page.goto("/?dataset=typical");
    const tile = page.locator('[data-slot="metric-tile"]').first();
    await tile.locator('[data-slot="metric-value"]').waitFor();
    await expect(tile).toContainText("≈$1,234,567,890.12");
    await page.evaluate(() => document.fonts.ready);
    const overflow = await tile
      .locator('[data-slot="metric-label"], [data-slot="metric-value"]')
      .evaluateAll((lines) => lines.map((node) => node.scrollWidth - node.clientWidth));
    expect(overflow).toEqual([0, 0]);
    // A read the handler still fetches when the page closes would fail the test.
    await page.unrouteAll({ behavior: "wait" });
  });

  test("Home shows the exact token count in the headline and the compact tile's tip", async ({
    page,
  }) => {
    await page.goto("/?dataset=typical");
    await page.getByRole("button", { name: "Tokens", exact: true }).tap();
    const leading = page.locator('[data-slot="metric-value"]').first();
    await expect(leading).toHaveText(/^\d{1,3}(,\d{3}){2,}$/u);
    const count = await leading.innerText();
    // The exact reading must still fit as the tiles wrap into fewer rows.
    await page.setViewportSize({ width: 384, height: 800 });
    await expect(leading).toHaveText(count);
    expect(await leading.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
    await page.getByRole("button", { name: "Cost", exact: true }).tap();
    await page.getByRole("button", { name: "About new tokens" }).tap();
    await expect(page.getByRole("dialog")).toContainText(count);
  });

  test("Home fits a custom range and keeps the cost basis and trends reachable", async ({
    page,
  }) => {
    // The synthetic sessions move with the clock. Keep the custom range over a populated week.
    const end = new Date();
    end.setUTCHours(0, 0, 0, 0);
    const start = new Date(end);
    start.setUTCDate(start.getUTCDate() - 7);
    const range = [start, end].map((day) => day.toISOString().replace(".000Z", "Z")).join("/");
    await page.goto(`/?dataset=typical&range=${range}&zone=UTC`);
    const banner = page.getByRole("banner");
    const title = banner.getByText("Home", { exact: true });
    const main = page.getByRole("main");
    const trends = main.getByRole("button", {
      name: /^(Total|Total tokens|New tokens|Cache hit) trend$/u,
    });
    // Concurrent page loads can outlast the count assertion's timeout.
    await trends.first().waitFor();
    await expect(trends).toHaveCount(4);
    const checkWidth = async (width: number) => {
      await page.setViewportSize({ width, height: 800 });
      const basis = width < 640 ? main : banner;
      await expect(basis.getByRole("button", { name: "Cost basis: Total" })).toBeInViewport();
      await expect(title).toBeVisible();
      expect(await title.evaluate((node) => node.scrollWidth - node.clientWidth)).toBe(0);
      // The chart sits flush at the foot of its tile. Check the hit area above it too.
      expect(
        await trends.evaluateAll((buttons) =>
          buttons.map((button) => {
            const rect = button.getBoundingClientRect();
            return button.contains(
              document.elementFromPoint(rect.left + rect.width / 2, rect.bottom - 43),
            );
          }),
        ),
      ).toEqual([true, true, true, true]);
    };
    await checkWidth(320);
    await checkWidth(390);
    await checkWidth(768);
    await checkWidth(360);
    await main.getByRole("button", { name: "Cost basis: Total" }).tap();
    await page.getByRole("menuitemradio", { name: /^Spent/u }).tap();
    await expect(main.getByRole("button", { name: "Spent trend" })).toBeVisible();
    await expect(banner.getByRole("button", { name: /^Cost basis/u })).toHaveCount(0);
    const activity = main.getByRole("region", { name: "Session activity" });
    await expect(activity.getByText("Loading sessions")).toBeAttached();
    const jump = main.getByRole("link", { name: "Activity", exact: true });
    await expect(jump).toBeInViewport({ ratio: 1 });
    await jump.tap();
    await expect(
      activity.getByRole("img", { name: /^Sessions running at once/u }),
    ).toBeInViewport();
    const headerBottom = await banner.evaluate((node) => node.getBoundingClientRect().bottom);
    await expect
      .poll(() => activity.evaluate((node) => node.getBoundingClientRect().top))
      .toBeCloseTo(headerBottom, 0);
    expect(new URL(page.url()).searchParams.get("range")).toBe(range);
  });

  test("quota and session disclosures open in place", async ({ page }) => {
    await page.goto("/?dataset=typical");
    await page.getByRole("heading", { name: "Quota", exact: true }).scrollIntoViewIfNeeded();
    const quota = page.getByRole("table", { name: "Quota windows" });
    const meter = quota.locator("button[aria-expanded]").first();
    await meter.tap();
    await expect(quota.getByText("Previous periods")).toBeVisible();
    await expect(quota.getByText("Models", { exact: true })).toBeVisible();
    await meter.tap();
    await expect(quota.getByText("Previous periods")).toHaveCount(0);

    await page.getByRole("heading", { name: "Costliest sessions" }).scrollIntoViewIfNeeded();
    const detail = page.getByRole("button", { name: /^Cost details for/u }).first();
    await detail.tap();
    await expect(detail).toHaveAttribute("aria-expanded", "true");
    await expect(
      page.getByRole("listitem").filter({ has: detail }).first().getByText("Context peak"),
    ).toBeVisible();
    await detail.tap();
    await expect(detail).toHaveAttribute("aria-expanded", "false");
    expect(new URL(page.url()).pathname).toBe("/");
  });
});

test("Home aligns both session lists and expanding costs keeps the summary in place", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/?dataset=typical");
  const section = (name: string) =>
    page.locator("section").filter({ has: page.getByRole("heading", { name, exact: true }) });
  const recent = section("Recent sessions").locator("tbody tr");
  const ranked = section("Costliest sessions").getByRole("listitem");
  await section("Recent sessions").scrollIntoViewIfNeeded();
  await expect(recent).toHaveCount(12);
  await expect(ranked).toHaveCount(12);
  await page.evaluate(() => document.fonts.ready);
  const rowBounds = (rows: readonly Element[]) =>
    rows.map((row) => [row.getBoundingClientRect().top, row.getBoundingClientRect().height]);
  expect(await ranked.evaluateAll(rowBounds)).toEqual(await recent.evaluateAll(rowBounds));
  const first = ranked.first();
  const summary = () =>
    first.locator("button, a").evaluateAll((nodes) =>
      nodes.map((node) => {
        const parent = node.closest("li");
        if (!parent) throw new Error("missing session row");
        const rect = node.getBoundingClientRect();
        return [
          rect.left,
          rect.top - parent.getBoundingClientRect().top,
          rect.width,
          rect.height,
          getComputedStyle(node).fontSize,
        ];
      }),
    );
  const closed = await summary();
  const toggle = first.getByRole("button", { name: /^Cost details for/u });
  await toggle.click();
  await expect(first.getByText("Context peak")).toBeVisible();
  expect(await summary()).toEqual(closed);
  await toggle.click();
  expect(await summary()).toEqual(closed);
  const running = await section("Running now").boundingBox();
  const quota = await section("Quota").boundingBox();
  if (running === null || quota === null) throw new Error("missing live sections");
  expect(running.y).toBe(quota.y);
  expect(running.width).toBeLessThan(quota.width);
});

test("Home keeps each breakdown key with its bar and the amounts close to the labels", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1600, height: 1000 });
  await page.goto("/?dataset=typical");
  await page.getByRole("heading", { name: "Cost by token type" }).scrollIntoViewIfNeeded();
  await Promise.all(
    ["Cost by token type", "Cost by speed"].map(async (name) => {
      const key = page.getByRole("list", { name });
      const gaps = await key.evaluate((list) => {
        const box = list.parentElement;
        const bar = box?.querySelector("[data-series]");
        const label = list.querySelector("li > span > span.truncate");
        const amount = list.querySelector("li > span:nth-child(2)");
        const last = list.lastElementChild?.firstElementChild;
        if (!box || !bar || !label || !amount || !last) throw new Error("Incomplete breakdown");
        return {
          top: bar.getBoundingClientRect().top - box.getBoundingClientRect().top,
          bottom: box.getBoundingClientRect().bottom - last.getBoundingClientRect().bottom,
          between: amount.getBoundingClientRect().left - label.getBoundingClientRect().right,
        };
      });
      expect(Math.abs(gaps.top - gaps.bottom)).toBeLessThanOrEqual(4);
      expect(gaps.between).toBeLessThan(100);
    }),
  );
});
