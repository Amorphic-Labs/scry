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
