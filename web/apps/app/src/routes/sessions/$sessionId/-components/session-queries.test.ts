// @vitest-environment node
import { getGetSessionQueryKey } from "@scry/api/endpoints/sessions/sessions";
import { QueryClient } from "@tanstack/react-query";
import { expect, test, vi } from "vite-plus/test";
import {
  HEADER_PARAMS,
  messagesOptions,
  prefetchSession,
  prefetchSessionHeader,
  timelineOptions,
} from "./session-queries";

const SESSION = "0123456789abcdef0123456789abcdef";

/** The keys `prefetch` starts a fetch of. */
function prefetchedKeys(
  prefetch: (queryClient: QueryClient, sessionId: string) => void,
): unknown[] {
  const queryClient = new QueryClient();
  const query = vi.spyOn(queryClient, "query").mockResolvedValue(undefined);
  prefetch(queryClient, SESSION);
  return query.mock.calls.map(([options]) => options.queryKey);
}

test("a hover starts only the header's read, which holds the tree", () => {
  expect(prefetchedKeys(prefetchSessionHeader)).toEqual([
    getGetSessionQueryKey(SESSION, HEADER_PARAMS),
  ]);
});

test("a navigation starts every read the page shows", () => {
  expect(prefetchedKeys(prefetchSession)).toEqual([
    getGetSessionQueryKey(SESSION, HEADER_PARAMS),
    timelineOptions(SESSION).queryKey,
    messagesOptions(SESSION).queryKey,
  ]);
});

test("without a tab the page previews the conversation and reads full timeline pages", () => {
  expect(messagesOptions(SESSION).initialPageParam).toBe(100);
  expect(timelineOptions(SESSION).initialPageParam).toBe(1000);
});
