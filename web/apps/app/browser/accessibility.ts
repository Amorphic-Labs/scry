import type { Page } from "@playwright/test";
import axeCore from "axe-core";
import type { MockDataset } from "../dev-data/datasets.ts";

// axe-core's rules for WCAG 2.0 to 2.2, levels A and AA, run on a page as it stands.

const WCAG_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

// Count the affected elements too. An extra match must fail, and a fix must retire its exception.
const ACCEPTED: ReadonlyArray<{
  path: string;
  rule: string;
  selector: string;
  count: (width: number, dataset: MockDataset) => number;
}> = [
  // Home's project keys are 16px tall in rows 20px apart, to line up with the lanes they name.
  {
    path: "/",
    rule: "target-size",
    selector: "ul[aria-label='Repositories'] > li > button[data-series][aria-pressed]",
    count: (width) => (width === 390 ? 0 : 5),
  },
  // A bar per span of the range shares the strip's width, 7px each on a phone.
  {
    path: "/sessions/",
    rule: "target-size",
    selector:
      "figure[aria-label='Sessions started per 4 hours'] > div > a[aria-label][href^='/sessions?']",
    count: (width, dataset) => {
      if (width === 1440) return 0;
      return dataset === "typical" ? 41 : 17;
    },
  },
  // A tile's area is its amount, and a group's tile shows only its 20px header above its parts.
  {
    path: "/usage/",
    rule: "target-size",
    selector:
      "[data-chart][aria-label^='All repositories,'] > button[aria-label$='of All repositories']",
    count: (width, dataset) => {
      if (width === 390) return dataset === "typical" ? 109 : 67;
      if (width === 1280) return dataset === "typical" ? 67 : 102;
      return dataset === "typical" ? 47 : 120;
    },
  },
  // The remainder uses muted ink, and its amount is further dimmed to 80%.
  {
    path: "/usage/",
    rule: "color-contrast",
    selector:
      "html:not(.dark) [data-chart][aria-label^='All repositories,'] > button[aria-label^='Outside the top 100,'] > span > span.opacity-80",
    count: () => 1,
  },
  // The highest Fired count has a 34% red tint on top of the critical row's red background.
  {
    path: "/monitors/",
    rule: "color-contrast",
    selector:
      "html:not(.dark) tr.bg-critical-tint:has([aria-label='Tool failing runs'], [aria-label='Quota window nearly used runs']) > td[data-variant=numeric][style*='var(--critical) 34.0%']",
    count: (width) => (width === 390 ? 0 : 1),
  },
];

declare global {
  // What axe's script defines in the page.
  var axe: typeof axeCore;
}

/**
 * What axe finds on `page`, showing `path`, but for what is `ACCEPTED`: each rule and element. The
 * page loses its background images, so check its look first.
 */
export async function accessibilityFaults(
  page: Page,
  path: string,
  dataset?: MockDataset,
): Promise<string[]> {
  // axe can't judge a text's contrast over a gradient, and a table draws its rules as one, so its
  // text would pass unread.
  await page.addStyleTag({ content: "* { background-image: none !important }" });
  await page.evaluate(axeCore.source);
  return page.evaluate(
    async ({ tags, accepted }) => {
      const { violations } = await globalThis.axe.run({
        runOnly: tags,
        resultTypes: ["violations"],
        elementRef: true,
      });
      const faults: string[] = [];
      for (const { id, nodes } of violations) {
        for (const { element, target, html } of nodes) {
          const match = accepted.find(
            ({ rule, selector }) => rule === id && element?.matches(selector) === true,
          );
          if (match !== undefined && match.remaining > 0) match.remaining -= 1;
          else faults.push(`${id}: ${target.join(" ")} ${html}`);
        }
      }
      for (const { rule, selector, remaining } of accepted) {
        if (
          remaining > 0 &&
          (rule !== "color-contrast" || !document.documentElement.classList.contains("dark"))
        ) {
          faults.push(`stale exception: ${rule} on ${selector}, ${remaining} fewer matches`);
        }
      }
      return faults;
    },
    {
      tags: WCAG_TAGS,
      accepted:
        dataset === undefined
          ? []
          : ACCEPTED.filter((entry) => entry.path === path).map(({ rule, selector, count }) => ({
              rule,
              selector,
              remaining: count(page.viewportSize()?.width ?? 0, dataset),
            })),
    },
  );
}
