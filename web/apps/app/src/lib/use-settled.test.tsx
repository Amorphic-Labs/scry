import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { useSettled } from "./use-settled";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const jsonOf = (value: unknown) => JSON.stringify(value);

test("a value settles once it stayed the same for the delay, and an equal one doesn't move it", () => {
  vi.useFakeTimers();
  vi.setSystemTime(1_000);
  const { result, rerender } = renderHook(
    ({ value }) => useSettled(value, { delayMs: 300, initialAtMs: 700, keyOf: jsonOf }),
    { initialProps: { value: { text: "a" } } },
  );
  // The first value settles at the moment the caller gives, not at the clock's.
  expect(result.current).toEqual({ value: { text: "a" }, atMs: 700 });

  // A change inside the delay waits, and a further change restarts it.
  rerender({ value: { text: "ab" } });
  act(() => {
    vi.advanceTimersByTime(200);
  });
  rerender({ value: { text: "abc" } });
  act(() => {
    vi.advanceTimersByTime(200);
  });
  expect(result.current.value).toEqual({ text: "a" });
  act(() => {
    vi.advanceTimersByTime(100);
  });
  expect(result.current).toEqual({ value: { text: "abc" }, atMs: 1_500 });

  // The same content in a new object leaves the settled value, and its moment, alone.
  const settled = result.current;
  rerender({ value: { text: "abc" } });
  act(() => {
    vi.advanceTimersByTime(300);
  });
  expect(result.current).toBe(settled);
});

test("a render that builds the same value anew doesn't restart the delay", () => {
  vi.useFakeTimers();
  vi.setSystemTime(1_000);
  const { result, rerender } = renderHook(
    ({ value }) => useSettled(value, { delayMs: 300, initialAtMs: 1_000, keyOf: jsonOf }),
    { initialProps: { value: { text: "a" } } },
  );

  rerender({ value: { text: "b" } });
  act(() => {
    vi.advanceTimersByTime(200);
  });
  // An equal object, as a form builds on each render, arrives inside the delay.
  rerender({ value: { text: "b" } });
  act(() => {
    vi.advanceTimersByTime(100);
  });

  expect(result.current).toEqual({ value: { text: "b" }, atMs: 1_300 });
});

test("two values are the same when their key is, so a set of other members settles", () => {
  vi.useFakeTimers();
  vi.setSystemTime(1_000);
  // A JSON key would read every set as `{}`.
  const keyOf = (value: ReadonlySet<string>) => [...value].join(",");
  const { result, rerender } = renderHook(
    ({ value }) => useSettled(value, { delayMs: 300, initialAtMs: 1_000, keyOf }),
    { initialProps: { value: new Set(["a"]) } },
  );

  rerender({ value: new Set(["b"]) });
  act(() => {
    vi.advanceTimersByTime(300);
  });

  expect([...result.current.value]).toEqual(["b"]);
});

test("a new reset key takes the value at once, at the moment the caller gives", () => {
  vi.useFakeTimers();
  vi.setSystemTime(1_000);
  const { result, rerender } = renderHook(
    ({ value, resetKey }) =>
      useSettled(value, { delayMs: 300, initialAtMs: resetKey, keyOf: jsonOf, resetKey }),
    { initialProps: { value: { text: "a" }, resetKey: 700 } },
  );

  // A change under the same reset key waits for the delay.
  rerender({ value: { text: "b" }, resetKey: 700 });
  expect(result.current).toEqual({ value: { text: "a" }, atMs: 700 });

  rerender({ value: { text: "c" }, resetKey: 900 });
  expect(result.current).toEqual({ value: { text: "c" }, atMs: 900 });
});
