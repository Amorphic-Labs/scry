import { QueryClient, noop } from "@tanstack/react-query";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { NetworkError, REQUEST_TIMEOUT_MS } from "./fetch.ts";
import {
  getListMetricsQueryOptions,
  getListMetricsUrl,
  listMetrics,
} from "./generated/endpoints/metrics/metrics.ts";

const server = setupServer();
let requestCount = 0;

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  server.resetHandlers();
  vi.restoreAllMocks();
  requestCount = 0;
});
afterAll(() => {
  server.close();
});

/** A server that never answers the metrics list. */
function hang() {
  server.use(
    http.get(`*${getListMetricsUrl()}`, () => {
      requestCount += 1;
      return new Promise<never>(noop);
    }),
  );
}

/** Stands in for each request's timeout, which `fire` ends at once, so no test waits it out. */
function controlTimeout() {
  const controller = new AbortController();
  const timeout = vi.spyOn(AbortSignal, "timeout").mockReturnValue(controller.signal);
  return {
    timeout,
    fire: async () => {
      await vi.waitFor(() => {
        expect(requestCount).toBe(1);
      });
      controller.abort(new DOMException("signal timed out", "TimeoutError"));
    },
  };
}

test("a query the server never answers fails when its timeout ends", async () => {
  hang();
  const { timeout, fire } = controlTimeout();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  // The query passes its own signal, which the timeout joins.
  const read = queryClient.query(getListMetricsQueryOptions());
  await fire();
  await expect(read).rejects.toMatchObject({ name: "TimeoutError" });
  expect(timeout).toHaveBeenCalledWith(REQUEST_TIMEOUT_MS);
});

test("a request without a caller's signal times out too", async () => {
  hang();
  const { fire } = controlTimeout();
  const request = listMetrics();
  await fire();
  await expect(request).rejects.toMatchObject({ name: "TimeoutError" });
});

test("a request the caller cancels fails before its timeout", async () => {
  hang();
  controlTimeout();
  const caller = new AbortController();
  const request = listMetrics({ signal: caller.signal });
  await vi.waitFor(() => {
    expect(requestCount).toBe(1);
  });
  caller.abort();
  await expect(request).rejects.toMatchObject({ name: "AbortError" });
});

test("a failed request keeps its status and problem", async () => {
  const problem = { type: "/problems/busy", title: "Busy", status: 503, detail: null };
  server.use(
    http.get(`*${getListMetricsUrl()}`, () => HttpResponse.json(problem, { status: 503 })),
  );
  await expect(listMetrics()).rejects.toMatchObject({ status: 503, info: problem });
});

// Browsers and Node reject with a `TypeError` here (Chromium's "Failed to fetch", Node's "terminated"
// for a cut body); the test environment's fetch and `Response` name it otherwise, so both stand in.
test.each([
  {
    name: "a refused connection",
    answer: () => Promise.reject(new TypeError("Failed to fetch")),
  },
  {
    name: "a body cut off midway",
    answer: () =>
      Promise.resolve(
        Object.assign(new Response(""), {
          text: () => Promise.reject(new TypeError("terminated")),
        }),
      ),
  },
])("$name rejects as a lost connection", async ({ answer }) => {
  vi.spyOn(globalThis, "fetch").mockImplementation(answer);
  await expect(listMetrics()).rejects.toBeInstanceOf(NetworkError);
});
