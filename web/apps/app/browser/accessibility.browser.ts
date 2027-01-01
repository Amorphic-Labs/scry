import { expect, test } from "@playwright/test";
import { accessibilityFaults } from "./accessibility";

test("text too faint to read is a fault in a table cell whose rule is a gradient", async ({
  page,
}) => {
  await page.setContent(`<!doctype html><html lang="en"><title>Table</title><body>
    <table><tr><td style="color: #222; background: linear-gradient(#444, #444) bottom / 100% 1px
      no-repeat #111">faint</td></tr></table>`);
  expect(await accessibilityFaults(page, "/")).toEqual([
    expect.stringMatching(/^color-contrast: td /u),
  ]);
});

test("the spend map exception does not excuse another chart's small targets", async ({ page }) => {
  await page.setContent(`<!doctype html><html lang="en"><title>Usage</title><body>
    <style>button { border: 0; padding: 0; width: 12px; height: 12px }</style>
    <div data-chart><button>A</button><button>B</button></div>`);
  expect(await accessibilityFaults(page, "/usage/")).toContainEqual(
    expect.stringMatching(/^target-size: /u),
  );
});

test("a fixed repository key retires its exception and an extra small key fails", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const keys = (count: number) =>
    page.setContent(`<!doctype html><html lang="en"><title>Home</title>
    <style>button { border: 0; padding: 0; width: 16px; height: 16px }</style>
    <ul aria-label="Repositories">${'<li><button data-series aria-pressed="true">A</button></li>'.repeat(count)}</ul>`);
  await keys(4);
  expect(await accessibilityFaults(page, "/", "typical")).toContainEqual(
    expect.stringMatching(/^stale exception: target-size/u),
  );
  await keys(6);
  expect(await accessibilityFaults(page, "/", "typical")).toContainEqual(
    expect.stringMatching(/^target-size: /u),
  );
});

test("the spend map's small tiles pass in any number but not when none is left", async ({
  page,
}) => {
  const tiles = (count: number) =>
    page.setContent(`<!doctype html><html lang="en" class="dark"><title>Usage</title><body>
    <style>button { border: 0; padding: 0; width: 12px; height: 12px }</style>
    <div data-chart role="group" aria-label="All repositories, spend by region">${'<button aria-label="A, $1, 1% of All repositories">A</button>'.repeat(count)}</div>`);
  await tiles(30);
  expect(await accessibilityFaults(page, "/usage/", "typical")).toEqual([]);
  await tiles(0);
  expect(await accessibilityFaults(page, "/usage/", "typical")).toContainEqual(
    expect.stringMatching(/^stale exception: target-size/u),
  );
});
