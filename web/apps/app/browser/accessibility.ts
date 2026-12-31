import type { Page } from "@playwright/test";
import axeCore from "axe-core";

// axe-core's rules for WCAG 2.0 to 2.2, levels A and AA, run on a page as it stands.

const WCAG_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

/** Elements that break a rule and stay, since passing it would change how the page looks. */
const ACCEPTED: ReadonlyArray<{ path: string; rule: string; selector: string }> = [
  // Home's project keys are 16px tall in rows 20px apart, to line up with the lanes they name.
  { path: "/", rule: "target-size", selector: "button[data-series]" },
  // A bar per span of the range shares the strip's width, 7px each on a phone.
  {
    path: "/sessions/",
    rule: "target-size",
    selector: "figure[aria-label^='Sessions started'] a",
  },
  // A tile's area is its amount, and a group's tile shows only its 20px header above its parts.
  { path: "/usage/", rule: "target-size", selector: "[data-chart] > button" },
  // A group too narrow for its name prints it cut, "brine-inf…"; its label has the whole name.
  {
    path: "/usage/",
    rule: "label-content-name-mismatch",
    selector: "[data-chart] > button:has([data-cut])",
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
export async function accessibilityFaults(page: Page, path: string): Promise<string[]> {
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
      return violations.flatMap(({ id, nodes }) =>
        nodes
          .filter(
            ({ element }) =>
              !accepted.some(
                ({ rule, selector }) => rule === id && element?.matches(selector) === true,
              ),
          )
          .map(({ target, html }) => `${id}: ${target.join(" ")} ${html}`),
      );
    },
    { tags: WCAG_TAGS, accepted: ACCEPTED.filter((entry) => entry.path === path) },
  );
}
