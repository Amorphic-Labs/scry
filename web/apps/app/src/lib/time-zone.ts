import { getListMetricsQueryOptions, listMetrics } from "@scry/api/endpoints/metrics/metrics";
import type { listMetricsResponseSuccess } from "@scry/api/endpoints/metrics/metrics";
import { noop, useQuery } from "@tanstack/react-query";
import type { QueryClient, UseQueryResult } from "@tanstack/react-query";
import { useSearch } from "@tanstack/react-router";
import { REFRESH_ON_ERROR } from "./slow-read";

/**
 * The time zone a metric query names: the first of `preferred`, such as the reader's pick and the
 * browser's zone, that the install lists in `timeZones`, else the install's first, so a query never
 * names a zone the install doesn't offer. Throws on an empty list, which the API never sends.
 */
export function metricTimeZone(timeZones: readonly string[], preferred: readonly string[]): string {
  const zone = preferred.find((candidate) => timeZones.includes(candidate)) ?? timeZones[0];
  // The server's zone list is never empty (`TimeZones` in crates/server/src/metrics.rs).
  if (zone === undefined) throw new Error("cannot pick a metric time zone from an empty list");
  return zone;
}

/** How long a fetch of the zone list may take before it fails. */
const ZONE_LIST_TIMEOUT_MS = 30_000;

function selectTimeZones(response: listMetricsResponseSuccess): string[] {
  return response.data.time_zones;
}

/**
 * Charts and monitors share one registry. Its metrics and zones change on a server restart.
 * Let the request finish across a gap between readers, with its own timeout. Reading Query's
 * abort signal in any subscriber would let it cancel the fetch a loader is awaiting.
 */
export const METRIC_REGISTRY = {
  query: {
    queryFn: () => listMetrics({ signal: AbortSignal.timeout(ZONE_LIST_TIMEOUT_MS) }),
    staleTime: Infinity,
    // A loader can fail before the first render. Mounting readers must not each retry it.
    retryOnMount: false,
    meta: REFRESH_ON_ERROR,
  },
} as const;

/** Start the registry read for a monitor page. A failure shows where the units are used. */
export function prefetchMetricRegistry(client: QueryClient): void {
  void client
    .query({ ...getListMetricsQueryOptions(METRIC_REGISTRY), staleTime: "static" })
    .catch(noop);
}

/** The zones the install's metric queries may name. */
export function metricTimeZonesOptions(): ReturnType<typeof getListMetricsQueryOptions<string[]>> {
  return getListMetricsQueryOptions({
    query: { ...METRIC_REGISTRY.query, select: selectTimeZones },
  });
}

/** The browser's own time zone, as the reader's machine sets it. */
export function browserTimeZone(): string {
  return new Intl.DateTimeFormat().resolvedOptions().timeZone;
}

/**
 * The zone a metric query names when the reader picks none: the browser's zone when the install
 * lists it in `timeZones`, else the install's first.
 */
export function defaultMetricTimeZone(timeZones: readonly string[]): string {
  return metricTimeZone(timeZones, [browserTimeZone()]);
}

/**
 * The zone a metric query names, of the install's `timeZones`, given the reader's `zone` pick in the
 * URL, if any: the pick, then the browser's zone, as `metricTimeZone` prefers them.
 */
function searchTimeZone(timeZones: readonly string[], zone: string | undefined): string {
  return metricTimeZone(
    timeZones,
    zone === undefined ? [browserTimeZone()] : [zone, browserTimeZone()],
  );
}

/**
 * The zone a metric query names, for a loader given the reader's `zone` pick in the URL, if any: the
 * pick, then the browser's zone, when the install lists them, else the install's first. Reads the
 * install's zones from the cache, fetching them once; rejects when that fetch fails.
 */
export async function loadMetricTimeZone(
  queryClient: QueryClient,
  zone: string | undefined,
): Promise<string> {
  const timeZones = await queryClient.query({ ...metricTimeZonesOptions(), staleTime: "static" });
  return searchTimeZone(timeZones, zone);
}

/**
 * The zone a metric query names, as `loadMetricTimeZone` picks it from the URL; undefined until the
 * install's zones load. When their read fails, the reader's pick if the browser knows that zone, else
 * the browser's zone, so each zone-keyed panel reads and shows its own state instead of waiting for
 * ever.
 */
export function useMetricTimeZone(): string | undefined {
  return useMetricTimeZoneRead({ isEnabled: true }).timeZone;
}

/**
 * Starts a page's zone-keyed reads once the install's zones load, without holding the page: it
 * renders at once, and each zone-keyed panel waits, or fails, in its place (web/DESIGN.md "States").
 */
export function prefetchZoned(
  queryClient: QueryClient,
  zone: string | undefined,
  prefetch: (timeZone: string) => void,
): void {
  // On failure, readers fall back to a known zone (useMetricTimeZoneRead).
  loadMetricTimeZone(queryClient, zone).then(prefetch, () => undefined);
}

/**
 * A dashboard can start its totals before the install's zones arrive. Once they're cached,
 * build the whole page's query keys just once, with the zone, even on a hover.
 */
export function prefetchPageMetrics(
  queryClient: QueryClient,
  zone: string | undefined,
  prefetch: (timeZone: string | null) => void,
): void {
  if (queryClient.getQueryData(metricTimeZonesOptions().queryKey) === undefined) prefetch(null);
  prefetchZoned(queryClient, zone, prefetch);
}

/** A metric query's zone and the read of the install's zones it came from. */
interface MetricTimeZoneRead {
  /** The zone, undefined until the read of the install's zones settles. */
  readonly timeZone: string | undefined;
  readonly read: UseQueryResult<string[]>;
}

/** The selected zone and the list behind it. The picker stays mounted on pages that hide it. */
export function useMetricTimeZoneRead({ isEnabled }: { isEnabled: boolean }): MetricTimeZoneRead {
  const { zone } = useSearch({ from: "__root__" });
  const read = useQuery({ ...metricTimeZonesOptions(), enabled: isEnabled });
  let timeZone: string | undefined;
  if (read.data !== undefined) timeZone = searchTimeZone(read.data, zone);
  else if (read.status === "error") {
    timeZone = zone !== undefined && isKnownTimeZone(zone) ? zone : browserTimeZone();
  }
  return { timeZone, read };
}

/** Whether this browser can format times in `zone`, which the URL may name unchecked. */
function isKnownTimeZone(zone: string): boolean {
  try {
    // A zone the browser doesn't know throws a RangeError.
    Intl.DateTimeFormat("en-US", { timeZone: zone });
    return true;
  } catch {
    return false;
  }
}
