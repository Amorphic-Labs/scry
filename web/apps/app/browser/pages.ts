import { readFileSync } from "node:fs";
import { expect } from "@playwright/test";
import type { Page, Request } from "@playwright/test";
import type { MockDataset } from "../dev-data/datasets.ts";
import { isDevHydration, isOnPurpose } from "./faults";
import type { Faults } from "./faults";
import { routePattern, routesOf } from "./route-paths";

// Loading a page on a synthetic data set and waiting until it has settled, for the browser checks
// and their warm-up.

/** Every path the route tree generates, read from it so a new route is checked from its first commit. */
const ROUTES = routesOf(readFileSync(new URL("../src/routeTree.gen.ts", import.meta.url), "utf8"));

/** The synthetic data sets the checks load. */
export const DATASETS = ["typical", "rough"] as const satisfies readonly MockDataset[];

/** The routes without a path parameter, which a page loads as they are. */
export const STATIC_ROUTES = ROUTES.filter((route) => !route.includes("$"));

/** The routes with path parameters, which a page loads at a path a link reaches. */
export const PARAMETER_ROUTES = ROUTES.filter((route) => route.includes("$"));

/** Scry defaults to dark even on a light desktop. Choose the theme before first paint. */
export async function setTheme(page: Page, theme: string): Promise<void> {
  await page.addInitScript((name) => {
    localStorage.setItem("scry.appearance", JSON.stringify({ theme: name }));
  }, theme);
}

/** Check the active theme, since the desktop colour scheme alone does not select it. */
export async function checkTheme(page: Page, theme: string): Promise<void> {
  expect(await page.locator("html").evaluate((root) => root.classList.contains("dark"))).toBe(
    theme === "dark",
  );
}

/** Fail one read so the check can verify the error and let Retry reach the real handler. */
export async function failNextRead(page: Page, match: string): Promise<void> {
  await page.route(
    match,
    (route) =>
      route.fulfill({
        status: 500,
        contentType: "application/problem+json",
        json: { type: "/problems/internal", title: "Internal error", status: 500, detail: null },
      }),
    { times: 1 },
  );
}

/** Hold a read until the test has measured the state a slow connection leaves on screen. */
export async function holdReads(
  page: Page,
  match: string | ((url: URL) => boolean),
): Promise<() => void> {
  let release = () => {};
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route(match, async (route) => {
    await pending;
    await route.continue();
  });
  return release;
}

/**
 * The longest a page may take to settle: the rough data set delays a read by up to 6 s, once per
 * page of a paged read, and four checks share the dev server on CI's 4 CPUs.
 */
const SETTLE_MS = 120_000;

/** What `watch` follows: the faults so far, and the API reads still in flight, by path. */
interface Watch {
  readonly faults: Faults;
  readonly inFlight: () => string[];
}

/**
 * Follows `page`'s reads of the API (not the live feed, which stays open) and its console on
 * `dataset`. A read fails when it answers an error the data set doesn't send on purpose
 * (`isOnPurpose`) and Query didn't cancel it, and the console when it reports an error but a
 * dev-only hydration mismatch.
 */
function watch(page: Page, dataset: MockDataset): Watch {
  const faults: Faults = { consoleErrors: [], failedReads: [] };
  const pending = new Map<unknown, string>();
  // An error answer stays in flight until its body says whether the data set sent it on purpose.
  const classifying = new Map<unknown, string>();
  const isRead = (url: string) => {
    const { pathname } = new URL(url);
    return pathname.startsWith("/api/") && pathname !== "/api/v0/live";
  };
  // Query cancels a read whose key or page moved on, which is no failure.
  const isCancelled = (request: Request) => request.failure()?.errorText === "net::ERR_ABORTED";
  page.on("request", (request) => {
    if (isRead(request.url())) pending.set(request, new URL(request.url()).pathname);
  });
  page.on("requestfailed", (request) => {
    pending.delete(request);
    if (isRead(request.url()) && !isCancelled(request)) {
      faults.failedReads.push(`${request.url()}: ${request.failure()?.errorText ?? "failed"}`);
    }
  });
  page.on("requestfinished", (request) => {
    pending.delete(request);
  });
  page.on("response", async (response) => {
    const request = response.request();
    if (!isRead(response.url()) || response.ok()) return;
    const { pathname } = new URL(response.url());
    classifying.set(request, pathname);
    const body: unknown = await response.json().catch(() => null);
    const answer = { method: request.method(), pathname, status: response.status(), body };
    // A read Query cancels after its answer arrived has no body left to judge, so it counts as
    // cancelled.
    if (!isCancelled(request) && !isOnPurpose(dataset, answer)) {
      faults.failedReads.push(
        `${request.method()} ${response.url()}: ${String(response.status())}`,
      );
    }
    classifying.delete(request);
  });
  page.on("console", (message) => {
    // A failed read logs its status too, and is judged above by whether the data set fails it on
    // purpose; any other resource that fails to load is an error.
    const isFailedRead =
      message.text().startsWith("Failed to load resource") &&
      isRead(message.location().url || "http://invalid/");
    if (message.type() === "error" && !isFailedRead && !isDevHydration(message.text())) {
      faults.consoleErrors.push(message.text());
    }
  });
  page.on("pageerror", (error) => {
    if (!isDevHydration(error.message)) faults.consoleErrors.push(error.message);
  });
  return { faults, inFlight: () => [...pending.values(), ...classifying.values()] };
}

/**
 * The loading markers in `page`'s viewport: a pending route's, panel's, chart's or list's
 * `Loading…` and a busy figure row. A skeleton isn't one: a paged list keeps placeholder rows with
 * no read in flight, and a pending query's read is in flight anyway. A panel below the viewport
 * reads only once shown, so its marker waits for its scroll.
 */
async function loadingMarkers(page: Page): Promise<string[]> {
  return page.evaluate(() =>
    [...document.querySelectorAll("output, [role=status], [aria-busy=true]")].flatMap((marker) => {
      const text = marker.getAttribute("aria-label") ?? marker.textContent;
      const box = marker.getBoundingClientRect();
      const isInView = box.bottom > 0 && box.top < window.innerHeight;
      const isLoading = text.startsWith("Loading") || marker.getAttribute("aria-busy") === "true";
      return isInView && isLoading ? [text.slice(0, 60) || marker.tagName] : [];
    }),
  );
}

/** Waits until `page` has no read in flight and draws no loading marker; a timeout names both. */
async function settle(page: Page, inFlight: () => string[]): Promise<void> {
  await expect
    .poll(async () => ({ reads: inFlight(), markers: await loadingMarkers(page) }), {
      timeout: SETTLE_MS,
    })
    .toEqual({ reads: [], markers: [] });
}

async function scrollHeight(page: Page): Promise<number> {
  return page.evaluate(() => document.documentElement.scrollHeight);
}

/**
 * Loads `path` on `dataset`, scrolls through it so the panels that read once shown read, and
 * settles after each step.
 */
export async function load(page: Page, path: string, dataset: MockDataset): Promise<Faults> {
  const { faults, inFlight } = watch(page, dataset);
  const separator = path.includes("?") ? "&" : "?";
  await page.goto(`${path}${separator}dataset=${dataset}`);
  await settle(page, inFlight);
  // A viewport at a time, to the page's end, which grows as the panels shown load.
  const viewport = page.viewportSize()?.height ?? 900;
  // oxlint-disable-next-line no-await-in-loop -- each scroll's panels read before the next scroll
  for (let top = viewport; top < (await scrollHeight(page)); top += viewport) {
    // oxlint-disable-next-line no-await-in-loop -- as above
    await page.evaluate(async (y) => {
      window.scrollTo(0, y);
      // Let IntersectionObserver start the newly visible panels' reads before testing for idle.
      await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    }, top);
    // oxlint-disable-next-line no-await-in-loop -- as above
    await settle(page, inFlight);
  }
  // A panel moves up past the viewport, unread, when the ones above it load shorter than their
  // skeletons. Scrolled back to, it must load, or `settle` times out with its name.
  // oxlint-disable-next-line no-await-in-loop -- each panel reads before the next is looked for
  while (await showWaitingPanel(page)) {
    // oxlint-disable-next-line no-await-in-loop -- as above
    await settle(page, inFlight);
  }
  // Check the page where a reader starts. Left at its end, a row can lie half under the top bar,
  // where axe measures its switch as too small to tap.
  await page.evaluate(() => window.scrollTo(0, 0));
  return faults;
}

/** Scrolls to the first panel on `page` that still waits to be shown, and says whether there was one. */
async function showWaitingPanel(page: Page): Promise<boolean> {
  return page.evaluate(async () => {
    const panel = [...document.querySelectorAll("output")].find(
      (marker) => marker.checkVisibility() && marker.textContent.startsWith("Loading"),
    );
    if (panel === undefined) return false;
    panel.scrollIntoView({ block: "center" });
    // As in `load`, let IntersectionObserver start the panel's read.
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    return true;
  });
}

/** Whether `path` is a static route's, with or without its trailing slash. */
function isStaticPath(path: string): boolean {
  return STATIC_ROUTES.some((route) => route.replace(/\/$/u, "") === path.replace(/\/$/u, ""));
}

/**
 * Follows links until each route with path parameters has a path on `dataset`. The route
 * checks visit every page separately and fail if a path is missing.
 */
export async function crawl(
  tabs: readonly Page[],
  dataset: MockDataset,
): Promise<Record<string, string>> {
  const found = new Map<string, string>();
  // Start with the lists that link to details, before waiting for unrelated slow panels.
  const lists = STATIC_ROUTES.filter((path) =>
    PARAMETER_ROUTES.some((route) => route.startsWith(path)),
  );
  const toVisit = [...lists, ...STATIC_ROUTES.filter((path) => !lists.includes(path))];
  while (toVisit.length > 0 && found.size < PARAMETER_ROUTES.length) {
    // Promise.all preserves route order, so the same first link wins even on a slow page.
    // oxlint-disable-next-line no-await-in-loop -- links found in this batch feed the next
    const links = await Promise.all(
      tabs.map(async (page) => {
        const path = toVisit.shift();
        if (path === undefined) return [];
        await load(page, path, dataset);
        return page.evaluate(() =>
          [...document.querySelectorAll<HTMLAnchorElement>("a[href]")].map(
            (link) => new URL(link.href).pathname,
          ),
        );
      }),
    );
    const hrefs = links.flat();
    for (const route of PARAMETER_ROUTES) {
      // `/monitors/new` matches `/monitors/$monitorId/`, but is a route of its own.
      const href = hrefs.find(
        (candidate) => routePattern(route).test(candidate) && !isStaticPath(candidate),
      );
      if (!found.has(route) && href !== undefined) {
        found.set(route, href);
        toVisit.unshift(href);
      }
    }
  }
  return Object.fromEntries(found);
}
