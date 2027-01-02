import type { MetricQueryError, MetricQueryResult } from "@scry/api/endpoints/metrics/metrics";
import { useLag } from "@scry/api/endpoints/pipeline/pipeline";
import type { LagQueryError, LagQueryResult } from "@scry/api/endpoints/pipeline/pipeline";
import type { MetricResponseOutput, PipelineLagOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import type { UseQueryResult } from "@tanstack/react-query";
import { formatCount, formatDateTime } from "#/components/charts/format";
import type { TimeWindow } from "#/lib/time-range";
import { browserTimeZone } from "#/lib/time-zone";
import { lastBucketStartMs, outcomeHistories } from "./outcome-history";
import type { OutcomeHistories } from "./outcome-history";
import {
  callsWithoutOtelFacetOptions,
  orphanForksOptions,
  outcomeHistoryOptions,
  recordOutcomesOptions,
  sourcesWindow,
  unlinkedRowsOptions,
} from "./pipeline-queries";
import { useHealthAlerts } from "./health-alerts";
import type { HealthAlert } from "./health-alerts";
import { gapLookItems, kindCounts, recordLookItems, unlinkedLookItems } from "./record-accounting";
import type { KindCounts, LookItem, LookTarget } from "./record-accounting";
import { quietLookItems, streamGroups } from "./source-checks";
import type { StreamGroup } from "./source-checks";

type MetricQuery = UseQueryResult<MetricQueryResult, MetricQueryError>;

/** How often the lag and the replay runs are read again while a replay runs, in ms. */
export const REPLAYS_REFETCH_MS = 10_000;

/** The OTel missing item's text for `count` calls of `harness`, with Codex's limit. */
function otelMissingDetail(count: number, harness: string | null): string {
  const lost = `${formatCount(count)} model calls no OTel record reached, so they lack their duration, reported cost and account. That is normal for calls from before the harness's telemetry was on. The records of later calls were lost on the way, such as while scry's agent was down`;
  // No Codex OTel record names its call, so a call is matched only by its session and model.
  return harness === "codex"
    ? `${lost}. A Codex call counts only when its session has no OTel record of its model, so a partial loss inside a session isn't counted`
    : lost;
}

/** Where a failing loop's item opens: the Self tab, whose scry row counts the loops that fail. */
const SELF_TARGET = { opens: "tab", tab: "self" } as const satisfies LookTarget;

/**
 * An item for each pipeline loop whose latest pass failed, the cursors' and the settle loops', as
 * the lag read at `readMs` reports them, with the time its passes began failing in `timeZone`: a
 * failing loop leaves its units queued until it passes.
 */
export function loopLookItems(
  lag: PipelineLagOutput,
  { readMs, timeZone }: { readMs: number; timeZone: string },
): LookItem[] {
  const cursorLoops = lag.cursors.map(({ consumer, version, pass, table, ...run }) => ({
    name: `${consumer}${version === null ? "" : ` v${String(version)}`} ${pass} on ${table}`,
    ...run,
  }));
  const settleLoops = lag.settle_loops.map(({ consumer, version, ...run }) => ({
    name: `${consumer} v${String(version)} settle`,
    ...run,
  }));
  return [...cursorLoops, ...settleLoops].flatMap(({ name, failing_since, last_error }) =>
    failing_since === null || last_error === null
      ? []
      : [
          {
            key: `loop:${name}`,
            severity: "gap",
            label: "Loop failing",
            harness: null,
            source: name,
            detail: `Every pass has failed since ${formatDateTime(Date.parse(failing_since), timeZone)}: ${last_error}`,
            target: SELF_TARGET,
            when: { occurrence: "last", ms: readMs },
          } satisfies LookItem,
        ],
  );
}

/**
 * An item for each firing alert on scry's own health, with the group it is about and when it fired
 * in `timeZone`, opening its monitor: what the System health dot names, some of which, such as a
 * full state disk, no other item shows.
 */
export function alertLookItems(alerts: readonly HealthAlert[], timeZone: string): LookItem[] {
  return alerts.map(({ name, category, monitor_id, state }) => {
    const firedMs = Date.parse(state.fired_at);
    const group = state.target.kind === "group" ? state.target.group : [];
    return {
      key: `alert:${state.alert_id}`,
      severity: category === "data_loss" ? "loss" : "gap",
      label: name,
      harness: null,
      source: group.length === 0 ? "scry" : group.map(({ value }) => value).join(", "),
      detail: `Firing since ${formatDateTime(firedMs, timeZone)}`,
      target: { opens: "monitor", monitorId: monitor_id },
      when: { occurrence: "last", ms: firedMs },
    };
  });
}

/** What Needs a look's items come from: each read's answer, null until it loads. */
export interface LookReads {
  readonly alerts: readonly HealthAlert[];
  readonly lag: PipelineLagOutput | null;
  /** When the lag was read, in epoch ms. */
  readonly lagReadMs: number;
  /** The zone an alert's and a failing loop's start show in. */
  readonly timeZone: string;
  readonly kinds: readonly KindCounts[];
  /** The range's records over time, which say when each loss last happened. */
  readonly rangeHistories: OutcomeHistories | null;
  readonly sourceGroups: readonly StreamGroup[] | null;
  readonly forks: MetricResponseOutput | null;
  readonly calls: MetricResponseOutput | null;
  readonly unlinked: MetricResponseOutput | null;
}

/**
 * Needs a look's items, most severe first within a severity: the firing alerts, the lost records,
 * then the gaps, led by each failing loop, which leaves its units queued until it passes.
 */
export function lookItems({
  alerts,
  lag,
  lagReadMs,
  timeZone,
  kinds,
  rangeHistories,
  sourceGroups,
  forks,
  calls,
  unlinked,
}: LookReads): LookItem[] {
  return [
    ...alertLookItems(alerts, timeZone),
    ...recordLookItems(kinds, (kind, outcome) =>
      rangeHistories === null
        ? null
        : lastBucketStartMs(rangeHistories, {
            stream: kind.stream,
            harnessVersion: kind.harnessVersion,
            outcome,
          }),
    ),
    ...(lag === null ? [] : loopLookItems(lag, { readMs: lagReadMs, timeZone })),
    ...(sourceGroups === null ? [] : quietLookItems(sourceGroups)),
    ...(forks === null
      ? []
      : gapLookItems(forks, {
          value: "sessions",
          label: "Fork without original",
          source: "sessions",
          detail: (count) =>
            `${formatCount(count)} forked ${count === 1 ? "session" : "sessions"} whose original is missing. Session pages can omit calls that Usage totals include.`,
        })),
    ...(calls === null
      ? []
      : gapLookItems(calls, {
          value: "calls",
          label: "OTel missing",
          source: "model calls",
          detail: otelMissingDetail,
        })),
    ...(unlinked === null ? [] : unlinkedLookItems(unlinked)),
  ];
}

/** Needs a look's items, the reads behind them, and what those reads give the rest of the page. */
export interface NeedsALook {
  /** The range's losses and known gaps, as Needs a look lists them. */
  readonly items: LookItem[];
  readonly alertsQuery: ReturnType<typeof useHealthAlerts>["query"];
  readonly outcomesQuery: MetricQuery;
  readonly forksQuery: MetricQuery;
  readonly callsQuery: MetricQuery;
  readonly unlinkedQuery: MetricQuery;
  readonly lagQuery: UseQueryResult<LagQueryResult, LagQueryError>;
  readonly sourcesQuery: MetricQuery;
  /** The range's record counts; undefined until they load. */
  readonly outcomes: MetricResponseOutput | undefined;
  readonly kinds: KindCounts[];
  /** The lag; null until it loads. */
  readonly lag: PipelineLagOutput | null;
  /** The Sources tab's records over time; null until they load. */
  readonly sourceHistories: OutcomeHistories | null;
  /** The Sources tab's streams; null until their records and the lag load. */
  readonly sourceGroups: StreamGroup[] | null;
}

/**
 * Pipeline's Needs a look over `timeWindow` at `nowMs`. The outcome histories wait for `timeZone`.
 */
export function useNeedsALook(
  timeWindow: TimeWindow,
  nowMs: number,
  timeZone: string | undefined,
): NeedsALook {
  const { alerts, query: alertsQuery } = useHealthAlerts();
  const outcomesQuery = useQuery(recordOutcomesOptions(timeWindow, nowMs));
  const forksQuery = useQuery(orphanForksOptions(timeWindow, nowMs));
  const callsQuery = useQuery(callsWithoutOtelFacetOptions(timeWindow, nowMs));
  const unlinkedQuery = useQuery(unlinkedRowsOptions(timeWindow, nowMs));
  // The lag lists every run that hasn't ended, and it is refetched while one runs, so its steps
  // and time left keep up.
  const lagQuery = useLag({
    query: {
      refetchInterval: (query) =>
        (query.state.data?.data.replays.length ?? 0) > 0 ? REPLAYS_REFETCH_MS : false,
    },
  });
  const sourcesQuery = useQuery(outcomeHistoryOptions(sourcesWindow(timeWindow), nowMs, timeZone));
  // When each loss last happened, over the range Needs a look covers; the Records chart's read.
  const rangeHistoryQuery = useQuery(outcomeHistoryOptions(timeWindow, nowMs, timeZone));

  const outcomes = outcomesQuery.data?.data;
  const kinds = outcomes === undefined ? [] : kindCounts(outcomes);
  const rangeHistoryResponse = rangeHistoryQuery.data?.data;
  const rangeHistories =
    rangeHistoryResponse === undefined ? null : outcomeHistories(rangeHistoryResponse);
  const lag = lagQuery.data?.data ?? null;
  const sourcesResponse = sourcesQuery.data?.data;
  const sourceHistories = sourcesResponse === undefined ? null : outcomeHistories(sourcesResponse);
  const sourceGroups =
    sourceHistories === null || lag === null ? null : streamGroups(sourceHistories, lag);

  const items = lookItems({
    alerts,
    lag,
    lagReadMs: lagQuery.dataUpdatedAt,
    timeZone: timeZone ?? browserTimeZone(),
    kinds,
    rangeHistories,
    sourceGroups,
    forks: forksQuery.data?.data ?? null,
    calls: callsQuery.data?.data ?? null,
    unlinked: unlinkedQuery.data?.data ?? null,
  });

  return {
    items,
    alertsQuery,
    outcomesQuery,
    forksQuery,
    callsQuery,
    unlinkedQuery,
    lagQuery,
    sourcesQuery,
    outcomes,
    kinds,
    lag,
    sourceHistories,
    sourceGroups,
  };
}
