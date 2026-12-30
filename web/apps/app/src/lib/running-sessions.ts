import { getListSessionsQueryOptions } from "@scry/api/endpoints/sessions/sessions";
import type { ListSessionsQueryResult } from "@scry/api/endpoints/sessions/sessions";
import { DEFAULT_WINDOW, windowQueryOptions } from "#/lib/time-range";

/**
 * The Sessions page's first read under its default window and filters, running sessions first.
 * Every count of the sessions running now reads it, so the counts agree and share one request.
 */
export function runningSessionsOptions(): ReturnType<
  typeof getListSessionsQueryOptions<ListSessionsQueryResult>
> {
  // The window is relative: its span resolves when each fetch runs, so no clock is read here.
  return windowQueryOptions(DEFAULT_WINDOW, 0, (span) =>
    getListSessionsQueryOptions({
      ...span,
      origin: "all",
      sort: "started",
      direction: "desc",
      running_first: true,
    }),
  );
}

/**
 * How many sessions run now, as `page` counts them: it lists running sessions first, so it holds
 * them all unless every row on it runs and more pages follow, which a "+" marks.
 */
export function runningCountText(page: ListSessionsQueryResult["data"]): string {
  const count = page.items.filter((row) => row.session.is_running).length;
  const isPartial = count > 0 && count === page.items.length && page.next_page_token !== null;
  return `${count.toLocaleString()}${isPartial ? "+" : ""}`;
}
