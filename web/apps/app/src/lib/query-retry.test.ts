import { NetworkError } from "@scry/api/fetch";
import { Problem } from "@scry/api/model";
import { QueryClient, QueryObserver } from "@tanstack/react-query";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { canRetry, refetchAfterBusy, retryDelay } from "./query-retry";

function httpError(status: number): Error {
  return Object.assign(new Error(`HTTP ${status}`), { status });
}

const schemaError = Problem.safeParse({}).error;
if (schemaError === undefined) throw new Error("an empty object must fail the Problem schema");

test.each<{ name: string; error: Error; retry: boolean }>([
  { name: "no response (network)", error: new NetworkError("Failed to fetch"), retry: true },
  { name: "a bug's TypeError", error: new TypeError("x is undefined"), retry: false },
  { name: "a 500", error: httpError(500), retry: false },
  { name: "a 502", error: httpError(502), retry: true },
  { name: "a 503", error: httpError(503), retry: true },
  { name: "a 504", error: httpError(504), retry: true },
  { name: "a 499", error: httpError(499), retry: false },
  { name: "a 4xx", error: httpError(404), retry: false },
  { name: "a body that fails its schema", error: schemaError, retry: false },
  {
    name: "an error body that isn't JSON",
    error: new SyntaxError("Unexpected token"),
    retry: false,
  },
  { name: "an aborted request", error: new DOMException("Aborted", "AbortError"), retry: false },
])("retries $name: $retry", ({ error, retry }) => {
  expect(canRetry(0, error)).toBe(retry);
});

test("stops after three retries", () => {
  const error = httpError(503);
  expect([0, 1, 2, 3].map((failures) => canRetry(failures, error))).toEqual([
    true,
    true,
    true,
    false,
  ]);
});

test("a busy answer that names its wait fails at once, and reads again after that wait", () => {
  const busy = Object.assign(httpError(503), {
    info: { type: "/problems/busy", title: "Busy", status: 503, detail: null, retry_after: 5 },
  });
  expect(canRetry(0, busy)).toBe(false);
  expect(refetchAfterBusy({ state: { status: "error", error: busy, errorUpdateCount: 1 } })).toBe(
    5000,
  );
  expect(
    refetchAfterBusy({ state: { status: "error", error: httpError(502), errorUpdateCount: 1 } }),
  ).toBe(false);
  expect(refetchAfterBusy({ state: { status: "success", error: null, errorUpdateCount: 0 } })).toBe(
    false,
  );
});

test("other retries wait double from 1 s, up to 30 s", () => {
  expect([0, 1, 2, 5].map((failures) => retryDelay(failures))).toEqual([1000, 2000, 4000, 30_000]);
});

afterEach(() => {
  vi.useRealTimers();
});

/** A busy answer that names a wait of 5 s. */
function busyError(): Error {
  return Object.assign(httpError(503), {
    info: { type: "/problems/busy", title: "Busy", status: 503, detail: null, retry_after: 5 },
  });
}

test("a read that stays busy reads again at doubling waits, up to 16 times the answer's", async () => {
  vi.useFakeTimers();
  const fetchedAtMs: number[] = [];
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: canRetry, refetchInterval: refetchAfterBusy } },
  });
  const observer = new QueryObserver(queryClient, {
    queryKey: ["busy"],
    queryFn: () => {
      fetchedAtMs.push(Date.now());
      return Promise.reject(busyError());
    },
  });
  const startMs = Date.now();
  const stop = observer.subscribe(() => undefined);

  await vi.advanceTimersByTimeAsync(400_000);
  stop();

  // 5, 10, 20, 40 and 80 s apart, then 80 s apart.
  expect(fetchedAtMs.map((atMs) => (atMs - startMs) / 1000)).toEqual([
    0, 5, 15, 35, 75, 155, 235, 315, 395,
  ]);
});
