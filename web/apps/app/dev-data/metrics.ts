import { MetricList } from "@scry/api/model";
import type { MetricInfo, MetricResponse, MetricSeries, MetricValue } from "@scry/api/model";
import metricCatalog from "./catalog/metrics.json" with { type: "json" };
import pipelineCatalog from "./catalog/pipeline.json" with { type: "json" };
import { rngFor, sumOf } from "./world.ts";
import type { Fact, World } from "./world.ts";

/** The server's metric catalog, as `GET /api/v0/metrics` answers it. */
export const METRIC_LIST = MetricList.parse(metricCatalog);

/** A metric read's parameters, parsed from its query string. */
export interface MetricRequest {
  readonly metricId: string;
  readonly fromMs: number;
  readonly toMs: number;
  /** Such as `4h` or `1d`; null for one point over the whole range. */
  readonly bucket: string | null;
  readonly timeZone: string;
  readonly filters: ReadonlyArray<readonly [dimension: string, value: string]>;
  /** The dimensions to split by; null, as when the request names none, splits by every one. */
  readonly groupBy: readonly string[] | null;
  readonly order: string | null;
  readonly isAscending: boolean;
  readonly limit: number;
  readonly offset: number;
}

/** Why a metric read has no answer, as the API's 404 or 400 says. */
export type MetricFailure =
  | { readonly failed: "unknown-metric" }
  | { readonly failed: "unknown-dimension"; readonly dimension: string };

const HOUR_MS = 3_600_000;

const BUCKET_UNITS = { m: "minute", h: "hour", d: "day", w: "week" } as const;

const BUCKET_UNIT_MS = { m: 60_000, h: HOUR_MS, d: 24 * HOUR_MS, w: 7 * 24 * HOUR_MS } as const;

/** The metric read `request` asks of `world`, or why it has none. */
export function readMetric(world: World, request: MetricRequest): MetricResponse | MetricFailure {
  const info = METRIC_LIST.metrics.find((metric) => metric.id === request.metricId);
  if (info === undefined) return { failed: "unknown-metric" };
  const unknownDimension = [
    ...(request.groupBy ?? []),
    ...request.filters.map(([dimension]) => dimension),
  ].find((dimension) => !info.dimensions.some((known) => known.name === dimension));
  if (unknownDimension !== undefined)
    return { failed: "unknown-dimension", dimension: unknownDimension };

  // As the server does: a read without `group_by` splits by every dimension, and required ones always
  // split the answer, so money never sums across billing kinds.
  const dimensions = info.dimensions
    .filter(
      (dimension) =>
        request.groupBy === null ||
        dimension.is_required ||
        request.groupBy.includes(dimension.name),
    )
    .map((dimension) => dimension.name);
  const facts = factsFor(world, info).filter(
    (fact) =>
      fact.tsMs >= request.fromMs &&
      fact.tsMs < request.toMs &&
      request.filters.every(([dimension, value]) => fact.dims[dimension] === value),
  );
  const groups = new Map<string, { key: Array<string | null>; facts: Fact[] }>();
  for (const fact of facts) {
    const key = dimensions.map((dimension) => fact.dims[dimension] ?? null);
    const id = JSON.stringify(key);
    const group = groups.get(id) ?? { key, facts: [] };
    group.facts.push(fact);
    groups.set(id, group);
  }

  const bucket = request.bucket === null ? null : parseBucket(request.bucket);
  const starts =
    bucket === null ? [request.fromMs] : bucketStarts(request, bucket.sizeMs, bucket.letter);
  const series = [...groups.values()].map(
    ({ key, facts: groupFacts }): MetricSeries & { rank: number } => {
      const byBucket = new Map<number, Fact[]>();
      for (const fact of groupFacts) {
        const index = bucket === null ? 0 : lastIndexAtOrBefore(starts, fact.tsMs);
        const bucketFacts = byBucket.get(index) ?? [];
        bucketFacts.push(fact);
        byBucket.set(index, bucketFacts);
      }
      const orderValue =
        info.values.find((value) => value.name === request.order) ?? info.values[0];
      return {
        dimensions: key,
        points: starts.map((startMs, index) => {
          const pointFacts = byBucket.get(index) ?? [];
          return {
            start: wireTime(startMs),
            samples: sumOf(pointFacts, (fact) => fact.samples),
            values: info.values.map((value) => aggregate(info.id, value, pointFacts)),
          };
        }),
        rank: orderValue === undefined ? 0 : (aggregate(info.id, orderValue, groupFacts) ?? 0),
      };
    },
  );
  if (request.order === null) {
    series.sort((a, b) => JSON.stringify(a.dimensions).localeCompare(JSON.stringify(b.dimensions)));
  } else {
    series.sort((a, b) => (request.isAscending ? a.rank - b.rank : b.rank - a.rank));
  }
  const page = series.slice(request.offset, request.offset + request.limit);
  const nextOffset = request.offset + request.limit;
  return {
    metric: info.id,
    from: wireTime(request.fromMs),
    to: wireTime(request.toMs),
    bucket:
      bucket === null
        ? null
        : { count: bucket.count, unit: BUCKET_UNITS[bucket.letter], time_zone: request.timeZone },
    dimensions,
    values: info.values,
    series: page.map(({ dimensions: key, points }) => ({ dimensions: key, points })),
    next_page_token: nextOffset < series.length ? String(nextOffset) : null,
  };
}

/** A time as the metric reads write it: whole seconds, `Z`. */
function wireTime(ms: number): string {
  return new Date(Math.floor(ms / 1_000) * 1_000).toISOString().replace(".000Z", "Z");
}

function parseBucket(
  raw: string,
): { count: number; letter: keyof typeof BUCKET_UNITS; sizeMs: number } | null {
  const match = /^(\d{1,4})([mhdw])$/.exec(raw);
  const letter = match?.[2];
  if (match === null || (letter !== "m" && letter !== "h" && letter !== "d" && letter !== "w"))
    return null;
  const count = Number(match[1]);
  return { count, letter, sizeMs: count * BUCKET_UNIT_MS[letter] };
}

/**
 * Bucket starts from the one holding `fromMs` to the last before `toMs`, aligned in the request's
 * zone. shortcut: the zone's offset at `fromMs` aligns every bucket, so a range across a DST change
 * shifts the later buckets by an hour; fine for dev data.
 */
function bucketStarts(
  request: MetricRequest,
  sizeMs: number,
  letter: keyof typeof BUCKET_UNITS,
): number[] {
  const offsetMs = zoneOffsetMs(request.timeZone, request.fromMs);
  // The Unix epoch was a Thursday; weeks start on Monday.
  const weekShiftMs = letter === "w" ? 3 * 24 * HOUR_MS : 0;
  const local = request.fromMs + offsetMs + weekShiftMs;
  const first = local - (((local % sizeMs) + sizeMs) % sizeMs) - offsetMs - weekShiftMs;
  const starts: number[] = [];
  for (let start = first; start < request.toMs && starts.length < 2_000; start += sizeMs) {
    starts.push(start);
  }
  return starts;
}

function zoneOffsetMs(timeZone: string, atMs: number): number {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone,
    hourCycle: "h23",
    year: "numeric",
    month: "numeric",
    day: "numeric",
    hour: "numeric",
    minute: "numeric",
  }).formatToParts(atMs);
  const part = (type: Intl.DateTimeFormatPartTypes) =>
    Number(parts.find((candidate) => candidate.type === type)?.value ?? 0);
  const asUtc = Date.UTC(
    part("year"),
    part("month") - 1,
    part("day"),
    part("hour"),
    part("minute"),
  );
  return asUtc - Math.floor(atMs / 60_000) * 60_000;
}

function lastIndexAtOrBefore(starts: readonly number[], tsMs: number): number {
  let index = 0;
  while (index + 1 < starts.length && (starts[index + 1] ?? Infinity) <= tsMs) index += 1;
  return index;
}

// The value a point shows: a sum, a share, a weighted percentile or the latest reading.
const PERCENTILE_FACTOR = { "50": 1, "95": 2.6, "99": 4.1 } as const;

function aggregate(metricId: string, value: MetricValue, facts: readonly Fact[]): number | null {
  if (facts.length === 0) return value.empty_bucket === "zero" ? 0 : null;
  const sum = (key: string) => sumOf(facts, (fact) => fact.values[key] ?? 0);
  const ratio = (numerator: number, denominator: number) =>
    denominator === 0 ? null : numerator / denominator;
  switch (value.name) {
    case "sessions":
      return new Set(facts.map((fact) => fact.sessionId)).size;
    case "failure_rate":
      return ratio(
        sum("failure_count"),
        sum(metricId.includes("hook") || metricId.includes("shell") ? "run_count" : "call_count"),
      );
    case "cache_read_share":
      return ratio(
        sum("cache_read"),
        sum("cache_read") +
          sum("input_uncached") +
          sum("cache_write_5m") +
          sum("cache_write_1h") +
          sum("cache_write_unspecified"),
      );
    case "untimed_share":
      return ratio(sum("call_count") - sum("timed_count"), sum("call_count"));
    case "slow_share":
      return ratio(sum("slow_count"), sum("call_count"));
    case "window_share":
      return ratio(sum("context_tokens"), 1_000_000 * facts.length);
    case "prompt_tokens":
      return ratio(sum("context_tokens"), facts.length);
    case "tokens":
      return sumOf(TOKEN_KINDS, sum);
    case "duration_ms_total":
      return sumOf(facts, (fact) => (fact.values["duration_ms"] ?? 0) * fact.samples);
    default:
      break;
  }
  const percentile = /p(50|95|99)/.exec(value.name)?.[1];
  if (percentile === "50" || percentile === "95" || percentile === "99") {
    const base = percentileBase(metricId, value.name);
    const weight = sumOf(facts, (fact) => fact.samples);
    const mean =
      sumOf(facts, (fact) => (fact.values[base] ?? 0) * fact.samples) / Math.max(1, weight);
    return mean * PERCENTILE_FACTOR[percentile] * (metricId === "latency.turn_ms" ? 6 : 1);
  }
  if (!value.is_additive && value.empty_bucket === "gap" && GAUGE_UNITS.has(value.unit)) {
    let latest = facts[0];
    for (const fact of facts) if (latest === undefined || fact.tsMs >= latest.tsMs) latest = fact;
    return latest?.values[VALUE_KEYS[value.name] ?? value.name] ?? null;
  }
  if (!value.is_additive && (value.unit === "tokens_per_second" || value.unit === "multiple")) {
    const key = VALUE_KEYS[value.name] ?? value.name;
    return sumOf(facts, (fact) => fact.values[key] ?? 0) / facts.length;
  }
  return sum(VALUE_KEYS[value.name] ?? value.name);
}

const TOKEN_KINDS = [
  "input_uncached",
  "cache_read",
  "cache_write_5m",
  "cache_write_1h",
  "cache_write_unspecified",
  "output",
];

const GAUGE_UNITS = new Set<MetricValue["unit"]>([
  "percent",
  "bytes",
  "unix_seconds",
  "hours",
  "seconds",
  "ratio",
  "count",
  "nano_usd",
  "milliseconds",
]);

/** Fact keys for value names that differ from them. */
const VALUE_KEYS: Readonly<Record<string, string>> = {
  attempts_per_call: "attempts",
  tokens_per_s: "tokens_per_s",
  error_count: "error_count",
  calls: "calls",
};

function percentileBase(metricId: string, valueName: string): string {
  if (metricId.startsWith("latency.request") || metricId === "latency.turn_ms") return "request_ms";
  if (metricId.startsWith("latency.") && metricId.includes("ttft")) return "ttft_ms";
  if (valueName.startsWith("execution")) return "execution_ms";
  if (valueName.startsWith("permission")) return "permission_check_ms";
  if (valueName.startsWith("result_bytes")) return "result_bytes";
  if (valueName.startsWith("wait")) return "wait_ms";
  if (metricId === "pipeline.ingest_lag") return "lag_ms";
  return "duration_ms";
}

// Which facts each metric reads: its own world facts, else generic readings built for it.
const generated = new WeakMap<World, Map<string, Fact[]>>();

function factsFor(world: World, info: MetricInfo): readonly Fact[] {
  const { id } = info;
  if (id === "scry.tokens") return cached(world, id, () => tokenFacts(world.callFacts));
  if (id === "usage.unpriced_tokens") {
    return world.callFacts.filter((fact) => fact.dims["status"] === "unpriced");
  }
  if (
    id.startsWith("usage.") ||
    (id.startsWith("latency.") && id !== "latency.errors") ||
    id === "tools.attributed_cost"
  ) {
    return world.callFacts;
  }
  if (id === "latency.errors")
    return world.callFacts.filter((fact) => (fact.values["error_count"] ?? 0) > 0);
  if (id === "tools.waits")
    return world.toolFacts.filter((fact) => (fact.values["wait_count"] ?? 0) > 0);
  if (id.startsWith("tools.shell"))
    return world.toolFacts.filter((fact) => fact.dims["parse_status"] !== null);
  if (id.startsWith("tools.hook")) return world.hookFacts;
  if (id.startsWith("tools.")) return world.toolFacts;
  if (id.startsWith("quota.")) return world.quotaFacts;
  return cached(world, id, () => genericFacts(world, info));
}

function cached(world: World, metricId: string, build: () => Fact[]): Fact[] {
  const byMetric = generated.get(world) ?? new Map<string, Fact[]>();
  generated.set(world, byMetric);
  const facts = byMetric.get(metricId) ?? build();
  byMetric.set(metricId, facts);
  return facts;
}

function tokenFacts(callFacts: readonly Fact[]): Fact[] {
  return callFacts.flatMap((fact) =>
    TOKEN_KINDS.map((kind): Fact => ({
      ...fact,
      dims: { ...fact.dims, kind },
      values: { [kind]: fact.values[kind] ?? 0 },
    })),
  );
}

const STREAMS = pipelineCatalog.streams.map((entry) => entry.stream);

/** Values each dimension takes in generic readings. */
const DIMENSION_VALUES: Readonly<Record<string, readonly string[]>> = {
  harness: ["claude-code", "codex"],
  harness_version: ["2.1.312", "0.165.0"],
  host: ["lark-ws-04", "lark-build-2"],
  stream: STREAMS,
  table: ["raw_otel_logs", "raw_transcript_lines", "raw_codex_rollout"],
  record_kind: ["assistant", "user", "tool_result", "api_request", "rollout_item"],
  outcome: ["mapped", "mapped", "mapped", "skipped", "unmapped", "malformed"],
  skip_rule: ["duplicate_line"],
  reason: ["spool_full", "too_large"],
  loop: ["normalize", "link", "monitors"],
  part: ["collector", "server", "clickhouse", "postgres"],
  store: ["clickhouse", "postgres"],
  layer: ["data", "logs"],
  signal: ["logs", "traces", "metrics"],
  data_type: ["logs", "traces"],
  rule: ["aws_access_key", "github_token"],
  kind: ["call", "step"],
  class: ["overloaded", "rate_limit", "server_error"],
  http_status: ["529", "429", "500"],
  provider: ["anthropic", "openai"],
  is_retryable: ["true", "false"],
};

const UNHEALTHY_OUTCOMES = new Set(["unmapped", "malformed"]);

/** Typical and rough values for generic readings, by metric and value. */
const GENERIC_VALUES: Readonly<Record<string, readonly [typical: number, rough: number]>> = {
  "pipeline.record_outcomes/records": [420, 5_200],
  "pipeline.data_disk_free_bytes/free_bytes": [182e9, 3.1e9],
  "pipeline.agent_state_disk_free_bytes/free_bytes": [61e9, 1.4e9],
  "pipeline.clickhouse_memory_share/share": [0.41, 0.93],
  "pipeline.part_memory/bytes": [1.2e9, 3.7e9],
  "pipeline.part_memory/limit_bytes": [4e9, 4e9],
  "pipeline.part_cpu/cores": [0.3, 1.8],
  "pipeline.store_disk/bytes": [24e9, 310e9],
  "pipeline.postgres_pool/connections": [6, 19],
  "pipeline.postgres_pool/max": [20, 20],
  "pipeline.clickhouse_parts/parts": [340, 2_900],
  "pipeline.clickhouse_parts/merges": [2, 14],
  "pipeline.collector_queue_size/batches": [0, 640],
  "pipeline.ingest_lag/p50_ms": [900, 240_000],
  "pipeline.ingest_lag/p95_ms": [2_400, 910_000],
  "pipeline.ingest_lag/records": [400, 5_000],
};

/** Metrics that count trouble: zero in a healthy data set. */
const TROUBLE_PREFIXES = [
  "pipeline.agent_",
  "pipeline.calls_without",
  "pipeline.collector_export",
  "pipeline.compactions_without",
  "pipeline.loop_failures",
  "pipeline.malformed",
  "pipeline.missing_request",
  "pipeline.orphan_forks",
  "pipeline.part_unread",
  "pipeline.redacted",
  "pipeline.unlinked_rows",
  "pipeline.unmapped",
];

function genericFacts(world: World, info: MetricInfo): Fact[] {
  const rng = rngFor(`${world.dataset}/${info.id}`);
  const isRough = world.profile.isRough;
  const isTrouble = TROUBLE_PREFIXES.some((prefix) => info.id.startsWith(prefix));
  const combos = Array.from({ length: rng.int(2, 5) }, () =>
    Object.fromEntries(
      info.dimensions.map((dimension) => {
        const values = DIMENSION_VALUES[dimension.name];
        // Only a rough week has records that don't map.
        const healthy = isRough
          ? values
          : values?.filter((value) => !UNHEALTHY_OUTCOMES.has(value));
        return [dimension.name, healthy === undefined ? null : rng.pick(healthy)];
      }),
    ),
  );
  const facts: Fact[] = [];
  const startMs = world.nowMs - world.profile.historyMs;
  for (let tsMs = startMs; tsMs < world.nowMs; tsMs += HOUR_MS) {
    for (const dims of combos) {
      if (isTrouble && !(isRough && rng.chance(0.3))) continue;
      facts.push({
        tsMs: tsMs + rng.int(0, 59) * 60_000,
        sessionId: null,
        samples: 1,
        dims,
        values: Object.fromEntries(
          info.values.map((value) => {
            const preset = GENERIC_VALUES[`${info.id}/${value.name}`];
            const base =
              preset === undefined ? defaultValue(value, isTrouble) : preset[isRough ? 1 : 0];
            const jitter =
              value.unit === "bytes" || value.name === "limit_bytes" || value.name === "max"
                ? 1
                : 0.7 + rng.next() * 0.6;
            const reading = base * jitter;
            return [
              value.name === "p50_ms" || value.name === "p95_ms" ? "lag_ms" : value.name,
              value.unit === "count" ? Math.round(reading) : reading,
            ];
          }),
        ),
      });
    }
  }
  return facts;
}

function defaultValue(value: MetricValue, isTrouble: boolean): number {
  switch (value.unit) {
    case "count":
      return isTrouble ? 3 : 40;
    case "bytes":
      return 8e9;
    case "ratio":
      return 0.3;
    case "percent":
      return 30;
    case "milliseconds":
      return 1_200;
    case "tokens":
    case "tokens_per_second":
    case "nano_usd":
    case "seconds":
    case "hours":
    case "multiple":
    case "unix_seconds":
      return 10;
    default: {
      const unhandled: never = value.unit;
      throw new Error(`cannot pick a default for unit ${String(unhandled)}`);
    }
  }
}
