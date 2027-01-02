import {
  getListSessionsQueryOptions,
  getSearchQueryOptions,
  getSessionsCsvUrl,
} from "@scry/api/endpoints/sessions/sessions";
import type {
  ListSessionsQueryError,
  ListSessionsQueryResult,
  SearchQueryResult,
} from "@scry/api/endpoints/sessions/sessions";
import { ListSessionsParams, listSessionsParamsLimitMax } from "@scry/api/model";
import { noop } from "@tanstack/react-query";
import type { QueryClient, UseQueryResult } from "@tanstack/react-query";
import { z } from "zod";
import type { SpendBasis } from "#/lib/billing";
import { apiSpan, rangeSpan, windowQueryOptions } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";

// Each key falls back on its own, so a bad one drops only itself, and its validated value replaces
// the raw one the router merges in from the URL.
const facetFiltersSchema = z.object({
  harness: ListSessionsParams.shape.harness.catch(undefined),
  status: ListSessionsParams.shape.status.catch(undefined),
  model: ListSessionsParams.shape.model.catch(undefined),
  cwd: ListSessionsParams.shape.cwd.catch(undefined),
  project: ListSessionsParams.shape.project.catch(undefined),
});

/** A root-session ordering key supported by the server. */
export type SessionSort = NonNullable<z.output<typeof ListSessionsParams>["sort"]>;

/** The list's filters and search, as the page's URL holds them; a malformed one is dropped. */
export const sessionsSearchSchema = facetFiltersSchema.extend({
  tool: ListSessionsParams.shape.tool.catch(undefined),
  /** Words to find in the sessions' messages. */
  q: z.string().optional().catch(undefined),
  search: z.string().trim().optional().catch(undefined),
  sort: ListSessionsParams.shape.sort.catch(undefined),
  direction: ListSessionsParams.shape.direction.catch(undefined),
  running_first: ListSessionsParams.shape.running_first.catch(undefined),
  origin: ListSessionsParams.shape.origin.catch(undefined),
});

/** The list's filters and search. */
export type SessionsSearch = z.output<typeof sessionsSearchSchema>;

/**
 * Facet value sets and an optional tool identity, undefined keeping every value, and the order;
 * `basis` is the top bar's cost basis, set only under the Cost sort, the one it orders.
 */
export interface ListFilters
  extends
    z.output<typeof facetFiltersSchema>,
    Pick<SessionsSearch, "tool" | "search" | "sort" | "direction" | "running_first" | "origin"> {
  basis?: SpendBasis | undefined;
}

/** A set-valued filter represented in the facet rail. */
export type FacetFilterKey = keyof z.output<typeof facetFiltersSchema>;

/** The filters represented in the facet rail. */
export const FACET_FILTER_KEYS = facetFiltersSchema.keyof().options;

/** The list's search beside the top bar's cost basis, which the root route's search holds. */
interface ListSearch extends SessionsSearch, Pick<ListFilters, "basis"> {}

/** The filters `search` holds, as the list takes them, every one named. */
export function listFilters(search: ListSearch): ListFilters {
  // The route's search also holds every other key of the URL, so only these reach a request.
  const {
    harness,
    status,
    model,
    cwd,
    project,
    tool,
    search: text,
    sort,
    direction,
    running_first,
    origin,
    basis,
  } = search;
  return {
    harness,
    status,
    model,
    cwd,
    project,
    tool,
    search: text,
    sort,
    direction,
    running_first,
    origin,
    // Only a cost sort reads the basis, so another sort keeps one key under every basis.
    basis: sort === "cost" ? basis : undefined,
  };
}

/** A read of the list endpoint, as `useQuery` returns it. */
export type ListQuery = UseQueryResult<ListSessionsQueryResult, ListSessionsQueryError>;

/** The list request's filters and order, with the page's own defaults for what the URL leaves out. */
function listParams(filters: ListFilters) {
  return {
    ...filters,
    origin: filters.origin ?? "all",
    sort: filters.sort ?? "started",
    direction: filters.direction ?? "desc",
    running_first: filters.running_first ?? true,
  } as const;
}

/** The URL of every session the list holds over its pages, as CSV, over a range that ends at `nowMs`. */
export function sessionsCsvUrl(
  timeWindow: TimeWindow,
  nowMs: number,
  filters: ListFilters,
): string {
  return getSessionsCsvUrl({
    ...apiSpan(rangeSpan(timeWindow.range, nowMs)),
    ...listParams(filters),
  });
}

/** One page of the root sessions the filters keep, from `pageToken`, or the first page. */
export function sessionPageOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  filters: ListFilters,
  pageToken: string | null,
): ReturnType<typeof getListSessionsQueryOptions<ListSessionsQueryResult>> {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    getListSessionsQueryOptions({
      ...span,
      ...listParams(filters),
      ...(pageToken === null ? {} : { page_token: pageToken }),
    }),
  );
}

/** The range's newest root sessions the filters keep, as many as one read returns, for the start strip. */
export function startsOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  filters: ListFilters,
): ReturnType<typeof getListSessionsQueryOptions<ListSessionsQueryResult>> {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    getListSessionsQueryOptions({
      ...span,
      ...filters,
      origin: filters.origin ?? "all",
      // The strip reads by start, which no cost basis orders, so one cache key serves every basis.
      sort: "started",
      basis: undefined,
      direction: "desc",
      running_first: false,
      // The strip names no session, so it reads no message text.
      first_prompts: false,
      limit: listSessionsParamsLimitMax,
    }),
  );
}

/** One page of the messages in the range that hold every word of `text`: the page `pageToken` names, or the first when it is null. */
export function searchOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  text: string,
  pageToken: string | null,
): ReturnType<typeof getSearchQueryOptions<SearchQueryResult>> {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    getSearchQueryOptions({
      ...span,
      q: text,
      ...(pageToken === null ? {} : { page_token: pageToken }),
    }),
  );
}

/**
 * Starts the list's own reads for `search` over `timeWindow`, without awaiting them: a search's
 * first hits, or the first page and the background runs. A hover on a link to the page starts only
 * these; the start strip's read, the page's costliest, waits for navigation (web/STYLE.md Router 7).
 */
export function prefetchSessions(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  nowMs: number,
  search: SessionsSearch,
): void {
  // A failure shows in the page's own query; the prefetch only starts the fetch.
  if (search.q !== undefined) {
    if (search.q === "") return;
    void queryClient
      .query({ ...searchOptions(timeWindow, nowMs, search.q, null), staleTime: "static" })
      .catch(noop);
    return;
  }
  const filters = listFilters(search);
  const listOptions = [sessionPageOptions(timeWindow, nowMs, filters, null)];
  for (const options of listOptions) {
    void queryClient.query({ ...options, staleTime: "static" }).catch(noop);
  }
}

/**
 * Starts the start strip's read for `search` over `timeWindow`, without awaiting it, so the fetch
 * starts on navigation (web/STYLE.md Router 7); a search shows no strip, so it starts nothing.
 */
export function prefetchSessionStarts(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  nowMs: number,
  search: SessionsSearch,
): void {
  if (search.q !== undefined) return;
  // A failure shows in the strip; the prefetch only starts the fetch.
  void queryClient
    .query({ ...startsOptions(timeWindow, nowMs, listFilters(search)), staleTime: "static" })
    .catch(noop);
}
