import { queryOptions, skipToken, useQuery, useQueryClient } from "@tanstack/react-query";
import { useEffect } from "react";
import { failureOf, lastGoodTime } from "#/lib/refresh-failure";
import type { Failure, QueryRead } from "#/lib/refresh-failure";
import { rangeSearchValue } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";

interface Breakdown<T> {
  readonly data: T | undefined;
  readonly failure: Failure | null;
  readonly isPending: boolean;
}

/**
 * A rolling refresh gives each dependent read a new exact span. Keep the panel's last
 * complete set together until all its reads catch up, even if one fails. A different
 * range or zone starts fresh. Only the original queries fetch or retry.
 */
export function useBreakdown<T>({
  panel,
  timeWindow,
  timeZone,
  current,
  queries,
}: {
  panel: "token-costs" | "money";
  timeWindow: TimeWindow;
  timeZone: string | undefined;
  current: T | undefined;
  queries: readonly QueryRead[];
}): Breakdown<T> {
  const client = useQueryClient();
  const options = queryOptions<T>({
    queryKey: ["home-breakdown", panel, rangeSearchValue(timeWindow.range), timeZone],
    queryFn: skipToken,
    gcTime: 0,
  });
  const previous = useQuery(options);
  const { queryKey } = options;
  const updatedAt = Math.min(...queries.map((query) => query.dataUpdatedAt));
  useEffect(() => {
    if (current !== undefined && updatedAt > 0) {
      client.setQueryData(queryKey, current, { updatedAt });
    }
  }, [client, current, queryKey, updatedAt]);

  const data = current ?? previous.data;
  const failure = failureOf(queries);
  return {
    data,
    failure:
      failure !== null && current === undefined
        ? { ...failure, lastGoodTime: lastGoodTime(previous) }
        : failure,
    isPending: data === undefined && queries.some((query) => query.status === "pending"),
  };
}
