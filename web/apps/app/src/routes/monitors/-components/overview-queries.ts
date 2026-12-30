import {
  getListChangesQueryKey,
  getListMatchesQueryKey,
  getListRunsQueryKey,
  listChanges,
  listMatches,
  listRuns,
} from "@scry/api/endpoints/monitors/monitors";
import { infiniteQueryOptions } from "@tanstack/react-query";
import type { InfiniteData, QueryKey } from "@tanstack/react-query";

type OverviewPagesOptions<TPage, TKey extends QueryKey> = ReturnType<
  typeof infiniteQueryOptions<TPage, Error, InfiniteData<TPage, string>, [...TKey, "pages"], string>
>;

/** How often an overview's run and change lists read their newest page again. */
const OVERVIEW_REFRESH_MS = 30_000;

/**
 * A paged list's `refetchInterval`: a refetch reads every page the list holds, so only a list of
 * its newest page polls, and one grown with Load more stays as loaded.
 */
function newestPageInterval(query: {
  readonly state: { readonly data: { readonly pages: readonly unknown[] } | undefined };
}): number | false {
  return (query.state.data?.pages.length ?? 0) > 1 ? false : OVERVIEW_REFRESH_MS;
}

/** Which page of a monitor's paged list to read: the first when `page_token` is missing. */
interface PageTokenParam {
  page_token?: string;
}

/**
 * A monitor's paged list read by `fetchPage`, cached under `key` and its own `"pages"` segment,
 * beneath the generated one-page read's key.
 */
function pagedListOptions<
  TPage extends { data: { next_page_token: string | null } },
  TKey extends QueryKey,
>(
  key: TKey,
  fetchPage: (page: PageTokenParam, options: { signal: AbortSignal }) => Promise<TPage>,
): OverviewPagesOptions<TPage, TKey> {
  return infiniteQueryOptions({
    queryKey: [...key, "pages"],
    initialPageParam: "",
    queryFn: ({ pageParam, signal }) =>
      fetchPage(pageParam === "" ? {} : { page_token: pageParam }, { signal }),
    getNextPageParam: (last) => last.data.next_page_token,
    refetchInterval: newestPageInterval,
  });
}

/** How many runs or changes a page reads. */
const LIST_PAGE_LIMIT = 1000;

/** Run pages have their own cache, apart from generated one-page reads and every other monitor. */
export function overviewRunsOptions(monitorId: string) {
  return pagedListOptions(getListRunsQueryKey(monitorId), (page, options) =>
    listRuns(monitorId, { limit: LIST_PAGE_LIMIT, ...page }, options),
  );
}

/** Change pages stay separate from generated one-page reads and from every other monitor. */
export function overviewChangesOptions(monitorId: string) {
  return pagedListOptions(getListChangesQueryKey(monitorId), (page, options) =>
    listChanges(monitorId, { limit: LIST_PAGE_LIMIT, ...page }, options),
  );
}

/** How many monitor match runs a page reads, each with up to `rows_kept_max` rows. */
const MATCH_PAGE_LIMIT = 20;

/** Monitor match runs, a page at a time, under the generated read's key and a `"pages"` segment. */
export function overviewMatchesOptions(monitorId: string) {
  const params = { limit: MATCH_PAGE_LIMIT };
  return pagedListOptions(getListMatchesQueryKey(monitorId, params), (page, options) =>
    listMatches(monitorId, { ...params, ...page }, options),
  );
}
