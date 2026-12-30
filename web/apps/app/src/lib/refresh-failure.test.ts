// @vitest-environment node
import { expect, test, vi } from "vite-plus/test";
import { formatClockTime } from "#/components/charts/format";
import { failureOf, panelState } from "./refresh-failure";
import type { QueryRead } from "./refresh-failure";

const FETCHED_MS = Date.parse("2026-11-05T12:04:00Z");

/** A query in `status`, holding data fetched at `fetchedMs` unless it never loaded. */
function query(
  status: QueryRead["status"],
  { hasData, fetchedMs = FETCHED_MS }: { hasData: boolean; fetchedMs?: number },
): QueryRead {
  return {
    status,
    data: hasData ? {} : undefined,
    error: null,
    failureReason: null,
    dataUpdatedAt: hasData ? fetchedMs : 0,
    refetch: vi.fn<QueryRead["refetch"]>(),
  };
}

test("a failed refresh keeps its data, names when the oldest was fetched and retries the failed queries", () => {
  const failed = query("error", { hasData: true });
  const failedEarlier = query("error", { hasData: true, fetchedMs: FETCHED_MS - 60_000 });
  const loaded = query("success", { hasData: true });
  const failure = failureOf([failed, loaded, failedEarlier]);
  expect(failure).toMatchObject({
    message: "Something went wrong.",
    lastGoodTime: formatClockTime(FETCHED_MS - 60_000),
  });
  failure?.onRetry();
  expect(failed.refetch).toHaveBeenCalledOnce();
  expect(failedEarlier.refetch).toHaveBeenCalledOnce();
  expect(loaded.refetch).not.toHaveBeenCalled();
});

test("the table keeps its rows under a failed refresh, and shows none it never loaded", () => {
  const refresh = failureOf([query("error", { hasData: true })]);
  // The figures name the failure for the page; the table says when its rows are from.
  expect(panelState(refresh, { isPageStale: true })).toEqual({
    status: "stale",
    lastGoodTime: formatClockTime(FETCHED_MS),
  });
  expect(panelState(refresh, { isPageStale: false })).toMatchObject({
    status: "error",
    lastGoodTime: formatClockTime(FETCHED_MS),
  });
  expect(
    panelState(failureOf([query("error", { hasData: false })]), { isPageStale: true }),
  ).toMatchObject({ status: "error", lastGoodTime: null });
});
