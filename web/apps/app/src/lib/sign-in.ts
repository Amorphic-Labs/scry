import { useSyncExternalStore } from "react";

const LINK_PREFIX = "#sign-in=";

/**
 * The code of the link `scry open` printed that opened this page; null without one. It leaves the
 * address bar and the history entry at once, so a copied address never carries it.
 */
export const linkCode = takeLinkCode();

function takeLinkCode(): string | null {
  if (typeof location === "undefined" || !location.hash.startsWith(LINK_PREFIX)) return null;
  const code = location.hash.slice(LINK_PREFIX.length);
  history.replaceState(history.state, "", `${location.pathname}${location.search}`);
  return code;
}

// A link opened in a tab that already shows scry changes only the hash, which loads nothing: the
// page loads again to take the code.
if (typeof location !== "undefined") {
  globalThis.addEventListener("hashchange", () => {
    if (location.hash.startsWith(LINK_PREFIX)) location.reload();
  });
}

const listeners = new Set<() => void>();
// A page a link opened signs in before it reads anything.
let isSignedOut = linkCode !== null;

function subscribe(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** Shows the sign-in page in place of the app when `error` is the server refusing this browser. */
export function checkSignedOut(error: unknown): void {
  if (isSignedOut || !(error instanceof Error && "status" in error && error.status === 401)) return;
  isSignedOut = true;
  for (const listener of listeners) listener();
}

/** Whether this browser has to sign in; false in the prerendered shell. */
export function useIsSignedOut(): boolean {
  return useSyncExternalStore(
    subscribe,
    () => isSignedOut,
    () => false,
  );
}
