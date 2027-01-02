import {
  callRequest,
  getCallRequestQueryKey,
  getGetSessionQueryOptions,
  getMessagesQueryKey,
  getTimelineQueryKey,
  messages,
  timeline,
} from "@scry/api/endpoints/sessions/sessions";
import type {
  CallRequestQueryError,
  CallRequestQueryResult,
  MessagesQueryError,
  MessagesQueryResult,
  TimelineQueryError,
  TimelineQueryResult,
  TurnCostsQueryError,
  TurnCostsQueryResult,
} from "@scry/api/endpoints/sessions/sessions";
import type {
  CallRequestParams,
  GetSessionParams,
  SessionDetailOutput,
  SessionTreeOutput,
} from "@scry/api/model";
import { infiniteQueryOptions, noop, queryOptions } from "@tanstack/react-query";
import type {
  InfiniteData,
  QueryClient,
  UseInfiniteQueryResult,
  UseQueryResult,
} from "@tanstack/react-query";
import { useEffect } from "react";
import { z } from "zod";
import type { PanelState } from "#/components/ui/panel";
import { failedPanel } from "#/lib/refresh-failure";

/**
 * The session page's header read's parameters: the session with the tree it belongs to, which the
 * header bar and the Tree tab show. Every read of the header the page shares uses them, so they
 * share one query.
 */
export const HEADER_PARAMS = { include_tree: true } as const satisfies GetSessionParams;

/** The tree a header read with {@link HEADER_PARAMS} answers; throws when it answered none. */
export function rootTree(detail: SessionDetailOutput): SessionTreeOutput {
  if (detail.root_tree === null) {
    throw new Error(`cannot read the tree of session ${detail.session.id}`);
  }
  return detail.root_tree;
}

/** The session page's tabs, in the order the tab bar shows them. */
export const SESSION_TABS = [
  "conversation",
  "timeline",
  "flame",
  "tail",
  "statistics",
  "cost",
  "tree",
] as const;

/** One of the session page's tabs. */
export type SessionTab = (typeof SESSION_TABS)[number];

/** The session page's URL search. A missing or malformed tab opens the conversation. */
export const sessionSearchSchema = z.object({
  tab: z.enum(SESSION_TABS).optional().catch(undefined),
});

type SessionSearch = z.output<typeof sessionSearchSchema>;

/** The tab to display and prefetch for a validated session URL. */
export function sessionTab({ tab }: SessionSearch): SessionTab {
  return tab ?? "conversation";
}

// Only a tab that draws partial results benefits from a short first page.
const PREVIEW_LIMIT = 100;
const PAGE_LIMIT = 1000;

// The first page carries its size. Subsequent pages carry the server's continuation token.
type SessionPageParam = typeof PREVIEW_LIMIT | typeof PAGE_LIMIT | string;

/** A page of a list the API answers in pages chained by `next_page_token`. */
interface ItemPage {
  readonly data: { readonly items: readonly unknown[]; readonly next_page_token: string | null };
}

/** The items of the pages read so far, in page order. */
function everyItem<TItem>(
  read: InfiniteData<{ readonly data: { readonly items: TItem[] } }>,
): TItem[] {
  return read.pages.flatMap((page) => page.data.items);
}

function pageParams(page: SessionPageParam): { limit: number; page_token?: string } {
  return typeof page === "number" ? { limit: page } : { limit: PAGE_LIMIT, page_token: page };
}

/** The options of a list read a page at a time, whose answer is the items of the pages read so far. */
type PagedListOptions<TPage extends ItemPage, TError> = ReturnType<
  typeof infiniteQueryOptions<
    TPage,
    TError,
    TPage["data"]["items"],
    readonly unknown[],
    SessionPageParam
  >
>;

/**
 * Every step of `sessionId`'s timeline, by start, read a page at a time: the answer holds the
 * steps of the pages read so far, and `useEveryPage` reads the rest behind the first. The key is
 * the generated one with a `"pages"` segment after it. Tabs share the whole list, including
 * the first page size chosen when the list opened.
 */
export function timelineOptions(
  sessionId: string,
  search: SessionSearch = {},
): PagedListOptions<TimelineQueryResult, TimelineQueryError> {
  const tab = sessionTab(search);
  return infiniteQueryOptions<
    TimelineQueryResult,
    TimelineQueryError,
    TimelineQueryResult["data"]["items"],
    readonly unknown[],
    SessionPageParam
  >({
    queryKey: [...getTimelineQueryKey(sessionId), "pages"],
    queryFn: ({ pageParam, signal }) => timeline(sessionId, pageParams(pageParam), { signal }),
    initialPageParam: tab === "timeline" || tab === "flame" ? PREVIEW_LIMIT : PAGE_LIMIT,
    getNextPageParam: (page) => page.data.next_page_token,
    select: everyItem,
  });
}

/** Every message of `sessionId`, in thread order, read as `timelineOptions` reads steps. */
export function messagesOptions(
  sessionId: string,
  search: SessionSearch = {},
): PagedListOptions<MessagesQueryResult, MessagesQueryError> {
  return infiniteQueryOptions<
    MessagesQueryResult,
    MessagesQueryError,
    MessagesQueryResult["data"]["items"],
    readonly unknown[],
    SessionPageParam
  >({
    queryKey: [...getMessagesQueryKey(sessionId), "pages"],
    queryFn: ({ pageParam, signal }) => messages(sessionId, pageParams(pageParam), { signal }),
    initialPageParam: sessionTab(search) === "conversation" ? PREVIEW_LIMIT : PAGE_LIMIT,
    getNextPageParam: (page) => page.data.next_page_token,
    select: everyItem,
  });
}

/** The position before the messages a large first page read beyond the preview, if any. */
export function expandedTranscriptFrom(read: InfiniteData<MessagesQueryResult>): string | null {
  const first = read.pages[0]?.data.items;
  if (read.pageParams[0] !== PAGE_LIMIT || first === undefined || first.length <= PREVIEW_LIMIT) {
    return null;
  }
  return first[PREVIEW_LIMIT - 1]?.position ?? null;
}

/**
 * The parameters of the read of a model call's request that brings its size and head (its system
 * prompt, tools and settings): the first page, at one message, the fewest a page holds, since
 * `requestMessagesOptions` reads its messages.
 */
export const REQUEST_HEAD_PARAMS = { limit: 1 } as const satisfies CallRequestParams;

// The most messages of a request one page of `requestMessagesOptions` reads: the API's default.
const REQUEST_PAGE_LIMIT = 50;

/** A page of a model call's request that Claude Code recorded. */
type RecordedCallRequestPage = Extract<CallRequestQueryResult["data"], { status: "recorded" }>;

/** The page of a recorded request that starts at message 0, which carries the request's head. */
export type FirstCallRequestPage = Extract<RecordedCallRequestPage, { head: unknown }>;

/** A page of a recorded request as `requestMessagesOptions` reads it. */
interface RecordedCallRequestRead {
  readonly data: RecordedCallRequestPage;
}

/**
 * The messages of model call `callId`'s request from index `start` up to `end`, read a page at a
 * time from `start`, the last page ending at `end`: the answer holds the messages of the pages read
 * so far, in order, and `fetchNextPage` reads the next. The key is the generated one of a read of
 * the range, with a `"pages"` segment after it, as `timelineOptions` keys its pages.
 */
export function requestMessagesOptions(
  sessionId: string,
  callId: string,
  { start, end }: { start: number; end: number },
): ReturnType<
  typeof infiniteQueryOptions<
    RecordedCallRequestRead,
    CallRequestQueryError,
    RecordedCallRequestPage["items"],
    readonly unknown[],
    number
  >
> {
  return infiniteQueryOptions<
    RecordedCallRequestRead,
    CallRequestQueryError,
    RecordedCallRequestPage["items"],
    readonly unknown[],
    number
  >({
    queryKey: [
      ...getCallRequestQueryKey(sessionId, callId, { start, limit: end - start }),
      "pages",
    ],
    queryFn: async ({ pageParam, signal }) => {
      const limit = Math.min(REQUEST_PAGE_LIMIT, end - pageParam);
      const page = await callRequest(sessionId, callId, { start: pageParam, limit }, { signal });
      if (page.data.status !== "recorded") {
        throw new Error(`cannot read message ${String(pageParam)} of an unrecorded request`);
      }
      return { data: page.data };
    },
    initialPageParam: start,
    getNextPageParam: ({ data }) =>
      data.next_start !== null && data.next_start < end ? data.next_start : undefined,
    select: everyItem,
  });
}

/**
 * `read`'s pages with every message after `from` replaced by `page`, the messages after `from`:
 * the page holding the first message after it keeps those before, takes `page`'s messages and its
 * next page token, and the pages after it go. With no message after `from`, the last page takes
 * them.
 */
function splicedTranscript(
  read: InfiniteData<MessagesQueryResult>,
  from: string,
  page: MessagesQueryResult,
): InfiniteData<MessagesQueryResult> {
  // Positions sort as strings in thread order, so the held messages after `from` are a suffix.
  const firstChanged = read.pages.findIndex((held) =>
    held.data.items.some((message) => message.position > from),
  );
  const index = firstChanged === -1 ? read.pages.length - 1 : firstChanged;
  const cut = read.pages[index];
  if (cut === undefined) throw new Error("cannot splice messages into a transcript of no page");
  const kept = cut.data.items.filter((message) => message.position <= from);
  return {
    pages: [
      ...read.pages.slice(0, index),
      { ...cut, data: { ...page.data, items: [...kept, ...page.data.items] } },
    ],
    pageParams: read.pageParams.slice(0, index + 1),
  };
}

/**
 * The read of `sessionId`'s transcript from the place `from()` names, a `position` or a live
 * feed's transcript `from`, which writes the messages after it over those `messagesOptions`' list
 * holds; its answer is the page read, or null, with no request, when `from()` names no place or
 * the list's own read brings the messages. A message a normalize pass adds or rewrites then shows
 * without reading every page again. It answers null, writing nothing, too when the list was read
 * again while it read. An answer that names a next page leaves the list one for `useEveryPage` to
 * read. The key is the list's with a `"changed"` segment after it.
 */
export function changedMessagesOptions(
  sessionId: string,
  from: () => string | null,
): ReturnType<
  typeof queryOptions<
    MessagesQueryResult | null,
    MessagesQueryError,
    MessagesQueryResult | null,
    readonly unknown[]
  >
> {
  return queryOptions<MessagesQueryResult | null, MessagesQueryError, MessagesQueryResult | null>({
    queryKey: [...messagesOptions(sessionId).queryKey, "changed"],
    queryFn: async ({ client, signal }) => {
      const start = from();
      if (start === null) return null;
      const listKey = messagesOptions(sessionId).queryKey;
      const list = client.getQueryState(listKey);
      // The list's own read brings the messages: one under way, one with pages left to read, or
      // the retry of one that failed, whose failure stays on screen until then.
      const doesListBringMessages =
        list?.status === "error" ||
        client.isFetching({ queryKey: listKey, exact: true }) > 0 ||
        list?.data?.pages.at(-1)?.data.next_page_token != null;
      if (list?.data === undefined || doesListBringMessages) return null;
      const read = list.data;
      const page = await messages(sessionId, pageParams(start), { signal });
      // A read of the list that finished or failed meanwhile holds its own pages, or its failure.
      const latest = client.getQueryState(listKey);
      if (latest?.status !== "success" || latest.dataUpdateCount !== list.dataUpdateCount) {
        return null;
      }
      client.setQueryData(listKey, splicedTranscript(read, start, page));
      return page;
    },
  });
}

/** What `useEveryPage` reads of a list's read. */
type PagedRead = Pick<
  UseInfiniteQueryResult<unknown, unknown>,
  "data" | "hasNextPage" | "isFetching" | "isError" | "fetchNextPage"
>;

/**
 * Reads a list's pages after the first, one after another in order, so each shows as it arrives.
 * A failed page stops the reading; it shows in the list's error, whose retry reads every page again.
 */
export function useEveryPage({
  data,
  hasNextPage,
  isFetching,
  isError,
  fetchNextPage,
}: PagedRead): void {
  // Watch each page's data because a fast fetch can start and finish between renders.
  useEffect(() => {
    if (data === undefined || !hasNextPage || isFetching || isError) return;
    // A failure shows in the list's own error.
    void fetchNextPage();
  }, [data, hasNextPage, isFetching, isError, fetchNextPage]);
}

/** Whether `list` still reads pages after those it holds: one remains, and none has failed. */
export function isReadingMorePages(
  list: Pick<UseInfiniteQueryResult<unknown, unknown>, "hasNextPage" | "isError">,
): boolean {
  return list.hasNextPage && !list.isError;
}

/** The read of a session's timeline, a page at a time; its data is the steps read so far. */
export type TimelineQuery = UseInfiniteQueryResult<
  TimelineQueryResult["data"]["items"],
  TimelineQueryError
>;

/** The read of the transcript's messages a normalize pass changed (`changedMessagesOptions`). */
export type ChangedMessagesQuery = UseQueryResult<MessagesQueryResult | null, MessagesQueryError>;

/** The state of a panel drawn from the session's timeline: the timeline's and the statistics'. */
export function timelineState(query: TimelineQuery): PanelState {
  switch (query.status) {
    case "pending":
      return { status: "pending" };
    case "error":
      return failedPanel(query);
    case "success":
      return query.data.length === 0
        ? { status: "empty", message: "No steps recorded for this session" }
        : { status: "success" };
    default: {
      const unknown: never = query;
      throw new Error(`cannot show timeline query ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * Every step of the timeline once every page is read, else undefined: figures over part of the
 * steps would mislead, so Statistics, Tokens and cost and the tail wait for the last page.
 */
export function wholeTimelineSteps(
  query: TimelineQuery,
): TimelineQueryResult["data"]["items"] | undefined {
  return query.hasNextPage ? undefined : query.data;
}

/**
 * The state of a panel drawn from every step of the timeline: pending while it reads more pages,
 * and a failed page's error without the figures of the pages before it.
 */
export function wholeTimelineState(query: TimelineQuery): PanelState {
  if (isReadingMorePages(query)) return { status: "pending" };
  const state = timelineState(query);
  return state.status === "error" && query.hasNextPage ? { ...state, lastGoodTime: null } : state;
}

/** The existing generated whole-lifetime reader's state, independent of timeline pagination. */
export type TurnCostsQuery = UseQueryResult<TurnCostsQueryResult, TurnCostsQueryError>;

/** Keeps a failed refresh visible beside the last good stored allocation. */
export function turnCostsState(query: TurnCostsQuery): PanelState {
  const status = query.status;
  switch (status) {
    case "pending":
      return { status: "pending" };
    case "error":
      return failedPanel(query);
    case "success":
      return { status: "success" };
    default: {
      const unexpected: never = status;
      throw new Error(`unknown turn-cost query status: ${String(unexpected)}`);
    }
  }
}

/** A session's whole id, as the API sends it and every link of the app's holds it. */
const WHOLE_ID = /^[\da-f]{32}$/;

/**
 * The whole id of the session an address names by its agent's own id or by the start of either, so
 * the page's reads, links and live feed go by one id. An id that names no session, or several,
 * comes back as it is: the page's own read says why.
 */
export async function fetchNamedSessionId(queryClient: QueryClient, name: string): Promise<string> {
  if (WHOLE_ID.test(name)) return name;
  const options = { ...getGetSessionQueryOptions(name), staleTime: "static" as const };
  const detail = await queryClient.query(options).catch(() => null);
  return detail?.data.session.id ?? name;
}

/**
 * Starts the session page's header read, which holds its tree, without awaiting it: what a hover
 * on a link to the page prefetches. The timeline and messages are the page's costliest reads,
 * which a hover that never navigates would waste (web/STYLE.md Router 7).
 */
export function prefetchSessionHeader(queryClient: QueryClient, sessionId: string): void {
  // A failure shows in the page's own query; the prefetch only starts the fetch.
  void queryClient
    .query({ ...getGetSessionQueryOptions(sessionId, HEADER_PARAMS), staleTime: "static" })
    .catch(noop);
}

/**
 * Starts every query the session page reads, without awaiting them, so the fetches start on
 * navigation (web/STYLE.md Router 7); of the timeline and messages, their first page.
 */
export function prefetchSession(
  queryClient: QueryClient,
  sessionId: string,
  search: SessionSearch = {},
): void {
  prefetchSessionHeader(queryClient, sessionId);
  // A failure shows in the page's own query; the prefetch only starts the fetch.
  void queryClient
    .infiniteQuery({ ...timelineOptions(sessionId, search), staleTime: "static" })
    .catch(noop);
  void queryClient
    .infiniteQuery({ ...messagesOptions(sessionId, search), staleTime: "static" })
    .catch(noop);
}
