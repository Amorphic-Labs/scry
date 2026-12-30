import { getHistoryImportQueryOptions } from "@scry/api/endpoints/pipeline/pipeline";
import { noop, useQuery } from "@tanstack/react-query";
import type { QueryClient } from "@tanstack/react-query";

/** Starts the read of a history import's progress, without awaiting it (web/STYLE.md Router 7). */
export function prefetchHistoryImport(queryClient: QueryClient): void {
  // A page whose read fails shows no notice; the prefetch only starts the fetch.
  void queryClient.query({ ...getHistoryImportQueryOptions(), staleTime: "static" }).catch(noop);
}

/**
 * What an empty panel says while old sessions are still being imported, in place of its own
 * message, which would tell the reader there is nothing to find; null otherwise.
 */
export function useImportingMessage(): string | null {
  const { data } = useQuery(getHistoryImportQueryOptions());
  return data?.data.is_importing === true
    ? "Still importing your history; more may appear here."
    : null;
}
