import type { AnyRouter } from "@tanstack/react-router";
import { z } from "zod";

/** The localStorage key holding the paths of the pages last visited, newest first. */
export const RECENT_PAGES_KEY = "scry.recent-pages";
// More than the palette shows, so detail pages it doesn't list don't push out the ones it does.
const RECENT_PAGE_COUNT = 10;

// Storage holds outside data: a value that isn't a list reads as none, and a list keeps its strings.
const recentPagesSchema = z
  .array(z.unknown())
  .transform((paths) => paths.filter((path) => typeof path === "string"))
  .catch([]);

/** The stored recent paths, newest first. */
export function recentPages(): string[] {
  try {
    return recentPagesSchema.parse(
      JSON.parse(globalThis.localStorage.getItem(RECENT_PAGES_KEY) ?? "[]"),
    );
  } catch {
    // Unreadable storage or JSON: the palette shows no recent pages.
    return [];
  }
}

function rememberPage(path: string): void {
  const recent = [path, ...recentPages().filter((page) => page !== path)];
  try {
    globalThis.localStorage.setItem(
      RECENT_PAGES_KEY,
      JSON.stringify(recent.slice(0, RECENT_PAGE_COUNT)),
    );
  } catch {
    // Blocked or full storage: the visit goes unremembered, and navigation still happens.
  }
}

/**
 * Remembers the path of every page the router settles on, however the reader got there: a link,
 * a `G` shortcut or the palette. Returns the function that stops it.
 */
export function rememberVisitedPages(router: AnyRouter): () => void {
  return router.subscribe("onResolved", (event) => {
    rememberPage(event.toLocation.pathname);
  });
}
