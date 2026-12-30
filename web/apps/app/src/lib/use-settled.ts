import { useEffect, useEffectEvent, useState } from "react";

/** A value once it stopped changing, and when it settled. */
interface Settled<T> {
  readonly value: T;
  /** The moment it settled, in epoch milliseconds: the "now" a read of it is made at. */
  readonly atMs: number;
}

interface SettleOptions<T> {
  /** How long the value stays the same before it settles. */
  delayMs: number;
  /** The moment the first value settles at, which the caller reads outside render. */
  initialAtMs: number;
  /** A text that two values share when they are the same, such as their JSON. */
  keyOf: (value: T) => string;
  /** When it changes, the value is taken at once, at `initialAtMs`, as the first one is. */
  resetKey?: unknown;
}

/**
 * `value` once its `keyOf` has stayed the same for `delayMs`; before that, what it was when it last
 * settled, so a read keyed on it doesn't run on every keystroke. The first value settles at once,
 * at `initialAtMs`, and so is the value of a new `resetKey`. Only a change of key or of `delayMs` restarts the delay, so a caller may build
 * `value` anew on every render.
 */
export function useSettled<T>(
  value: T,
  { delayMs, initialAtMs, keyOf, resetKey }: SettleOptions<T>,
): Settled<T> {
  const [settled, setSettled] = useState<Settled<T>>({ value, atMs: initialAtMs });
  const [seenResetKey, setSeenResetKey] = useState(resetKey);
  if (seenResetKey !== resetKey) {
    setSeenResetKey(resetKey);
    setSettled({ value, atMs: initialAtMs });
  }
  const key = keyOf(value);
  // The timer fires for the latest render's value, not the one of the render that started it.
  const settle = useEffectEvent(() => {
    setSettled((current) => (keyOf(current.value) === key ? current : { value, atMs: Date.now() }));
  });
  useEffect(() => {
    const timer = setTimeout(settle, delayMs);
    return () => {
      clearTimeout(timer);
    };
  }, [key, delayMs]);
  return settled;
}
