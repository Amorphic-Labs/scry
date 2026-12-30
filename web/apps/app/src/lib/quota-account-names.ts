import { useRouteHint } from "@scry/api/endpoints/quota/quota";
import { accountDisplayNames, NO_ACCOUNT_NAMES } from "./group-label";
import type { AccountDisplayNames } from "./group-label";
import { MINUTE_MS } from "./time-range";

/**
 * Resolves `(harness, account)` pairs to email display names from the shared quota route-hint
 * cache (`getRouteHintQueryKey()`). Fetches only while `isEnabled` is true (a rendered group
 * carries both `harness` and `account`), and returns an empty lookup while loading, unavailable,
 * or unneeded so callers fall back to short account identifiers.
 */
export function useQuotaAccountNames({ isEnabled }: { isEnabled: boolean }): AccountDisplayNames {
  const routeHint = useRouteHint(undefined, {
    query: {
      enabled: isEnabled,
      // Account emails change rarely; reuse recent Home and Usage reads instead of refetching.
      staleTime: 5 * MINUTE_MS,
    },
  });
  if (!isEnabled) return NO_ACCOUNT_NAMES;
  return accountDisplayNames(routeHint.data?.data);
}
