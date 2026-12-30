import type { z } from "zod";

/**
 * A value this browser keeps under `key`, as `schema` reads it: `fallback` when there is none, it
 * isn't JSON, the schema refuses it, or the browser blocks storage. Storage holds outside data.
 */
export function readStored<T>(key: string, schema: z.ZodType<T>, fallback: T): T {
  try {
    const raw = globalThis.localStorage.getItem(key);
    if (raw === null) return fallback;
    const parsed = schema.safeParse(JSON.parse(raw));
    return parsed.success ? parsed.data : fallback;
  } catch {
    return fallback;
  }
}

/**
 * Keeps `value` under `key` as JSON, or forgets the key for null. Returns false when the browser
 * blocks storage or it is full, so nothing was kept.
 */
export function writeStored(key: string, value: unknown): boolean {
  try {
    if (value === null) globalThis.localStorage.removeItem(key);
    else globalThis.localStorage.setItem(key, JSON.stringify(value));
    return true;
  } catch {
    // A browser that blocks storage keeps the pick for this page only.
    return false;
  }
}
