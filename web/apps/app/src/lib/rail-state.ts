import { useSyncExternalStore } from "react";
import { z } from "zod";
import { readStored, writeStored } from "./stored";

/** Where the rail's folded state is kept, in this browser. */
export const RAIL_KEY = "scry.rail";

const listeners = new Set<() => void>();
// Kept here too, so a browser that blocks storage still folds the rail for this page.
let isCollapsed = readStored(RAIL_KEY, z.string(), "open") === "collapsed";

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Folds or opens the sidebar rail, keeps the choice in this browser and re-renders its readers. */
export function setRailCollapsed(next: boolean): void {
  isCollapsed = next;
  writeStored(RAIL_KEY, next ? "collapsed" : "open");
  for (const listener of listeners) listener();
}

/** Whether the sidebar rail is folded: open in the prerendered shell, then as this browser keeps it. */
export function useRailCollapsed(): boolean {
  return useSyncExternalStore(
    subscribe,
    () => isCollapsed,
    () => false,
  );
}
