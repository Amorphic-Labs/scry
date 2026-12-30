import { getChangeMarkersQueryOptions } from "@scry/api/endpoints/changes/changes";
import type { ChangeMarkersQueryResult } from "@scry/api/endpoints/changes/changes";
import type { ChangeMarkerOutput } from "@scry/api/model";
import { noop, useQuery } from "@tanstack/react-query";
import type { QueryClient } from "@tanstack/react-query";
import type { NamedChartEvent } from "#/components/charts/options";
import { harnessName } from "./harness";
import type { Harness } from "./harness";
import { modelName } from "./model-name";
import { failureOf } from "./refresh-failure";
import type { Failure, QueryRead } from "./refresh-failure";
import { windowQueryOptions } from "./time-range";
import type { TimeWindow } from "./time-range";

type ChangeMarkersOptions = ReturnType<
  typeof getChangeMarkersQueryOptions<ChangeMarkersQueryResult>
>;

/** Which harness's change markers a chart reads; every harness's without `harness`. */
interface ChangeMarkersScope {
  readonly harness?: Harness | undefined;
}

/** The harness versions and models hosts switched to over the window's range. */
function changeMarkersOptions(
  timeWindow: TimeWindow,
  nowMs: number,
  { harness }: ChangeMarkersScope,
): ChangeMarkersOptions {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    getChangeMarkersQueryOptions<ChangeMarkersQueryResult>({
      ...span,
      ...(harness === undefined ? {} : { harness }),
    }),
  );
}

/** Starts the window's change markers' read without awaiting it (web/STYLE.md Router 7). */
export function prefetchChangeMarkers(
  queryClient: QueryClient,
  timeWindow: TimeWindow,
  nowMs: number,
  scope: ChangeMarkersScope,
): void {
  // A failure shows in the hero's title row (useChangeMarks); the prefetch only starts the fetch.
  void queryClient
    .query({ ...changeMarkersOptions(timeWindow, nowMs, scope), staleTime: "static" })
    .catch(noop);
}

/**
 * Each change marker as a chart's named event mark: "Codex 0.172.0" or "Sonnet 5.5", with the
 * version it replaced and the hosts it reached under it.
 */
export function changeEvents(markers: readonly ChangeMarkerOutput[]): NamedChartEvent[] {
  return markers.map(({ at, harness, change, hosts }) => {
    const [onlyHost] = hosts;
    const reach =
      hosts.length === 1 && onlyHost !== undefined
        ? (onlyHost.name ?? "an unnamed host")
        : `${hosts.length} hosts`;
    switch (change.kind) {
      case "harness_version":
        return {
          timeMs: Date.parse(at),
          label: `${harnessName(harness)} ${change.version}`,
          detail: `From ${change.previous}, on ${reach}`,
        };
      case "model":
        return {
          timeMs: Date.parse(at),
          label: modelName(change.model),
          detail: `${harnessName(harness)}'s first calls, on ${reach}`,
        };
      default: {
        const unknown: never = change;
        throw new Error(`cannot mark a change of kind ${JSON.stringify(unknown)}`);
      }
    }
  });
}

/**
 * Why a chart's change marks are incomplete: their first read failed, or the range held more than
 * the `markedCount` it marks.
 */
export type ChangeMarksCaveat =
  | { readonly status: "failed"; readonly failure: Failure }
  | { readonly status: "truncated"; readonly markedCount: number };

/** A hero chart's change marks over the window, and why they are incomplete, when they are. */
export interface ChangeMarks {
  readonly events: readonly NamedChartEvent[];
  readonly caveat: ChangeMarksCaveat | null;
}

/** What the marks read of their query: its state and its data, once a read loaded. */
interface ChangeMarkersRead extends Omit<QueryRead, "data"> {
  readonly data: ChangeMarkersQueryResult | undefined;
}

/** The window's change markers as a hero chart's event marks, as `changeMarksOf` reads them. */
export function useChangeMarks(
  timeWindow: TimeWindow,
  nowMs: number,
  scope: ChangeMarkersScope,
): ChangeMarks {
  return changeMarksOf(useQuery(changeMarkersOptions(timeWindow, nowMs, scope)));
}

/**
 * The marks `read` holds. The marks lay over the chart: until they load, or if their first read
 * fails, it draws without them, and the caveat names the failure; a failed refresh keeps the last
 * good marks, as the page's other reads keep their data.
 */
export function changeMarksOf(read: ChangeMarkersRead): ChangeMarks {
  const response = read.data?.data;
  if (response === undefined) {
    const failure = failureOf([read]);
    return { events: [], caveat: failure === null ? null : { status: "failed", failure } };
  }
  return {
    events: changeEvents(response.markers),
    caveat: response.is_truncated
      ? { status: "truncated", markedCount: response.markers.length }
      : null,
  };
}
