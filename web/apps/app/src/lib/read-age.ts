import { useSyncExternalStore } from "react";

/** Re-renders its subscriber once a second, so the freshness line counts up. */
function subscribeToSeconds(onTick: () => void): () => void {
  const timer = setInterval(onTick, 1000);
  return () => {
    clearInterval(timer);
  };
}

/** The clock, whole seconds only, so every read within a second returns the same snapshot. */
function currentSecondMs(): number {
  return Math.floor(Date.now() / 1000) * 1000;
}

/** An age as the freshness line reads it: "12 s", "4 m", "2 h", "3 d". */
function ageText(ageMs: number): string {
  const seconds = Math.floor(ageMs / 1000);
  if (seconds < 60) return `${seconds} s`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)} m`;
  if (seconds < 86_400) return `${Math.floor(seconds / 3600)} h`;
  return `${Math.floor(seconds / 86_400)} d`;
}

/** How old a read is, updated each second, or null until it has data. */
export function useReadAge(updatedAtMs: number | null): string | null {
  const nowMs = useSyncExternalStore(subscribeToSeconds, currentSecondMs);
  return updatedAtMs === null ? null : ageText(Math.max(0, nowMs - updatedAtMs));
}
