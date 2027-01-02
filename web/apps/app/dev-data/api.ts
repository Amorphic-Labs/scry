import { NewNotificationSettings, SqlSchema } from "@scry/api/model";
import type {
  CostByBillingKind,
  CursorLag,
  ExtraUsage,
  FacetCount,
  HarnessStatus,
  HistoryImport,
  InboxItem,
  InboxMute,
  InboxSubject,
  ModelAlias,
  Monitor,
  MonitorRun,
  NotificationDelivery,
  NotificationSettings,
  Person,
  Price,
  Problem,
  Purge,
  ReplayRun,
  RouteHint,
  SessionCost,
  SessionListItem,
  LiveSession,
  LiveWait,
  SettleLoopHealth,
  StatusLine,
  Tightness,
  UncountedRecord,
  UnreadPath,
  UsageFigure,
  UsageSum,
  UsageTotal,
  WorkCost,
  WorkGroup,
  WorkPullRequest,
} from "@scry/api/model";
import { activity } from "./activity.ts";
import pipelineCatalog from "./catalog/pipeline.json" with { type: "json" };
import priceCatalog from "./catalog/prices.json" with { type: "json" };
import schemaCatalog from "./catalog/schema.json" with { type: "json" };
import { METRIC_LIST, readMetric } from "./metrics.ts";
import type { MetricRequest } from "./metrics.ts";
import {
  callRequest,
  timelineSteps,
  toolContent,
  transcript,
  turnCosts,
} from "./session-content.ts";
import { exactDollars, ranked } from "./rankings.ts";
import { iso, rngFor, sumCosts, sumOf } from "./world.ts";
import type { Fact, SessionRecord, World } from "./world.ts";

/** What the dev server sends back for one request: a status, a JSON body or none, and a delay. */
export interface Answer {
  readonly status: number;
  /** The JSON body; null sends none. */
  readonly body: unknown;
  /** The file an export answers in place of a body. */
  readonly file?: ExportedFile | undefined;
  readonly delayMs: number;
}

/** An export's text, and the end of its file's name. */
interface ExportedFile {
  readonly contentType: string;
  readonly extension: "csv" | "md";
  readonly text: string;
}

/** What writes change in a data set, kept for the dev server's lifetime apart from its world. */
export interface Edits {
  readonly monitors: Monitor[];
  readonly monitorChanges: Map<
    string,
    Array<{ readonly action: unknown; readonly changedAtMs: number }>
  >;
  readonly people: Person[];
  readonly acknowledged: Map<string, number>;
  readonly mutes: InboxMute[];
  /** The setting while an address is saved, else empty. */
  readonly notifications: NotificationSettings[];
  readonly sharedAccounts: string[];
  readonly modelAliases: ModelAlias[];
  readonly userPrices: Price[];
}

/** The edits a data set starts from, taken from its first world. */
export function initialEdits(world: World): Edits {
  const rng = rngFor(`${world.dataset}/edits`);
  return {
    monitors: [...world.monitors],
    monitorChanges: new Map(),
    people: [...world.people],
    acknowledged: new Map(),
    mutes: [],
    notifications: [],
    sharedAccounts: world.profile.isRough ? [world.accounts[0]?.account ?? rng.uuid()] : [],
    modelAliases:
      world.dataset === "typical"
        ? [
            {
              id: rng.uuid(),
              alias: "opus-latest",
              model: "claude-opus-5-5",
              effective_from: "2026-09-01",
              origin: "user",
            },
          ]
        : [],
    userPrices: [],
  };
}

const HOUR_MS = 3_600_000;

const PRICE_BUCKETS = [
  "input_uncached",
  "cache_read",
  "cache_write_5m",
  "cache_write_1h",
  "output",
] as const;

const SPEEDS = ["standard", "fast", "ultrafast"] as const;

function speedOf(raw: unknown): Price["speed"] {
  return SPEEDS.find((speed) => speed === raw) ?? "standard";
}

// The catalog leaves out the ids each database assigns, so each seed row gets a fixed one.
const PRICES: readonly Price[] = priceCatalog.map((price, index): Price => ({
  ...price,
  id: `00000000-0000-7000-8000-${String(index).padStart(12, "0")}`,
  bucket: PRICE_BUCKETS.find((bucket) => bucket === price.bucket) ?? "input_uncached",
  speed: speedOf(price.speed),
  prompt_tier: price.prompt_tier === "long" ? "long" : "base",
  origin: "seed",
}));

/**
 * The answer to `method url` with `body` in `world`, writing into `edits`. A path the API doesn't
 * have answers 404, as the server does.
 */
export function answer(
  world: World,
  edits: Edits,
  method: string,
  url: URL,
  body: unknown,
): Answer {
  const failing = world.profile.failingReads.find((path) => url.pathname === path);
  const delayMs = slowDelayMs(world, method, url);
  if (method === "GET" && failing !== undefined) {
    return {
      status: 503,
      body: problem(
        503,
        "Busy",
        "/problems/busy",
        "ClickHouse refused the read for load: try again shortly",
        30,
      ),
      delayMs,
    };
  }
  const route = ROUTES.find(
    ([routeMethod, pattern]) => routeMethod === method && pattern.test(url.pathname),
  );
  if (route === undefined) {
    return {
      status: 404,
      body: problem(404, "Not found", "/problems/not-found", null),
      delayMs: 0,
    };
  }
  const [, pattern, handle] = route;
  const params = pattern.exec(url.pathname)?.slice(1).map(decodeURIComponent) ?? [];
  const result = handle({ world, edits, url, params, body });
  return { status: result.status ?? 200, body: result.body, file: result.file, delayMs };
}

/**
 * In a data set with slow reads, a stable share of read paths answers after 2 to 6 s. Some reads
 * are a POST, such as SQL. An open page's heartbeat is a PUT, which would otherwise always wait.
 */
function slowDelayMs(world: World, method: string, url: URL): number {
  if (world.profile.slowReadShare === 0 || !["GET", "POST"].includes(method)) return 0;
  const rng = rngFor(`${world.dataset}${url.pathname}`);
  return rng.chance(world.profile.slowReadShare) ? rng.int(2_000, 6_000) : 0;
}

function problem(
  status: number,
  title: string,
  type: string,
  detail: string | null,
  retryAfter?: number,
): Problem {
  return {
    type,
    title,
    status,
    detail,
    ...(retryAfter === undefined ? {} : { retry_after: retryAfter }),
  };
}

const NOT_FOUND = { status: 404, body: problem(404, "Not found", "/problems/not-found", null) };

interface RouteInput {
  readonly world: World;
  readonly edits: Edits;
  readonly url: URL;
  readonly params: readonly string[];
  readonly body: unknown;
}

/** What a route answers: a status, 200 when absent, and the JSON body or an export's file. */
interface HandlerResult {
  readonly status?: number;
  readonly body: unknown;
  readonly file?: ExportedFile;
}

type Handler = (input: RouteInput) => HandlerResult;

const ID = "([^/]+)";

const ROUTES: ReadonlyArray<readonly [method: string, pattern: RegExp, handle: Handler]> = [
  [
    "GET",
    /^\/api\/v0\/health$/,
    () => ({
      body: {
        build: null,
        clickhouse: "up",
        postgres: "up",
        delete_sessions_after_days: null,
      },
    }),
  ],
  ["GET", /^\/api\/v0\/metrics$/, () => ({ body: METRIC_LIST })],
  ["GET", new RegExp(`^/api/v0/metrics/${ID}$`), metricRead],
  ["POST", /^\/api\/v0\/metrics\/compile$/, ({ body }) => compileMetric(body)],
  ["GET", /^\/api\/v0\/schema$/, () => ({ body: SQL_SCHEMA })],
  ["POST", /^\/api\/v0\/query$/, queryResult],
  ["POST", /^\/api\/v0\/monitors\/backtest$/, backtestResult],
  [
    "GET",
    /^\/api\/v0\/activity\/(buckets|sessions|repositories)$/,
    ({ world, url }) => {
      const body = activity(world, url);
      return body === null
        ? { status: 400, body: problem(400, "Invalid request", "/problems/invalid-request", null) }
        : { body };
    },
  ],
  ["GET", /^\/api\/v0\/sessions$/, sessionPage],
  ["GET", /^\/api\/v0\/status-line$/, statusLine],
  ["GET", /^\/api\/v0\/sessions\.csv$/, sessionsCsv],
  ["GET", /^\/api\/v0\/usage\.csv$/, usageCsv],
  ["GET", new RegExp(`^/api/v0/sessions/${ID}/markdown$`), sessionMarkdown],
  [
    "GET",
    /^\/api\/v0\/sessions\/states$/,
    ({ world, edits }) => {
      const sessions = new Map<string, LiveSession>();
      const waits = liveWaits(world).filter(
        (wait) =>
          wait.wait_kind !== "went_on" ||
          !edits.acknowledged.has(`attention.wait:${wait.session_id}`),
      );
      for (const { summary } of world.sessions.values()) {
        const wait = waits.find((candidate) => candidate.session_id === summary.id);
        if (!summary.is_running && !wait) continue;
        sessions.set(summary.id, {
          harness: summary.harness,
          native_id: summary.id,
          root: summary.root_session_id,
          state: wait
            ? waitState(wait)
            : {
                kind: "working",
                since: summary.start,
                can_see_approvals: true,
                label: "Working",
                short: "Working",
                icon: "live_dot",
                tone: "running",
                needs_person: false,
              },
        });
      }
      return {
        body: {
          number: 1,
          last_event_id: "0000000000000001.0",
          sessions: Object.fromEntries(sessions),
        },
      };
    },
  ],
  ["GET", new RegExp(`^/api/v0/sessions/${ID}$`), sessionDetail],
  [
    "GET",
    new RegExp(`^/api/v0/sessions/${ID}/timeline$`),
    (input) => withSession(input, (record) => page(input.url, timelineSteps(input.world, record))),
  ],
  [
    "GET",
    new RegExp(`^/api/v0/sessions/${ID}/messages$`),
    (input) => withSession(input, (record) => page(input.url, transcript(input.world, record))),
  ],
  [
    "GET",
    new RegExp(`^/api/v0/sessions/${ID}/turn-costs$`),
    (input) => withSession(input, (record) => turnCosts(input.world, record)),
  ],
  ["GET", new RegExp(`^/api/v0/sessions/${ID}/tools/${ID}/content$`), toolContentRead],
  ["GET", new RegExp(`^/api/v0/sessions/${ID}/llm-calls/${ID}/request$`), callRequestRead],
  [
    "GET",
    new RegExp(`^/api/v0/sessions/${ID}/secrets/${ID}/${ID}$`),
    () => ({
      status: 409,
      body: problem(
        409,
        "Conflict",
        "/problems/conflict",
        "synthetic data holds no secrets to reveal",
      ),
    }),
  ],
  ["GET", /^\/api\/v0\/search$/, searchPage],
  ["GET", /^\/api\/v0\/usage\/total$/, usageTotal],
  ["GET", /^\/api\/v0\/usage\/figures$/, usageFigures],
  ["GET", /^\/api\/v0\/usage\/sessions$/, costliestSessions],
  ["GET", /^\/api\/v0\/usage\/work$/, workCosts],
  ["GET", /^\/api\/v0\/tools\/error-groups$/, errorGroupList],
  ["GET", /^\/api\/v0\/changes$/, changeMarkerList],
  [
    "GET",
    /^\/api\/v0\/alerts$/,
    ({ world, edits }) => ({
      body: {
        alerts: world.alerts,
        waits: unacknowledgedWaits(world, edits),
        wait_coverage: WAIT_COVERAGE,
      },
    }),
  ],
  [
    "POST",
    new RegExp(`^/api/v0/sessions/${ID}/looked$`),
    ({ world, edits, params, url }) => {
      const wait = liveWaits(world).find((candidate) => candidate.session_id === params[0]);
      const since = url.searchParams.get("since");
      const episode = url.searchParams.get("episode");
      if (
        wait &&
        (since === null || since === wait.since) &&
        (episode === null || episode === wait.id)
      ) {
        edits.acknowledged.set(`attention.wait:${wait.session_id}`, world.nowMs);
      }
      return { status: 204, body: null };
    },
  ],
  ["GET", /^\/api\/v0\/attention\/inbox$/, inbox],
  ["GET", /^\/api\/v0\/attention\/mutes$/, ({ edits }) => ({ body: { mutes: edits.mutes } })],
  ["POST", /^\/api\/v0\/attention\/mutes$/, addMute],
  ["DELETE", /^\/api\/v0\/attention\/mutes$/, removeMute],
  ["GET", /^\/api\/v0\/notifications$/, notifications],
  ["POST", /^\/api\/v0\/notifications$/, saveNotifications],
  ["PUT", /^\/api\/v0\/notifications\/page$/, () => ({ status: 204, body: null })],
  ["POST", /^\/api\/v0\/notifications\/snooze$/, () => ({ status: 204, body: null })],
  ["PUT", /^\/api\/v0\/notifications\/([^/]+)$/, saveNotifications],
  ["DELETE", /^\/api\/v0\/notifications\/([^/]+)$/, removeNotifications],
  ["POST", /^\/api\/v0\/notifications\/test$/, testNotifications],
  ["POST", /^\/api\/v0\/attention\/acknowledgements$/, acknowledge],
  ["DELETE", /^\/api\/v0\/attention\/acknowledgements$/, unacknowledge],
  ["GET", /^\/api\/v0\/monitors$/, ({ edits }) => ({ body: { monitors: edits.monitors } })],
  ["POST", /^\/api\/v0\/monitors$/, createMonitor],
  ["GET", /^\/api\/v0\/monitors\/activity$/, monitorActivity],
  ["PUT", new RegExp(`^/api/v0/monitors/${ID}$`), replaceMonitor],
  ["PATCH", new RegExp(`^/api/v0/monitors/${ID}$`), patchMonitor],
  ["DELETE", new RegExp(`^/api/v0/monitors/${ID}$`), deleteMonitor],
  ["POST", new RegExp(`^/api/v0/monitors/${ID}/reset$`), resetMonitor],
  ["GET", new RegExp(`^/api/v0/monitors/${ID}/runs$`), monitorRuns],
  ["GET", new RegExp(`^/api/v0/monitors/${ID}/matches$`), monitorMatches],
  ["GET", new RegExp(`^/api/v0/monitors/${ID}/changes$`), monitorChanges],
  ["GET", /^\/api\/v0\/people$/, ({ edits }) => ({ body: { items: edits.people } })],
  ["POST", /^\/api\/v0\/people$/, createPerson],
  [
    "GET",
    new RegExp(`^/api/v0/people/${ID}$`),
    ({ edits, params }) => found(edits.people.find((person) => person.id === params[0])),
  ],
  ["PUT", new RegExp(`^/api/v0/people/${ID}$`), replacePerson],
  ["DELETE", new RegExp(`^/api/v0/people/${ID}$`), deletePerson],
  ["GET", /^\/api\/v0\/harnesses$/, ({ world }) => ({ body: { harnesses: harnesses(world) } })],
  ["GET", /^\/api\/v0\/uncounted$/, uncounted],
  ["GET", /^\/api\/v0\/pipeline\/lag$/, pipelineLag],
  [
    "GET",
    /^\/api\/v0\/pipeline\/links$/,
    ({ world }) => ({
      body: {
        units_queued: world.profile.isRough ? 4_120 : 0,
        units_relinked: world.sessions.size * 3,
      },
    }),
  ],
  ["GET", /^\/api\/v0\/pipeline\/history-import$/, ({ world }) => ({ body: historyImport(world) })],
  [
    "GET",
    /^\/api\/v0\/pipeline\/replays$/,
    ({ world, url }) => ({ body: page(url, replays(world)) }),
  ],
  ["GET", /^\/api\/v0\/purges$/, ({ world, url }) => ({ body: page(url, purges(world)) })],
  [
    "GET",
    new RegExp(`^/api/v0/purges/${ID}$`),
    ({ world, params }) => found(purges(world).find((purge) => purge.id === params[0])),
  ],
  [
    "POST",
    /^\/api\/v0\/purges\/(sessions|secrets)$/,
    () => ({
      status: 404,
      body: problem(404, "Not found", "/problems/not-found", "synthetic data can't be purged"),
    }),
  ],
  [
    "GET",
    /^\/api\/v0\/prices$/,
    ({ edits, url }) => ({ body: page(url, [...edits.userPrices, ...PRICES], 100) }),
  ],
  ["POST", /^\/api\/v0\/prices$/, createPrice],
  [
    "GET",
    /^\/api\/v0\/model-aliases$/,
    ({ edits, url }) => ({ body: page(url, edits.modelAliases) }),
  ],
  ["POST", /^\/api\/v0\/model-aliases$/, createModelAlias],
  [
    "GET",
    /^\/api\/v0\/shared-accounts$/,
    ({ edits }) => ({ body: { accounts: edits.sharedAccounts } }),
  ],
  ["PUT", /^\/api\/v0\/shared-accounts$/, replaceSharedAccounts],
  ["GET", /^\/api\/v0\/quota\/extra-usage$/, ({ world }) => ({ body: extraUsage(world) })],
  ["GET", /^\/api\/v0\/quota\/route-hint$/, routeHint],
];

const SQL_SCHEMA = SqlSchema.parse(schemaCatalog);

/** Replaces `items`' contents with `next`, keeping the array the edits hold. */
function replaceItems<T>(items: T[], next: readonly T[]) {
  items.splice(0, items.length, ...next);
}

function found(item: unknown): HandlerResult {
  return item === undefined ? NOT_FOUND : { body: item };
}

/** One page of `items` after the request's `page_token`, at most its `limit`. */
function page<T>(
  url: URL,
  items: readonly T[],
  defaultLimit = 1_000,
): { items: T[]; next_page_token: string | null } {
  const offset = Number(url.searchParams.get("page_token") ?? "0") || 0;
  const limit = Number(url.searchParams.get("limit") ?? String(defaultLimit)) || defaultLimit;
  const next = offset + limit;
  return {
    items: items.slice(offset, next),
    next_page_token: next < items.length ? String(next) : null,
  };
}

function rangeOf(url: URL, world: World): { fromMs: number; toMs: number } {
  const fromMs = Date.parse(url.searchParams.get("from") ?? "");
  const toMs = Date.parse(url.searchParams.get("to") ?? "");
  return {
    fromMs: Number.isNaN(fromMs) ? world.nowMs - 7 * 24 * HOUR_MS : fromMs,
    toMs: Number.isNaN(toMs) ? world.nowMs : toMs,
  };
}

function textField(fields: Record<string, unknown>, key: string): string {
  const value = fields[key];
  return typeof value === "string" ? value : "";
}

function bodyRecord(body: unknown): Record<string, unknown> {
  return typeof body === "object" && body !== null && !Array.isArray(body)
    ? Object.fromEntries(Object.entries(body))
    : {};
}

const COUNTED = new Set([
  "scry.tokens",
  "usage.calls",
  "usage.sessions",
  "usage.cost_estimated",
  "usage.session_cost_estimated",
  "usage.unpriced_tokens",
  "usage.coverage",
  "usage.cache_read_share",
  "usage.cache_misses_after_idle",
  "usage.cache_rebuild_cost",
]);

function tableProblem(search: URLSearchParams, counted: boolean): HandlerResult | null {
  const [digits = "1", extra] = search.getAll("table");
  const table = /^\d+$/.test(digits) ? BigInt(digits) : null;
  if (
    (!counted && search.has("table")) ||
    extra !== undefined ||
    table === null ||
    table >= 2n ** 64n
  ) {
    return {
      status: 400,
      body: problem(400, "Invalid request", "/problems/invalid-request", "invalid table number"),
    };
  }
  if (table !== 1n) {
    return {
      status: 410,
      body: problem(
        410,
        "Usage table gone",
        "/problems/table-gone",
        "Read the latest usage without `table`, then refresh the view with the returned number.",
      ),
    };
  }
  return null;
}

function metricRead({ world, url, params }: RouteInput): HandlerResult {
  const { fromMs, toMs } = rangeOf(url, world);
  const search = url.searchParams;
  const request: MetricRequest = {
    metricId: params[0] ?? "",
    fromMs,
    toMs,
    bucket: search.get("bucket"),
    timeZone: search.get("time_zone") ?? "UTC",
    filters: search.getAll("filter").flatMap((filter) => {
      const colon = filter.indexOf(":");
      return colon === -1 ? [] : [[filter.slice(0, colon), filter.slice(colon + 1)] as const];
    }),
    // The client sends an empty list as one empty `group_by`, which asks for no split.
    groupBy: search.has("group_by")
      ? search.getAll("group_by").filter((dimension) => dimension !== "")
      : null,
    order: search.get("order"),
    isAscending: search.get("direction") === "ascending",
    // The server's default page.
    limit: Number(search.get("limit") ?? "100") || 100,
    offset: Number(search.get("page_token") ?? "0") || 0,
  };
  const response = readMetric(world, request);
  if (!("failed" in response)) {
    const counted = COUNTED.has(request.metricId);
    return (
      tableProblem(search, counted) ?? { body: counted ? { ...response, table: "1" } : response }
    );
  }
  return response.failed === "unknown-metric"
    ? NOT_FOUND
    : {
        status: 400,
        body: problem(
          400,
          "Invalid request",
          "/problems/invalid-request",
          `no dimension ${response.dimension} on ${request.metricId}`,
        ),
      };
}

function compileMetric(body: unknown): HandlerResult {
  const query = bodyRecord(bodyRecord(body)["query"]);
  if (COUNTED.has(textField(query, "metric_id"))) {
    return {
      status: 422,
      body: {
        ...problem(422, "Validation failed", "/problems/validation", null),
        errors: [
          {
            field: "/query/metric_id",
            message:
              "this figure comes from scry's own count and has no SQL. Use a metric query instead",
          },
        ],
      },
    };
  }
  return { body: compiledSql(body) };
}

function compiledSql(body: unknown): unknown {
  const query = bodyRecord(bodyRecord(body)["query"]);
  if (query["source"] === "sql") return { sql: textField(query, "sql"), parameters: [] };
  return {
    sql: `SELECT billing_kind, sum(cost_estimated) AS cost_estimated\nFROM usage_lines\nWHERE metric = '${textField(query, "metric_id")}' AND ts >= {from:DateTime64(3)} AND ts < {to:DateTime64(3)}\nGROUP BY billing_kind`,
    parameters: [
      {
        name: "from",
        type: "DateTime64(3)",
        default: "now() - INTERVAL 1 DAY",
        value: "now() - INTERVAL 1 DAY",
      },
      { name: "to", type: "DateTime64(3)", default: "now()", value: "now()" },
    ],
  };
}

/** What each synthetic backtest run reads, the newest run's figures a span's estimate counts. */
const BACKTEST_RUN_READ = { rows_read: 16_384, bytes_read: 411_860, elapsed_ms: 19 } as const;

/** The budgets the server refuses a backtest's span past: a minute of runs, and 8 GiB read. */
const BACKTEST_TIME_BUDGET_MS = 60_000;
const BACKTEST_READ_BUDGET_BYTES = 8 * 2 ** 30;

/**
 * Why the server refuses a backtest of `runCount` runs every `everySeconds` over `spanSeconds`, in
 * its words, at the synthetic run's time; null when it replays it.
 */
function spanRefusal(spanSeconds: number, everySeconds: number, runCount: number): string | null {
  if (spanSeconds > 7 * 86_400) return "must be at most 7 days";
  if (runCount === 0) {
    return `must be at least the monitor's period of ${everySeconds.toLocaleString("en-US")} seconds`;
  }
  const timeMs = runCount * BACKTEST_RUN_READ.elapsed_ms;
  if (timeMs <= BACKTEST_TIME_BUDGET_MS) return null;
  return `needs ${runCount.toLocaleString("en-US")} runs, about ${Math.ceil(timeMs / 1000).toLocaleString("en-US")} s at this monitor's measured rate, past the ${String(BACKTEST_TIME_BUDGET_MS / 1000)} s budget`;
}

/**
 * Each run of the draft's own schedule in the span replayed: a quiet first third, a stretch where
 * one group crosses, which fires once the draft's trigger counts it and resolves when it stops,
 * then a quiet end. A span the server refuses is refused with the server's words.
 */
function backtestResult({ world, body, url }: RouteInput): HandlerResult {
  const draft = bodyRecord(body);
  const everySeconds = typeof draft["every_seconds"] === "number" ? draft["every_seconds"] : 60;
  const spanSeconds = Number(url.searchParams.get("span_seconds") ?? everySeconds);
  // Every run at the monitor's own period.
  const runCount = Math.floor(spanSeconds / everySeconds);
  const refusal = spanRefusal(spanSeconds, everySeconds, runCount);
  if (refusal !== null) {
    return {
      status: 422,
      body: {
        ...problem(422, "Validation failed", "/problems/validation", null),
        errors: [{ field: "/span_seconds", message: refusal }],
      },
    };
  }
  const everyMs = everySeconds * 1000;
  const rangeMs =
    (typeof draft["range_seconds"] === "number" ? draft["range_seconds"] : 3600) * 1000;
  const triggerAfter =
    typeof draft["trigger_after_runs"] === "number" ? draft["trigger_after_runs"] : 1;
  const condition = bodyRecord(draft["condition"]);
  const isMatch = condition["kind"] === "match";
  const severity = condition["severity"] === "warning" ? "warning" : "critical";
  const groupBy = Array.isArray(draft["group_by"])
    ? draft["group_by"].filter((column): column is string => typeof column === "string")
    : [];
  const group = groupBy.map((dimension) => ({ dimension, value: `synthetic-${dimension}` }));
  const lastMs = Math.floor(world.nowMs / everyMs) * everyMs;
  const [crossFrom, crossTo] = [Math.floor(runCount / 3), Math.floor((runCount * 7) / 12)];
  const firedIndex = crossFrom + triggerAfter - 1;
  const runs: MonitorRun[] = Array.from({ length: runCount }, (_, index): MonitorRun => {
    const atMs = lastMs - (runCount - 1 - index) * everyMs;
    const isCrossing = index >= crossFrom && index < crossTo;
    return {
      scheduled_at: iso(atMs),
      ran_at: iso(atMs),
      range_start: iso(atMs - rangeMs),
      range_end: iso(atMs),
      status: { kind: "ok" },
      groups_returned: isCrossing ? 1 : 0,
      crossing: isCrossing ? [{ group, severity, value: isMatch ? null : 0.4 }] : [],
      alert_ids: isCrossing && index >= firedIndex ? ["6f1d8a4e-3b2c-4f5a-9e7d-1c2b3a4d5e6f"] : [],
      read: BACKTEST_RUN_READ,
    };
  });
  const episode = {
    monitor_id: "00000000-0000-0000-0000-000000000000",
    name: typeof draft["name"] === "string" ? draft["name"] : "",
    category: "behaviour",
    subject: "monitor:00000000-0000-0000-0000-000000000000",
    fingerprint: null,
    state: {
      kind: "resolved",
      alert_id: "6f1d8a4e-3b2c-4f5a-9e7d-1c2b3a4d5e6f",
      target: { kind: "group", group },
      severity,
      unit: null,
      fired_at: iso(lastMs - (runCount - 1 - firedIndex) * everyMs),
      resolved_at: iso(lastMs - (runCount - 1 - crossTo) * everyMs),
      value: isMatch ? null : 0.4,
    },
  };
  return {
    body: {
      runs,
      // The crossing stretch fires only when the trigger counts enough of its runs.
      alerts: firedIndex < crossTo ? [episode] : [],
      span_seconds: everySeconds * runCount,
      bytes_read: runCount * BACKTEST_RUN_READ.bytes_read,
      elapsed_ms: runCount * BACKTEST_RUN_READ.elapsed_ms,
      probe_elapsed_ms: BACKTEST_RUN_READ.elapsed_ms,
      probe_bytes_read: BACKTEST_RUN_READ.bytes_read,
      time_budget_ms: BACKTEST_TIME_BUDGET_MS,
      read_budget_bytes: BACKTEST_READ_BUDGET_BYTES,
    },
  };
}

/** The ClickHouse error a data set that fails reads answers a third of the SQL statements with. */
export const BAD_SQL_DETAIL =
  "Code: 47. DB::Exception: Unknown expression identifier `cost_usd` in scope SELECT session_id, cost_usd FROM sessions. Maybe you meant: ['cost_estimated']. (UNKNOWN_IDENTIFIER)";

/**
 * The app's own statements get their real shape: Home's spend by chain and starter from the call
 * facts, and a monitor preview's groups from the metric reads. Any other SQL gets one canned grid
 * with every column type the results table renders; in a data set with failing reads, a third of
 * those statements, chosen by their text, fail as ClickHouse would.
 */
function queryResult({ world, body }: RouteInput): HandlerResult {
  const request = bodyRecord(body);
  const query = bodyRecord(request["query"]);
  const groupBy = Array.isArray(request["group_by"])
    ? request["group_by"].filter((column): column is string => typeof column === "string")
    : [];
  const fromMs = Date.parse(textField(request, "range_start"));
  const toMs = Date.parse(textField(request, "range_end"));
  const range = {
    fromMs: Number.isNaN(fromMs) ? world.nowMs - 24 * HOUR_MS : fromMs,
    toMs: Number.isNaN(toMs) ? world.nowMs : toMs,
  };
  if (query["source"] === "metric") return metricGrid(world, query, groupBy, range);
  const sql = textField(query, "sql");
  if (sql.includes(" AS quota_periods")) return { body: quotaPeriodGrid(world, range, query) };
  if (sql.includes(" AS surface_points")) return { body: surfaceGrid(world, range, query) };
  if (sql.includes(" AS input_uncached_usd") && sql.includes("FROM llm_usage_lines")) {
    return { body: tokenTypeCostsGrid(world, range) };
  }
  if (groupBy.length > 0) return { body: groupGrid(world, groupBy) };
  if (world.profile.failingReads.length > 0 && rngFor(sql).chance(1 / 3)) {
    return {
      status: 400,
      body: problem(400, "Invalid request", "/problems/invalid-request", BAD_SQL_DETAIL),
    };
  }
  return { body: cannedGrid(world) };
}

const READ_STATS = { rows_read: 48_213, bytes_read: 3_918_336, elapsed_ms: 38 };

/** The first observation and latest share per reset for the expanded quota window. */
function quotaPeriodGrid(
  world: World,
  range: { fromMs: number; toMs: number },
  query: Record<string, unknown>,
): unknown {
  const params = query["parameters"];
  const values = new Map<string, string>();
  for (const param of Array.isArray(params) ? params : []) {
    const row = bodyRecord(param);
    values.set(textField(row, "name"), textField(row, "value"));
  }
  const periods = new Map<number, [number, number, number, number]>();
  for (const { tsMs, dims, values: reading } of world.quotaFacts) {
    if (
      tsMs < range.fromMs ||
      tsMs >= range.toMs ||
      dims["harness"] !== values.get("harness") ||
      dims["window"] !== values.get("window_name") ||
      (dims["account"] ?? "") !== values.get("login_id")
    )
      continue;
    const reset = reading["resets_at"];
    const used = reading["used_percent"];
    if (reset == null || used == null) continue;
    periods.set(reset, [periods.get(reset)?.[0] ?? tsMs, reset * 1000, used, tsMs]);
  }
  return {
    columns: ["quota_periods"],
    column_types: ["Array(Tuple(Int64, Int64, Nullable(Float64), Int64))"],
    rows: [[[...periods.values()]]],
    is_truncated: false,
    read: READ_STATS,
  };
}

/** Synthetic rows for Home's surface chart, using the exact bucket boundaries in the request. */
function surfaceGrid(
  world: World,
  range: { fromMs: number; toMs: number },
  query: Record<string, unknown>,
): unknown {
  const parameters = query["parameters"];
  const starts = textField(bodyRecord(Array.isArray(parameters) ? parameters[0] : null), "value")
    .slice(1, -1)
    .split(",")
    .map(Number);
  const groups = new Map<string, Map<number, number[]>>();
  const kinds = ["metered", "overflow", "included", "unknown"];
  for (const fact of world.callFacts) {
    if (fact.tsMs < range.fromMs || fact.tsMs >= range.toMs) continue;
    const surface = world.sessions.get(fact.sessionId ?? "")?.summary.entrypoint ?? "";
    const points = groups.get(surface) ?? new Map<number, number[]>();
    const index = starts.findLastIndex((at) => at <= fact.tsMs);
    if (index < 0) throw new Error("missing surface bucket");
    const point = points.get(index) ?? [index, 0, 0, 0, 0, 0];
    const column = 1 + kinds.indexOf(fact.dims["billing_kind"] ?? "unknown");
    point[column] = (point[column] ?? 0) + (fact.values["cost_estimated"] ?? 0);
    for (const kind of [
      "input_uncached",
      "cache_write_5m",
      "cache_write_1h",
      "cache_write_unspecified",
      "output",
    ]) {
      point[5] = (point[5] ?? 0) + (fact.values[kind] ?? 0);
    }
    points.set(index, point);
    groups.set(surface, points);
  }
  return {
    columns: ["surface", "bucket_count", "surface_points"],
    column_types: [
      "String",
      "Int32",
      "Array(Tuple(Int64, Float64, Float64, Float64, Float64, Float64))",
    ],
    rows: [...groups].map(([surface, points]) => [surface, starts.length, [...points.values()]]),
    is_truncated: false,
    read: READ_STATS,
  };
}

interface BucketRates {
  input_uncached: number;
  cache_read: number;
  cache_write_5m: number;
  cache_write_1h: number;
  output: number;
}

function buildRatesByModelSpeed(): Map<string, BucketRates> {
  const rates = new Map<string, BucketRates>();
  for (const price of PRICES) {
    if (price.region !== "" || price.service_tier !== "" || price.prompt_tier !== "base") continue;
    const key = `${price.model}/${price.speed}`;
    const entry = rates.get(key) ?? {
      input_uncached: 0,
      cache_read: 0,
      cache_write_5m: 0,
      cache_write_1h: 0,
      output: 0,
    };
    entry[price.bucket] = price.nano_usd_per_mtok;
    rates.set(key, entry);
  }
  return rates;
}

const RATES_BY_MODEL_SPEED = buildRatesByModelSpeed();

/** Per-token-type costs and prompt-caching API-price difference per billing kind, for Home's composition query. */
function tokenTypeCostsGrid(world: World, range: { fromMs: number; toMs: number }): unknown {
  const sums = new Map<
    string,
    {
      kind: string;
      starter: string;
      nano: number;
      inputUncached: number;
      cacheRead: number;
      cacheWrite: number;
      output: number;
      cacheReadDiff: number;
      cacheWritePremium: number;
      unpricedCacheLines: number;
    }
  >();
  for (const fact of world.callFacts) {
    if (fact.tsMs < range.fromMs || fact.tsMs >= range.toMs) continue;
    const kind = fact.dims["billing_kind"] ?? "unknown";
    const starter = fact.dims["started_by"] ?? "";
    const key = `${kind}/${starter}`;
    const entry = sums.get(key) ?? {
      kind,
      starter,
      nano: 0,
      inputUncached: 0,
      cacheRead: 0,
      cacheWrite: 0,
      output: 0,
      cacheReadDiff: 0,
      cacheWritePremium: 0,
      unpricedCacheLines: 0,
    };
    entry.nano += fact.values["cost_estimated"] ?? 0;
    const cacheReadTokens = fact.values["cache_read"] ?? 0;
    const cacheWrite5mTokens = fact.values["cache_write_5m"] ?? 0;
    const cacheWrite1hTokens = fact.values["cache_write_1h"] ?? 0;
    const hasCacheTokens = cacheReadTokens > 0 || cacheWrite5mTokens > 0 || cacheWrite1hTokens > 0;
    const unpricedLines = fact.values["unpriced_line_count"] ?? 0;
    if (unpricedLines > 0) {
      if (hasCacheTokens) entry.unpricedCacheLines += unpricedLines;
      sums.set(key, entry);
      continue;
    }
    const model = fact.dims["model"] ?? "";
    const speed = fact.dims["speed"] ?? "standard";
    const rates =
      RATES_BY_MODEL_SPEED.get(`${model}/${speed}`) ??
      RATES_BY_MODEL_SPEED.get(`${model}/standard`);
    if (rates === undefined) {
      if (hasCacheTokens) entry.unpricedCacheLines += fact.samples;
      sums.set(key, entry);
      continue;
    }
    const rawIn = ((fact.values["input_uncached"] ?? 0) * rates.input_uncached) / 1e15;
    const rawRead = (cacheReadTokens * rates.cache_read) / 1e15;
    const rawWrite =
      (cacheWrite5mTokens * rates.cache_write_5m + cacheWrite1hTokens * rates.cache_write_1h) /
      1e15;
    const rawOut = ((fact.values["output"] ?? 0) * rates.output) / 1e15;
    const rawSum = rawIn + rawRead + rawWrite + rawOut;
    // Scale each synthetic fact's per-bucket costs to its stored `cost_estimated`, so totals agree
    // with `usage.cost_estimated` across every dataset.
    const scale = rawSum > 0 ? (fact.values["cost_estimated"] ?? 0) / 1e9 / rawSum : 0;
    entry.inputUncached += rawIn * scale;
    entry.cacheRead += rawRead * scale;
    entry.cacheWrite += rawWrite * scale;
    entry.output += rawOut * scale;
    entry.cacheReadDiff +=
      ((cacheReadTokens * (rates.input_uncached - rates.cache_read)) / 1e15) * scale;
    entry.cacheWritePremium +=
      ((cacheWrite5mTokens * Math.max(0, rates.cache_write_5m - rates.input_uncached) +
        cacheWrite1hTokens * Math.max(0, rates.cache_write_1h - rates.input_uncached)) /
        1e15) *
      scale;
    sums.set(key, entry);
  }
  return {
    columns: [
      "billing_kind",
      "input_uncached_usd",
      "cache_read_usd",
      "cache_write_usd",
      "output_usd",
      "cache_read_diff_usd",
      "cache_write_premium_usd",
      "unpriced_cache_lines",
      "started_by",
      "cost_nano_usd",
    ],
    column_types: [
      "String",
      "Float64",
      "Float64",
      "Float64",
      "Float64",
      "Float64",
      "Float64",
      "Float64",
      "String",
      "Float64",
    ],
    rows: [...sums.values()].map((entry) => [
      entry.kind,
      entry.inputUncached,
      entry.cacheRead,
      entry.cacheWrite,
      entry.output,
      entry.cacheReadDiff,
      entry.cacheWritePremium,
      entry.unpricedCacheLines,
      entry.starter,
      entry.nano,
    ]),
    is_truncated: false,
    read: READ_STATS,
  };
}

/** A metric monitor's groups over the range, with each group's value and samples. */
function metricGrid(
  world: World,
  query: Record<string, unknown>,
  groupBy: readonly string[],
  range: { fromMs: number; toMs: number },
): HandlerResult {
  const filters = Array.isArray(query["filters"])
    ? query["filters"].map((filter) => {
        const fields = bodyRecord(filter);
        return [textField(fields, "dimension"), textField(fields, "value")] as const;
      })
    : [];
  const response = readMetric(world, {
    metricId: textField(query, "metric_id"),
    ...range,
    bucket: null,
    timeZone: "UTC",
    filters,
    groupBy,
    order: null,
    isAscending: false,
    limit: 1_000,
    offset: 0,
  });
  if ("failed" in response) {
    return {
      status: 422,
      body: problem(
        422,
        "Validation failed",
        "/problems/validation",
        "the metric can't be read so",
      ),
    };
  }
  const valueName = textField(query, "value_name");
  const valueAt = Math.max(
    0,
    response.values.findIndex((value) => value.name === valueName),
  );
  return {
    body: {
      columns: [...response.dimensions, "value", "samples"],
      column_types: [
        ...response.dimensions.map(() => "Nullable(String)"),
        "Nullable(Float64)",
        "UInt64",
      ],
      rows: response.series.map((series) => {
        const point = series.points[0];
        return [...series.dimensions, point?.values[valueAt] ?? null, point?.samples ?? 0];
      }),
      is_truncated: false,
      read: READ_STATS,
    },
  };
}

/** A SQL monitor's groups: a few rows labelled from the world, each with a value and samples. */
function groupGrid(world: World, groupBy: readonly string[]): unknown {
  const rng = rngFor(`${world.dataset}/${groupBy.join(",")}`);
  const recent = [...world.sessions.values()].slice(-20);
  const label = (column: string) => {
    if (column === "session_id") return rng.pick(recent).summary.id;
    return column === "harness" ? "claude-code" : rng.hex(16);
  };
  return {
    columns: [...groupBy, "value", "samples"],
    column_types: [...groupBy.map(() => "String"), "Float64", "UInt64"],
    rows: Array.from({ length: rng.int(1, 4) }, () => [
      ...groupBy.map(label),
      rng.int(3, 40),
      rng.int(3, 40),
    ]),
    is_truncated: false,
    read: READ_STATS,
  };
}

function cannedGrid(world: World): unknown {
  const sessions = [...world.sessions.values()].slice(-12);
  sessions.sort((a, b) => b.startMs - a.startMs);
  return {
    columns: [
      "demo_data",
      "session_id",
      "harness",
      "llm_calls",
      "cost_usd",
      "started_at",
      "ended_at",
      "title",
      "labels",
    ],
    column_types: [
      "String",
      "String",
      "LowCardinality(String)",
      "UInt64",
      "Decimal(18, 6)",
      "DateTime64(3)",
      "Nullable(DateTime64(3))",
      "String",
      "Map(String, String)",
    ],
    rows: sessions.map((record) => [
      "sample row, SQL not run",
      record.summary.id,
      record.summary.harness,
      record.summary.llm_call_count,
      (sumMoney(record.summary.cost_estimated_nano_usd) / 1e9).toFixed(6),
      record.summary.start.replace("T", " ").replace("Z", ""),
      record.summary.end === null ? null : record.summary.end.replace("T", " ").replace("Z", ""),
      record.summary.title,
      { project: record.summary.project ?? "", branch: record.summary.git_branch ?? "" },
    ]),
    is_truncated: false,
    read: READ_STATS,
  };
}

function sumMoney(cost: CostByBillingKind): number {
  return cost.included + cost.overflow + cost.metered + cost.unknown;
}

/** `cost` toward a request's `basis` or `rank_by`, as the server adds it: the total when absent. */
function basisMoney(cost: CostByBillingKind, basis: string | null): number {
  if (basis === "plan_value") return cost.included;
  if (basis === "spent") return cost.overflow + cost.metered;
  return sumMoney(cost);
}

function withSession(input: RouteInput, read: (record: SessionRecord) => unknown): HandlerResult {
  const record = input.world.sessions.get(input.params[0] ?? "");
  return record === undefined ? NOT_FOUND : { body: read(record) };
}

function listItem(record: SessionRecord): SessionListItem {
  return { session: record.summary, tree: record.tree };
}

const SORT_KEYS: Readonly<Record<string, (record: SessionRecord) => number | string>> = {
  started: (record) => record.startMs,
  status: (record) => record.summary.status,
  title: (record) => record.summary.title ?? "",
  harness: (record) => record.summary.harness,
  model: (record) => record.summary.models[0] ?? "",
  project: (record) => record.summary.project ?? "",
  duration: (record) => record.tree.duration_ms,
  turns: (record) => record.summary.turn_count,
  tools: (record) => record.tree.tool_call_count,
  tokens: (record) => sumOf(Object.values(record.tree.tokens), (count) => count),
  errors: (record) => record.tree.error_count,
};

/** The roots active in the request's range, and those its filters keep, in its order. */
function listedSessions({ world, url }: RouteInput): {
  inRange: SessionRecord[];
  sorted: SessionRecord[];
  sort: string;
} {
  const { fromMs, toMs } = rangeOf(url, world);
  const search = url.searchParams;
  const origin = search.get("origin") ?? "all";
  const inRange = [...world.sessions.values()].filter(
    (record) =>
      record.summary.parent_session_id === null &&
      record.startMs < toMs &&
      record.endMs >= fromMs &&
      (origin === "all" || (origin === "background") === record.summary.is_background),
  );
  const listFilter = (name: string, value: (record: SessionRecord) => string | null) => {
    const wanted = search.getAll(name);
    return (record: SessionRecord) => wanted.length === 0 || wanted.includes(value(record) ?? "");
  };
  const text = (search.get("search") ?? "").trim().toLowerCase();
  const toolFilter = search.get("tool");
  const filtered = inRange
    .filter(listFilter("harness", (record) => record.summary.harness))
    .filter(listFilter("status", (record) => record.summary.status))
    .filter(listFilter("model", (record) => record.summary.models[0] ?? null))
    .filter(listFilter("cwd", (record) => record.summary.cwd))
    .filter(listFilter("project", (record) => record.summary.project))
    .filter(
      (record) =>
        text === "" ||
        [record.summary.title ?? "", record.summary.id, record.summary.project ?? ""].some(
          (field) => field.toLowerCase().includes(text),
        ),
    )
    .filter((record) => toolFilter === null || treeRanTool(world, record, toolFilter));
  const sort = search.get("sort") ?? "started";
  const sortKey =
    sort === "cost"
      ? (record: SessionRecord) =>
          basisMoney(record.tree.cost_estimated_nano_usd, search.get("basis"))
      : (SORT_KEYS[sort] ?? SORT_KEYS["started"]);
  const direction = search.get("direction") === "asc" ? 1 : -1;
  const isRunningFirst = search.get("running_first") === "true";
  const sorted = [...filtered];
  sorted.sort((a, b) => {
    if (isRunningFirst && a.summary.is_running !== b.summary.is_running)
      return a.summary.is_running ? -1 : 1;
    const keyA = sortKey?.(a) ?? 0;
    const keyB = sortKey?.(b) ?? 0;
    const order = compareKeys(keyA, keyB);
    return order * direction || a.summary.id.localeCompare(b.summary.id);
  });
  return { inRange, sorted, sort };
}

function sessionPage(input: RouteInput): { body: unknown } {
  const { inRange, sorted, sort } = listedSessions(input);
  const { items, next_page_token } = page(input.url, sorted.map(listItem), 100);
  return {
    body: {
      as_of: iso(input.world.nowMs),
      ...(["cost", "tools", "tokens"].includes(sort)
        ? {
            table: "1",
            items: items.map((item) => ({
              ...item,
              tree_cost_usd: exactDollars(item.tree.cost_estimated_nano_usd),
              own_cost_usd: exactDollars(item.session.cost_estimated_nano_usd),
            })),
          }
        : { items }),
      next_page_token,
      session_count: sorted.length,
      facets: {
        harness: facet(inRange, (record) => record.summary.harness),
        model: facet(inRange, (record) => record.summary.models[0] ?? null),
        project: facet(inRange, (record) => record.summary.project),
        cwd: facet(inRange, (record) => record.summary.cwd),
        status: facet(inRange, (record) => record.summary.status),
      },
    },
  };
}

/** `rows` as CSV, each cell quoted. */
function csv(rows: ReadonlyArray<ReadonlyArray<string | number>>): HandlerResult {
  const line = (row: ReadonlyArray<string | number>) =>
    row.map((cell) => `"${String(cell).replaceAll('"', '""')}"`).join(",");
  const text = `${rows.map(line).join("\r\n")}\r\n`;
  return { body: null, file: { contentType: "text/csv; charset=utf-8", extension: "csv", text } };
}

// The exports hold a few of the server's columns: enough to open what the buttons save.
function sessionsCsv(input: RouteInput): HandlerResult {
  const rows = listedSessions(input).sorted.map(({ summary, tree }) => [
    summary.id,
    summary.title ?? summary.first_prompt ?? "",
    summary.harness,
    summary.project ?? "",
    summary.start,
    summary.status,
    sumMoney(tree.cost_estimated_nano_usd) / 1e9,
  ]);
  return csv([["id", "title", "harness", "project", "started", "status", "cost_usd"], ...rows]);
}

function usageCsv(input: RouteInput): HandlerResult {
  const costs = new Map<string, number>();
  for (const { summary } of listedSessions(input).sorted) {
    const key = [summary.start.slice(0, 10), summary.harness, summary.models[0] ?? ""].join("\n");
    costs.set(key, (costs.get(key) ?? 0) + sumMoney(summary.cost_estimated_nano_usd) / 1e9);
  }
  const rows = [...costs]
    .toSorted(([a], [b]) => compareKeys(a, b))
    .map(([key, cost]) => [...key.split("\n"), cost]);
  return csv([["day", "harness", "model", "cost_usd"], ...rows]);
}

function sessionMarkdown({ world, params }: RouteInput): HandlerResult {
  const record = world.sessions.get(params[0] ?? "");
  if (record === undefined) return NOT_FOUND;
  const { summary } = record;
  const sections = transcript(world, record).map(({ role, ts, content }) => {
    const blocks = content.kind === "blocks" ? content.blocks : [];
    const text = blocks.flatMap((block) => (block.type === "text" ? [block.text] : []));
    return [`## ${role}, ${ts}`, ...text].join("\n\n");
  });
  const head = [`# ${summary.title ?? summary.id}`, `- Session: \`${summary.id}\``];
  const text = [...head, ...sections].join("\n\n");
  return {
    body: null,
    file: { contentType: "text/markdown; charset=utf-8", extension: "md", text },
  };
}

function compareKeys(a: number | string, b: number | string): number {
  if (a === b) return 0;
  return a < b ? -1 : 1;
}

function facet(
  records: readonly SessionRecord[],
  value: (record: SessionRecord) => string | null,
): FacetCount[] {
  const counts = new Map<string, number>();
  for (const record of records) {
    const key = value(record) ?? "";
    counts.set(key, (counts.get(key) ?? 0) + 1);
  }
  const facets = [...counts].map(([key, sessionCount]) => ({
    value: key,
    session_count: sessionCount,
  }));
  facets.sort((a, b) => b.session_count - a.session_count || a.value.localeCompare(b.value));
  return facets;
}

/** Whether the tree under `root` ran the tool-page identity `filter`, such as `builtin:Bash`. */
function treeRanTool(world: World, root: SessionRecord, filter: string): boolean {
  const colon = filter.indexOf(":");
  const kind = filter.slice(0, colon);
  const name = filter.slice(colon + 1);
  const tree = [root, ...root.childIds.flatMap((id) => world.sessions.get(id) ?? [])];
  return tree.some(
    (record) =>
      (kind === "subagent" && record.subagentType === name) ||
      record.tools.some(
        (spec) =>
          (kind === "builtin" && spec.tool === name) ||
          (kind === "mcp" && spec.mcpServer === name) ||
          (kind === "skill" && spec.skill === name) ||
          (kind === "shell" &&
            spec.programs.some(
              ([program, subcommand]) => [program, subcommand].filter(Boolean).join(" ") === name,
            )),
      ),
  );
}

/** The one session whose id starts with `start`, as an address may name it. */
function sessionStarting(world: World, start: string): SessionRecord | undefined {
  const named = [...world.sessions.values()].filter(({ summary }) => summary.id.startsWith(start));
  return named.length === 1 ? named[0] : undefined;
}

function sessionDetail({ world, params, url }: RouteInput): HandlerResult {
  const record = world.sessions.get(params[0] ?? "") ?? sessionStarting(world, params[0] ?? "");
  if (record === undefined) return NOT_FOUND;
  const isCodex = record.summary.harness === "codex";
  const includeTree = url.searchParams.get("include_tree") === "true";
  const original =
    includeTree && record.summary.relation === "fork"
      ? world.sessions.get(record.summary.parent_session_id ?? "")?.summary
      : undefined;
  return {
    body: {
      session: record.summary,
      tree: record.tree,
      root_tree: includeTree ? rootTree(world, record) : null,
      fork_parent:
        original === undefined
          ? null
          : { title: original.title, first_prompt: original.first_prompt },
      billing: {
        provider: isCodex ? "openai" : "anthropic",
        auth_mode: authModeOf(record),
        claude_code_fast_mode_state: isCodex ? null : "available",
        claude_code_fast_mode_disabled_reason: null,
      },
      normalizer_versions: pipelineCatalog.normalizer_inputs
        .filter((input) =>
          input.streams.some((stream) => stream.startsWith(record.summary.harness)),
        )
        .map((input) => ({ stream: input.streams[0] ?? input.id, version: input.version })),
    },
  };
}

function authModeOf(record: SessionRecord): string {
  if (record.summary.harness === "codex") return "chatgpt";
  return record.summary.cost_estimated_nano_usd.metered > 0 ? "api_key" : "oauth";
}

/** The tree `record` belongs to, from its root, each parent before its children. */
function rootTree(world: World, record: SessionRecord): unknown {
  const root = world.sessions.get(record.summary.root_session_id) ?? record;
  const nodes: unknown[] = [];
  const visit = (node: SessionRecord, treeParent: string | null) => {
    nodes.push({ session: node.summary, tree: node.tree, tree_parent_session_id: treeParent });
    for (const childId of node.childIds) {
      const child = world.sessions.get(childId);
      if (child !== undefined) visit(child, node.summary.id);
    }
  };
  visit(root, null);
  return { root_session_id: root.summary.id, nodes };
}

function toolContentRead({ world, params }: RouteInput): HandlerResult {
  const record = world.sessions.get(params[0] ?? "");
  return found(record === undefined ? undefined : toolContent(world, record, params[1] ?? ""));
}

/**
 * A page of a model call's request: 50 messages unless `limit` asks otherwise, from index `start`
 * (0 when absent), with the request's `head` on the page that starts at 0 alone.
 */
function callRequestRead({ world, params, url }: RouteInput): HandlerResult {
  const record = world.sessions.get(params[0] ?? "");
  const request = record === undefined ? undefined : callRequest(world, record, params[1] ?? "");
  if (request?.status !== "recorded") return found(request);
  const start = Number(url.searchParams.get("start") ?? "0") || 0;
  const end = start + (Number(url.searchParams.get("limit") ?? "50") || 50);
  const messages = {
    status: request.status,
    total: request.total,
    own_from: request.own_from,
    items: request.items.slice(start, end),
    next_start: end < request.items.length ? end : null,
  };
  return {
    body: start === 0 && "head" in request ? { ...messages, head: request.head } : messages,
  };
}

/** The start of the session's first message, as `transcript` writes it. */
function openingOf({ summary }: SessionRecord): string {
  return summary.title ?? summary.first_prompt ?? "";
}

function searchPage({ world, url }: RouteInput): { body: unknown } {
  const { fromMs, toMs } = rangeOf(url, world);
  const query = (url.searchParams.get("q") ?? "").trim().toLowerCase();
  const matches = [...world.sessions.values()].filter(
    (record) =>
      record.startMs >= fromMs &&
      record.startMs < toMs &&
      query !== "" &&
      openingOf(record).toLowerCase().includes(query),
  );
  matches.sort((a, b) => b.startMs - a.startMs);
  const hits = matches.map((record) => ({
    message_id: rngFor(`${record.summary.id}/search`).hex(32),
    session_id: record.summary.id,
    role: "user" as const,
    is_injected: false,
    ts: record.summary.start,
    snippet: openingOf(record),
  }));
  return { body: page(url, hits, 50) };
}

function historyImport(world: World): HistoryImport {
  const isImporting = world.dataset === "new-install";
  return {
    is_importing: isImporting,
    is_waiting_for_disk: false,
    sessions_ready: isImporting ? 1_240 : world.sessions.size,
    sessions_total: isImporting ? 5_000 : world.sessions.size,
  };
}

function usageSum(facts: readonly Fact[]): UsageSum {
  const sum = (key: string) => sumOf(facts, (fact) => fact.values[key] ?? 0);
  const digits = String(sum("cost_estimated")).padStart(10, "0");
  return {
    calls: sum("calls"),
    unpriced_line_count: sum("unpriced_line_count"),
    cost_usd: `${digits.slice(0, -9)}.${digits.slice(-9)}000000`,
    input_uncached: sum("input_uncached"),
    cache_read: sum("cache_read"),
    cache_write_5m: sum("cache_write_5m"),
    cache_write_1h: sum("cache_write_1h"),
    cache_write_unspecified: sum("cache_write_unspecified"),
    output: sum("output"),
    output_reasoning: sum("output_reasoning"),
  };
}

/** The data set has one fixed table. Its number pins reads for the life of the world. */
function usageTotal({ world, url }: RouteInput): HandlerResult {
  const search = url.searchParams;
  const invalid = tableProblem(search, true);
  if (invalid) return invalid;
  const { fromMs, toMs } = rangeOf(url, world);
  const repository = search.get("repository")?.toLowerCase();
  const filters = search.getAll("filter");
  const dimensions = new Set(filters.map((filter) => filter.slice(0, filter.indexOf(":"))));
  const facts = world.callFacts.filter((fact) => {
    if (fact.tsMs < fromMs || fact.tsMs >= toMs) return false;
    for (const key of dimensions) {
      const value = fact.dims[key] ?? "";
      if (value === "" || !filters.includes(`${key}:${value}`)) return false;
    }
    if (repository === undefined) return true;
    const id = fact.sessionId ?? "";
    const root = world.sessions.get(id)?.summary.root_session_id ?? id;
    return world.sessions.get(root)?.summary.project?.toLowerCase() === repository;
  });
  const days: UsageTotal["days"] = [];
  if (search.has("time_zone") || search.get("bucket") === "1d") {
    const format = new Intl.DateTimeFormat("sv-SE", { timeZone: search.get("time_zone") ?? "UTC" });
    const grouped = new Map<string, Fact[]>();
    for (const fact of facts) {
      const day = format.format(fact.tsMs);
      const group = grouped.get(day) ?? [];
      group.push(fact);
      grouped.set(day, group);
    }
    for (const [day, group] of [...grouped].toSorted(([a], [b]) => a.localeCompare(b))) {
      days.push({ day, total: usageSum(group) });
    }
  }
  const history = historyImport(world);
  return {
    body: {
      table: "1",
      total: usageSum(facts),
      days,
      unread: { raw_records: 0, pending: history.is_importing, history, replaying: false },
    } satisfies UsageTotal,
  };
}

// The figures' metrics, in the page's order.
const FIGURE_METRICS = [
  "usage.cost_estimated",
  "scry.tokens",
  "usage.calls",
  "usage.sessions",
  "usage.cache_read_share",
  "usage.unpriced_tokens",
] as const;

/** `metric` as the server's catalog declares it. */
function catalogMetric(metric: string): (typeof METRIC_LIST.metrics)[number] {
  const info = METRIC_LIST.metrics.find((candidate) => candidate.id === metric);
  if (info === undefined) throw new Error(`cannot find metric ${metric} in the catalog`);
  return info;
}

function usageFigures({ world, url }: RouteInput): HandlerResult {
  const invalid = tableProblem(url.searchParams, true);
  if (invalid !== null) return invalid;
  const search = url.searchParams;
  const { fromMs, toMs } = rangeOf(url, world);
  const comparedFromMs = Date.parse(search.get("compared_from") ?? "");
  const comparedToMs = Date.parse(search.get("compared_to") ?? "");
  const seriesBucket = search.get("bucket") ?? "1d";
  const period = (metric: string, range: { fromMs: number; toMs: number }) => {
    const { dimensions, values } = catalogMetric(metric);
    const [value] = values;
    if (value === undefined) throw new Error(`cannot find the value of metric ${metric}`);
    // A headline keeps the dimensions every query must keep, as the server's does.
    const headline = dimensions
      .filter((dimension) => dimension.is_required)
      .map(({ name }) => name);
    // A null `group_by` keeps every dimension.
    const read = (groupBy: readonly string[] | null, bucket: string | null) => {
      const response = readMetric(world, {
        metricId: metric,
        ...range,
        bucket,
        timeZone: search.get("time_zone") ?? "UTC",
        filters: [],
        groupBy,
        order: null,
        isAscending: false,
        limit: 1_000,
        offset: 0,
      });
      if ("failed" in response) throw new Error(`cannot read figure ${metric}`);
      return { ...response, table: "1" };
    };
    const grouping = (by: string) => ({
      total: read([...headline, by], null),
      buckets: read([...headline, by], seriesBucket),
    });
    return {
      buckets: read(null, seriesBucket),
      headline: read(headline, null),
      total: read(null, null),
      // A figure whose value doesn't add (a distinct count or a rate) also answers its groupings.
      groupings: value.is_additive
        ? null
        : {
            overall: read(headline, seriesBucket),
            harness: grouping("harness"),
            model: grouping("model"),
          },
    };
  };
  const figures = FIGURE_METRICS.map((metric): UsageFigure => ({
    metric,
    current: period(metric, { fromMs, toMs }),
    compared:
      Number.isNaN(comparedFromMs) || Number.isNaN(comparedToMs)
        ? null
        : period(metric, { fromMs: comparedFromMs, toMs: comparedToMs }),
  }));
  return {
    body: {
      table: "1",
      figures,
      first_line_at: world.firstLineMs === null ? null : iso(world.firstLineMs),
    },
  };
}

interface SessionSpend {
  readonly cost: CostByBillingKind;
  readonly rebuild: CostByBillingKind;
  calls: number;
  tokens: number;
  newTokens: number;
  unpriced: number;
}

/** A ranked read's `limit`: `defaultLimit` when it's missing or zero, and at most 100. */
function cappedLimit(search: URLSearchParams, defaultLimit: number): number {
  return Math.min(100, Number(search.get("limit") ?? String(defaultLimit)) || defaultLimit);
}

/**
 * Orders two costs as the API ranks them by `rank_by`, the higher first: by the money toward its
 * basis, then by the kinds it leaves out, as the server's ranking tuple does (the total, the
 * default, then money spent and plan value; money spent, then plan value and billing unknown;
 * plan value, then money spent and billing unknown); 0 when every key is equal.
 */
function costOrder(search: URLSearchParams, a: CostByBillingKind, b: CostByBillingKind): number {
  const basis = search.get("rank_by");
  const spent = (cost: CostByBillingKind) => cost.overflow + cost.metered;
  const planValue = (cost: CostByBillingKind) => cost.included;
  const unknown = (cost: CostByBillingKind) => cost.unknown;
  const keysByBasis = new Map([
    ["spent", [spent, planValue, unknown]],
    ["plan_value", [planValue, spent, unknown]],
  ]);
  const keys = keysByBasis.get(basis ?? "") ?? [sumMoney, spent, planValue];
  return keys.map((key) => key(b) - key(a)).find((difference) => difference !== 0) ?? 0;
}

/**
 * The costliest sessions in the range, ranked by `rank_by`: the total (the default), money spent
 * or plan value.
 */
function costliestSessions({ world, url }: RouteInput): { body: unknown } {
  const { fromMs, toMs } = rangeOf(url, world);
  const search = url.searchParams;
  const isTree = search.get("tree") === "true";
  const limit = cappedLimit(search, 8);
  const spend = new Map<string, SessionSpend>();
  for (const fact of world.callFacts) {
    if (fact.tsMs < fromMs || fact.tsMs >= toMs || fact.sessionId === null) continue;
    addSpend(spend, fact.sessionId, fact);
    const record = world.sessions.get(fact.sessionId);
    if (isTree && record !== undefined && record.summary.root_session_id !== fact.sessionId) {
      addSpend(spend, `tree:${record.summary.root_session_id}`, fact);
    }
  }
  const items = [...world.sessions.values()]
    .filter(
      (record) =>
        spend.has(record.summary.id) && (!isTree || record.summary.parent_session_id === null),
    )
    .map((record): SessionCost => {
      const own = spend.get(record.summary.id);
      const descendants = spend.get(`tree:${record.summary.id}`);
      const total = (pick: (entry: SessionSpend) => number) =>
        (own === undefined ? 0 : pick(own)) + (descendants === undefined ? 0 : pick(descendants));
      const ownCost = own?.cost ?? ZERO_COST;
      const cost = isTree ? sumCosts([ownCost, descendants?.cost ?? ZERO_COST]) : ownCost;
      const rebuild = sumCosts([own?.rebuild ?? ZERO_COST, descendants?.rebuild ?? ZERO_COST]);
      return {
        session_id: record.summary.id,
        is_deleted: false,
        title: record.summary.title,
        first_prompt: record.summary.first_prompt,
        harness: record.summary.harness,
        cwd: record.summary.cwd,
        model: record.summary.models[0] ?? "unknown",
        turn_count: record.summary.turn_count,
        llm_call_count: total((entry) => entry.calls),
        token_count: total((entry) => entry.tokens),
        new_token_count: total((entry) => entry.newTokens),
        unpriced_line_count: total((entry) => entry.unpriced),
        cost_estimated_nano_usd: cost,
        cost_usd: exactDollars(cost),
        tree: isTree
          ? {
              own_cost_estimated_nano_usd: ownCost,
              own_cost_usd: exactDollars(ownCost),
              cache_rebuild_nano_usd: rebuild,
              cache_rebuild_usd: exactDollars(rebuild),
              child_session_count: record.childIds.filter((childId) => spend.has(childId)).length,
              compaction_count: record.summary.compaction_count,
              context_peak_tokens: record.summary.context_peak_tokens,
              context_window_tokens: record.summary.context_window_tokens,
            }
          : null,
      };
    });
  items.sort(
    (a, b) =>
      costOrder(search, a.cost_estimated_nano_usd, b.cost_estimated_nano_usd) ||
      a.session_id.localeCompare(b.session_id),
  );
  return (
    tableProblem(search, true) ?? { body: ranked(items, limit, Number(search.get("page_token"))) }
  );
}

/**
 * The range's costliest repositories, branches or pull requests: each call under its root session's
 * project, its branch and the pull request it opened, when that pull request came from its branch.
 * The synthetic sessions never change branch.
 */
function workCosts({ world, url }: RouteInput): { body: unknown } {
  const { fromMs, toMs } = rangeOf(url, world);
  const search = url.searchParams;
  const groupBy = search.get("group_by");
  const onlyRepository = search.get("repository")?.toLowerCase() ?? null;
  const limit = cappedLimit(search, 10);
  const groups = new Map<string, { group: WorkGroup; roots: Set<string> }>();
  const spend = new Map<string, SessionSpend>();
  const pullRequests = openedPullRequests(world);
  for (const fact of world.callFacts) {
    if (fact.tsMs < fromMs || fact.tsMs >= toMs || fact.sessionId === null) continue;
    const rootId = world.sessions.get(fact.sessionId)?.summary.root_session_id ?? fact.sessionId;
    const root = world.sessions.get(rootId)?.summary;
    const repository = root?.project?.toLowerCase() ?? null;
    if (onlyRepository !== null && repository !== onlyRepository) continue;
    const branch = root?.git_branch ?? null;
    const opened = root?.artifacts
      .filter((artifact) => artifact.kind === "pull_request")
      .find((artifact) => artifact.role === "opened");
    const pullRequest =
      opened === undefined ? undefined : pullRequests.get(opened.url.toLowerCase());
    const group = workGroup(groupBy, repository, branch, pullRequest);
    const key = JSON.stringify(group);
    const entry = groups.get(key) ?? { group, roots: new Set<string>() };
    entry.roots.add(rootId);
    groups.set(key, entry);
    addSpend(spend, key, fact);
  }
  const items = [...groups].map(([key, { group, roots }]): WorkCost => {
    const entry = spend.get(key);
    return {
      ...group,
      session_count: roots.size,
      cost_estimated_nano_usd: entry?.cost ?? ZERO_COST,
      cost_usd: exactDollars(entry?.cost),
      unpriced_line_count: entry?.unpriced ?? 0,
    };
  });
  items.sort(
    (a, b) =>
      costOrder(search, a.cost_estimated_nano_usd, b.cost_estimated_nano_usd) ||
      JSON.stringify(a).localeCompare(JSON.stringify(b)),
  );
  const ranking = ranked(items, limit, Number(search.get("page_token")));
  return (
    tableProblem(search, true) ?? {
      body: { ...ranking, is_truncated: ranking.next_page_token !== null },
    }
  );
}

/** A pull request as the work costs count it: on the repository and branch it came from. */
interface OpenedPullRequest {
  readonly repository: string | null;
  readonly branch: string | null;
  readonly pullRequest: WorkPullRequest;
}

/**
 * Each pull request a root opened, by its URL in lowercase, as the API keys one: on the repository
 * and branch of the root that opened it first, spelled as that root spelled it, with the newest
 * title.
 */
function openedPullRequests(world: World): Map<string, OpenedPullRequest> {
  const opened = [...world.sessions.values()].flatMap(({ summary }) =>
    summary.artifacts.flatMap((artifact) =>
      artifact.kind === "pull_request" && artifact.role === "opened"
        ? [{ root: summary, artifact }]
        : [],
    ),
  );
  opened.sort(
    (a, b) =>
      a.artifact.first_seen_at.localeCompare(b.artifact.first_seen_at) ||
      a.root.id.localeCompare(b.root.id),
  );
  const pullRequests = new Map<string, OpenedPullRequest>();
  for (const { root, artifact } of opened) {
    const key = artifact.url.toLowerCase();
    const first = pullRequests.get(key) ?? {
      repository: root.project?.toLowerCase() ?? null,
      branch: root.git_branch,
      pullRequest: { url: artifact.url, number: artifact.number, title: artifact.title },
    };
    pullRequests.set(key, {
      ...first,
      // An untitled link keeps the title an earlier link named, as the server's read does.
      pullRequest: { ...first.pullRequest, title: artifact.title ?? first.pullRequest.title },
    });
  }
  return pullRequests;
}

/**
 * What a call of a root in `repository` on `branch`, which opened `opened`, counts under: a pull
 * request from another branch is that branch's, so the call leads to none.
 */
function workGroup(
  groupBy: string | null,
  repository: string | null,
  branch: string | null,
  opened: OpenedPullRequest | undefined,
): WorkGroup {
  if (groupBy === "repository") return { kind: "repository", repository };
  if (groupBy !== "pull_request") return { kind: "branch", repository, branch };
  if (
    opened === undefined ||
    repository === null ||
    branch === null ||
    opened.repository !== repository ||
    opened.branch !== branch
  ) {
    return { kind: "no_pull_request" };
  }
  return { kind: "pull_request", repository, branch, pull_request: opened.pullRequest };
}

const ZERO_COST: CostByBillingKind = { included: 0, overflow: 0, metered: 0, unknown: 0 };

function addSpend(spend: Map<string, SessionSpend>, key: string, fact: Fact) {
  const entry = spend.get(key) ?? {
    cost: { ...ZERO_COST },
    rebuild: { ...ZERO_COST },
    calls: 0,
    tokens: 0,
    newTokens: 0,
    unpriced: 0,
  };
  const kind = fact.dims["billing_kind"];
  if (kind === "included" || kind === "overflow" || kind === "metered" || kind === "unknown") {
    entry.cost[kind] += fact.values["cost_estimated"] ?? 0;
    entry.rebuild[kind] += fact.values["cache_rebuild_cost"] ?? 0;
  }
  const value = (name: string) => fact.values[name] ?? 0;
  entry.calls += value("calls");
  const newTokens =
    value("output") +
    value("input_uncached") +
    value("cache_write_5m") +
    value("cache_write_1h") +
    value("cache_write_unspecified");
  entry.newTokens += newTokens;
  entry.tokens += newTokens + value("cache_read");
  entry.unpriced += value("unpriced_line_count");
  spend.set(key, entry);
}

function changeMarkerList({ world, url }: RouteInput): { body: unknown } {
  const { fromMs, toMs } = rangeOf(url, world);
  const harness = url.searchParams.get("harness");
  const markers = world.changeMarkers.filter(
    (marker) =>
      Date.parse(marker.at) >= fromMs &&
      Date.parse(marker.at) < toMs &&
      (harness === null || marker.harness === harness),
  );
  return { body: { markers, is_truncated: false } };
}

function errorGroupList({ world, url }: RouteInput): { body: unknown } {
  const { fromMs, toMs } = rangeOf(url, world);
  const isActionable = url.searchParams.get("actionable") === "true";
  const groups = world.errorGroups.filter(
    (group) =>
      Date.parse(group.last_seen_at) >= fromMs &&
      Date.parse(group.first_seen_at) < toMs &&
      (!isActionable || group.failure.kind !== "request"),
  );
  return {
    body: {
      error_groups: groups.slice(0, 50),
      is_truncated: groups.length > 50,
      probe_totals:
        groups.length === 0
          ? []
          : [
              { program: "test", subcommand: null, exit_code: 1, failure_count: 41 },
              { program: "rg", subcommand: null, exit_code: 1, failure_count: 17 },
            ],
    },
  };
}

function subjectKey(subject: InboxSubject): string {
  return `${subject.kind}:${subject.id}`;
}

const WAIT_COVERAGE =
  "Only waits visible on this machine are listed. Without hooks, some approvals are invisible. For other machines, recent shared file activity counts as live for 60 seconds.";

function liveWaits(world: World): LiveWait[] {
  if (world.dataset !== "typical") return [];
  const examples = [
    ["permission", "Needs approval", "Bash"],
    ["user_input", "Asked a question", "Which branch?"],
    ["hit_limit", "Hit a limit", null],
    ["went_on", "Went on without your answer", "Keep the changes?"],
  ] as const;
  return [...world.sessions.values()]
    .toReversed()
    .filter(({ summary }) => summary.id === summary.root_session_id)
    .toSorted((a, b) => Number(b.summary.is_running) - Number(a.summary.is_running))
    .slice(0, examples.length)
    .flatMap(({ summary }, index) => {
      const sample = examples[index];
      if (!sample) return [];
      const [wait_kind, label, detail] = sample;
      return [
        {
          id: rngFor(`attention.wait:${summary.id}`).uuid().replaceAll("-", ""),
          session_id: summary.id,
          harness: summary.harness,
          since: iso(world.nowMs - (index + 1) * 60_000),
          wait_kind,
          label,
          detail,
        },
      ];
    });
}

function waitState(wait: LiveWait): LiveSession["state"] {
  const common = {
    since: wait.since,
    label: wait.label,
    tone: "your_turn",
    needs_person: true,
  } as const;
  switch (wait.wait_kind) {
    case "permission":
      return {
        ...common,
        kind: "needs_approval",
        short: "Approval",
        icon: "hand",
        in_subagent: null,
      };
    case "user_input":
      return {
        ...common,
        kind: "asked_question",
        short: "Question",
        icon: "question",
        in_subagent: null,
      };
    case "hit_limit":
      return {
        ...common,
        kind: "hit_limit",
        short: "Limit",
        icon: "gauge",
        resets_at: null,
        continues_at: null,
      };
    case "went_on":
      return { ...common, kind: "went_on", short: "Went on", icon: "forward" };
    default: {
      const unknown: never = wait.wait_kind;
      throw new Error(`unknown wait ${String(unknown)}`);
    }
  }
}

function unacknowledgedWaits(world: World, edits: Edits): LiveWait[] {
  return liveWaits(world).filter(
    (wait) => !edits.acknowledged.has(`attention.wait:${wait.session_id}`),
  );
}

function inbox({ world, edits, url }: RouteInput): { body: unknown } {
  const { fromMs, toMs } = rangeOf(url, world);
  const muteFor = (subjects: readonly InboxSubject[]) =>
    edits.mutes.find((mute) =>
      subjects.some((subject) => subjectKey(subject) === subjectKey(mute.subject)),
    ) ?? null;
  const alertItems = world.alerts.flatMap((alert): InboxItem[] => {
    const { state } = alert;
    if ((state.kind !== "firing" && state.kind !== "pending") || alert.fingerprint === null)
      return [];
    const openedAt = state.kind === "firing" ? state.fired_at : state.pending_since;
    const sessionId =
      state.target.kind === "group"
        ? state.target.group.find((group) => group.dimension === "session_id")?.value
        : undefined;
    const session = sessionId === undefined ? undefined : world.sessions.get(sessionId);
    const subjects: InboxSubject[] = [
      { kind: "monitor", id: alert.monitor_id },
      ...(session === undefined ? [] : [{ kind: "session" as const, id: session.summary.id }]),
    ];
    const acknowledgedMs = edits.acknowledged.get(alert.fingerprint);
    return [
      {
        id: state.alert_id,
        fingerprint: alert.fingerprint,
        title: alert.name,
        is_urgent: state.severity === "critical",
        opened_at: openedAt,
        resolved_at: null,
        acknowledged_at: acknowledgedMs === undefined ? null : iso(acknowledgedMs),
        mute: muteFor(subjects),
        subjects,
        session:
          session === undefined
            ? null
            : {
                id: session.summary.id,
                harness: session.summary.harness,
                title: session.summary.title,
                first_prompt: session.summary.first_prompt,
                cwd: session.summary.cwd,
                git_branch: session.summary.git_branch,
              },
        detail: { kind: "alert", alert },
      },
    ];
  });
  const waitItems = unacknowledgedWaits(world, edits).flatMap((wait): InboxItem[] => {
    const record = world.sessions.get(wait.session_id);
    if (!record) return [];
    const fingerprint = `attention.wait:${wait.session_id}`;
    const subjects: InboxSubject[] = [{ kind: "session", id: wait.session_id }];
    return [
      {
        id: wait.id,
        fingerprint,
        title: wait.label,
        is_urgent: true,
        opened_at: wait.since,
        resolved_at: null,
        acknowledged_at: null,
        mute: muteFor(subjects),
        subjects,
        session: {
          id: record.summary.id,
          harness: record.summary.harness,
          title: record.summary.title,
          first_prompt: record.summary.first_prompt,
          cwd: record.summary.cwd,
          git_branch: record.summary.git_branch,
        },
        detail: {
          kind: "wait",
          harness: record.summary.harness,
          wait_kind: wait.wait_kind,
          tool: wait.wait_kind === "permission" ? wait.detail : null,
          question: wait.wait_kind === "permission" ? null : wait.detail,
          tool_kind: null,
          mcp_server: null,
          turn_id: null,
        },
      },
    ];
  });
  const inRange = alertItems.filter((item) => {
    const openedMs = Date.parse(item.opened_at);
    return openedMs < toMs && openedMs >= fromMs - 30 * 24 * HOUR_MS;
  });
  return { body: { items: [...waitItems, ...inRange], wait_coverage: WAIT_COVERAGE } };
}

function parseSubject(raw: unknown): InboxSubject | undefined {
  const subject = bodyRecord(raw);
  const kind = SUBJECT_KINDS.find((candidate) => candidate === subject["kind"]);
  return kind === undefined || typeof subject["id"] !== "string"
    ? undefined
    : { kind, id: subject["id"] };
}

const SUBJECT_KINDS = [
  "session",
  "turn",
  "call",
  "tool",
  "mcp_server",
  "skill",
  "monitor",
  "harness",
  "hook",
] as const;

const INVALID = {
  status: 422,
  body: problem(
    422,
    "Validation failed",
    "/problems/validation",
    "the body doesn't match the request's schema",
  ),
};

function addMute({ world, edits, body }: RouteInput): HandlerResult {
  const subject = parseSubject(bodyRecord(body)["subject"]);
  if (subject === undefined) return INVALID;
  const mutedUntil = bodyRecord(body)["muted_until"];
  replaceItems(edits.mutes, [
    ...edits.mutes.filter((mute) => subjectKey(mute.subject) !== subjectKey(subject)),
    {
      subject,
      muted_at: iso(world.nowMs),
      muted_until: typeof mutedUntil === "string" ? mutedUntil : null,
    },
  ]);
  return { status: 204, body: null };
}

function removeMute({ edits, url }: RouteInput): { status: number; body: null } {
  const key = `${url.searchParams.get("kind") ?? ""}:${url.searchParams.get("id") ?? ""}`;
  replaceItems(
    edits.mutes,
    edits.mutes.filter((mute) => subjectKey(mute.subject) !== key),
  );
  return { status: 204, body: null };
}

function notifications({ edits }: RouteInput): HandlerResult {
  return { body: { destinations: edits.notifications } };
}

/** The refusal of a body whose `address` isn't an HTTP one, or that keeps one while none is saved. */
const NO_ADDRESS: HandlerResult = {
  status: 422,
  body: {
    ...INVALID.body,
    errors: [
      { field: "/address", message: "enter an address that starts with https:// or http://" },
    ],
  },
};

/** The host of the address `body` gives, or of the saved one when it gives none. */
function addressHost(
  body: Record<string, unknown>,
  saved: NotificationSettings | undefined,
): string | undefined {
  const { address } = body;
  if (typeof address !== "string") return saved?.host;
  return /^https?:/u.test(address) && URL.canParse(address) ? new URL(address).hostname : undefined;
}

function saveNotifications(input: RouteInput): HandlerResult {
  const { edits } = input;
  const body = bodyRecord(input.body);
  const saved = edits.notifications.find((row) => row.destination_id === input.params[0]);
  const host = addressHost(body, saved);
  const parsed = NewNotificationSettings.safeParse(body);
  if (!parsed.success) return INVALID;
  if (host === undefined) return NO_ADDRESS;
  const { format, alerts, sends_waits, name, address } = parsed.data;
  const row: NotificationSettings = {
    host,
    name,
    alerts,
    format,
    sends_waits,
    wait_seconds: parsed.data.wait_seconds ?? 3,
    include_question: parsed.data.include_question ?? false,
    destination_id: saved?.destination_id ?? crypto.randomUUID(),
    last_delivery: address === null ? (saved?.last_delivery ?? null) : null,
  };
  if (saved === undefined) edits.notifications.push(row);
  else
    replaceItems(
      edits.notifications,
      edits.notifications.map((item) => (item === saved ? row : item)),
    );
  return notifications(input);
}

function removeNotifications({ edits, params }: RouteInput): { status: number; body: null } {
  replaceItems(
    edits.notifications,
    edits.notifications.filter((item) => item.destination_id !== params[0]),
  );
  return { status: 204, body: null };
}

/** Sends nothing: a test arrives, but at a `.invalid` host, which no service has. */
function testNotifications({ world, edits, body: sent }: RouteInput): HandlerResult {
  const body = bodyRecord(sent);
  const saved = edits.notifications.find((row) => row.destination_id === body["destination_id"]);
  const host = addressHost(body, saved);
  if (host === undefined) return NO_ADDRESS;
  const delivery: NotificationDelivery = {
    attempted_at: iso(world.nowMs),
    error: host.endsWith(".invalid")
      ? "scry couldn't connect to it. Check the address, that the service runs, and that this machine trusts its certificate."
      : null,
  };
  if (body["address"] === null) {
    replaceItems(
      edits.notifications,
      edits.notifications.map((settings) =>
        settings === saved ? { ...settings, last_delivery: delivery } : settings,
      ),
    );
  }
  return { body: delivery };
}

function acknowledge({ world, edits, body }: RouteInput): HandlerResult {
  const fingerprint = bodyRecord(body)["fingerprint"];
  if (typeof fingerprint !== "string") return INVALID;
  edits.acknowledged.set(fingerprint, world.nowMs);
  return { status: 204, body: null };
}

function unacknowledge({ edits, url }: RouteInput): { status: number; body: null } {
  edits.acknowledged.delete(url.searchParams.get("fingerprint") ?? "");
  return { status: 204, body: null };
}

function monitorFromBody(
  body: unknown,
  id: string,
  origin: Monitor["origin"],
): Monitor | undefined {
  const fields = bodyRecord(body);
  if (typeof fields["name"] !== "string" || typeof fields["query"] !== "object") return undefined;
  // shortcut: the body is trusted to match NewMonitor, since only the app's own editor sends it here.
  // oxlint-disable-next-line typescript/no-unsafe-type-assertion -- dev-only echo of the editor's own body, checked for its key fields above
  return { ...(fields as unknown as Omit<Monitor, "id" | "origin">), id, origin };
}

function recordChange(edits: Edits, monitorId: string, action: unknown) {
  edits.monitorChanges.set(monitorId, [
    ...(edits.monitorChanges.get(monitorId) ?? []),
    { action, changedAtMs: Date.now() },
  ]);
}

function createMonitor({ edits, body }: RouteInput): HandlerResult {
  const monitor = monitorFromBody(body, crypto.randomUUID(), { kind: "custom" });
  if (monitor === undefined) return INVALID;
  replaceItems(edits.monitors, [...edits.monitors, monitor]);
  recordChange(edits, monitor.id, { kind: "created" });
  return { status: 201, body: monitor };
}

function replaceMonitor({ edits, params, body }: RouteInput): HandlerResult {
  const existing = edits.monitors.find((monitor) => monitor.id === params[0]);
  if (existing === undefined) return NOT_FOUND;
  const origin =
    existing.origin.kind === "builtin" ? { ...existing.origin, is_edited: true } : existing.origin;
  const monitor = monitorFromBody(body, existing.id, origin);
  if (monitor === undefined) return INVALID;
  if (existing.requires_state) monitor.requires_state = existing.requires_state;
  replaceItems(
    edits.monitors,
    edits.monitors.map((candidate) => (candidate.id === existing.id ? monitor : candidate)),
  );
  recordChange(edits, existing.id, {
    kind: "edited",
    field: "query",
    before: existing.query,
    after: monitor.query,
  });
  return { body: monitor };
}

function patchMonitor({ edits, params, body }: RouteInput): HandlerResult {
  const existing = edits.monitors.find((monitor) => monitor.id === params[0]);
  if (existing === undefined) return NOT_FOUND;
  const patch = bodyRecord(body);
  const monitor: Monitor = {
    ...existing,
    ...(typeof patch["is_enabled"] === "boolean" ? { is_enabled: patch["is_enabled"] } : {}),
    ...("disabled_until" in patch
      ? {
          disabled_until:
            typeof patch["disabled_until"] === "string" ? patch["disabled_until"] : null,
        }
      : {}),
  };
  replaceItems(
    edits.monitors,
    edits.monitors.map((candidate) => (candidate.id === existing.id ? monitor : candidate)),
  );
  recordChange(
    edits,
    existing.id,
    monitor.is_enabled === existing.is_enabled
      ? { kind: "woken" }
      : { kind: monitor.is_enabled ? "turned_on" : "turned_off" },
  );
  return { body: monitor };
}

function deleteMonitor({ edits, params }: RouteInput): HandlerResult {
  const existing = edits.monitors.find((monitor) => monitor.id === params[0]);
  if (existing === undefined) return NOT_FOUND;
  if (existing.origin.kind === "builtin") {
    return {
      status: 409,
      body: problem(
        409,
        "Conflict",
        "/problems/conflict",
        "a built-in monitor can be turned off, not deleted",
      ),
    };
  }
  replaceItems(
    edits.monitors,
    edits.monitors.filter((monitor) => monitor.id !== existing.id),
  );
  return { status: 204, body: null };
}

function resetMonitor({ world, edits, params }: RouteInput): HandlerResult {
  const existing = edits.monitors.find((monitor) => monitor.id === params[0]);
  const builtin = world.monitors.find((monitor) => monitor.id === params[0]);
  if (existing === undefined || builtin === undefined) return NOT_FOUND;
  replaceItems(
    edits.monitors,
    edits.monitors.map((candidate) => (candidate.id === existing.id ? builtin : candidate)),
  );
  recordChange(edits, existing.id, { kind: "reset" });
  return { body: builtin };
}

/** Whether the monitor's newest runs crossed, failed or ran fine, from its alerts. */
function monitorOutcome(world: World, monitor: Monitor): "crossing" | "failed" | "ok" {
  if (world.profile.isRough && monitor.query.source === "sql" && monitor.name === "Agent looping")
    return "failed";
  const isFiring = world.alerts.some(
    (alert) => alert.monitor_id === monitor.id && alert.state.kind === "firing",
  );
  return isFiring ? "crossing" : "ok";
}

const RUN_OUTCOMES = {
  crossing: { kind: "crossing", severity: "critical" },
  failed: { kind: "failed" },
  ok: { kind: "ok" },
} as const;

function monitorActivity({ world, edits }: RouteInput): { body: unknown } {
  return {
    body: {
      monitors: edits.monitors.map((monitor) => {
        const outcome = monitorOutcome(world, monitor);
        const rng = rngFor(`${monitor.id}/activity`);
        return {
          monitor_id: monitor.id,
          recent_runs: Array.from({ length: 12 }, (_, index) => ({
            scheduled_at: iso(world.nowMs - (index + 1) * monitor.every_seconds * 1_000),
            outcome: RUN_OUTCOMES[outcome],
          })),
          daily_firing_counts: Array.from({ length: 7 }, (_, index) =>
            outcome === "crossing" && (index >= 5 || rng.chance(0.4)) ? rng.int(1, 24) : 0,
          ),
        };
      }),
    },
  };
}

/** The monitor's 200 latest synthetic runs, newest first. */
function syntheticRuns(world: World, monitor: Monitor): MonitorRun[] {
  const outcome = monitorOutcome(world, monitor);
  const crossing = world.alerts.flatMap((alert) =>
    alert.monitor_id === monitor.id &&
    alert.state.kind === "firing" &&
    alert.state.target.kind === "group"
      ? [
          {
            group: alert.state.target.group,
            severity: alert.state.severity,
            value: alert.state.value,
          },
        ]
      : [],
  );
  const runs = Array.from({ length: 200 }, (_, index): MonitorRun => {
    const scheduledMs = world.nowMs - (index + 1) * monitor.every_seconds * 1_000;
    return {
      scheduled_at: iso(scheduledMs),
      ran_at: iso(scheduledMs + 1_200),
      range_start: iso(scheduledMs - monitor.range_seconds * 1_000),
      range_end: iso(scheduledMs),
      status:
        outcome === "failed"
          ? {
              kind: "query_failed",
              error:
                "Code: 241. DB::Exception: Memory limit (total) exceeded: would use 3.81 GiB, maximum: 3.60 GiB. (MEMORY_LIMIT_EXCEEDED)",
            }
          : { kind: "ok" },
      groups_returned: crossing.length,
      crossing: outcome === "crossing" ? crossing : [],
      alert_ids: [],
      read:
        outcome === "failed" ? null : { rows_read: 16_384, bytes_read: 411_860, elapsed_ms: 19 },
    };
  });
  return runs;
}

function monitorRuns({ world, edits, params, url }: RouteInput): {
  status?: number;
  body: unknown;
} {
  const monitor = edits.monitors.find((candidate) => candidate.id === params[0]);
  if (monitor === undefined) return NOT_FOUND;
  const runs = syntheticRuns(world, monitor);
  const { items, next_page_token } = page(url, runs, 50);
  return {
    body: {
      runs: items,
      next_page_token,
      next_run_at: monitor.is_enabled ? iso(world.nowMs + monitor.every_seconds * 1_000) : null,
    },
  };
}

/**
 * A monitor's runs that returned rows: a built-in match monitor keeps each crossing run's rows, here
 * its key columns as the run's crossing groups name them; any other monitor keeps none.
 */
function monitorMatches({ world, edits, params, url }: RouteInput): {
  status?: number;
  body: unknown;
} {
  const monitor = edits.monitors.find((candidate) => candidate.id === params[0]);
  if (monitor === undefined) return NOT_FOUND;
  if (monitor.origin.kind !== "builtin" || monitor.condition.kind !== "match")
    return { body: { certification: { kind: "uncertified" }, runs: [], next_page_token: null } };
  const kept = syntheticRuns(world, monitor).flatMap((run) =>
    run.crossing.length === 0
      ? []
      : [
          {
            scheduled_at: run.scheduled_at,
            ran_at: run.ran_at,
            retention: {
              kind: "kept",
              columns: monitor.group_by.map((name) => ({ name, type: "String" })),
              row_count: run.crossing.length,
              rows_kept: run.crossing.length,
              rows: run.crossing.map(({ group }, ordinal) => ({
                ordinal,
                alert_id: null,
                cells: group.map(({ value }) => value),
              })),
            },
          },
        ],
  );
  const { items, next_page_token } = page(url, kept, 20);
  return {
    body: {
      certification: {
        kind: "certified",
        sql_sha256: "0".repeat(64),
        days_kept: 7,
        rows_kept_max: 100,
      },
      runs: items,
      next_page_token,
    },
  };
}

function monitorChanges({ world, edits, params, url }: RouteInput): {
  status?: number;
  body: unknown;
} {
  const monitor = edits.monitors.find((candidate) => candidate.id === params[0]);
  if (monitor === undefined) return NOT_FOUND;
  const created = { action: { kind: "created" }, changedAtMs: world.nowMs - 29 * 24 * HOUR_MS };
  const newestFirst = [created, ...(edits.monitorChanges.get(monitor.id) ?? [])];
  newestFirst.sort((a, b) => b.changedAtMs - a.changedAtMs);
  const changes = newestFirst.map((change, index) => ({
    change_id: rngFor(`${monitor.id}/change/${index}`).uuid(),
    changed_at: iso(change.changedAtMs),
    actor:
      monitor.origin.kind === "builtin" && change === created
        ? "scry"
        : (world.people[0]?.name ?? "scry"),
    action: change.action,
  }));
  const { items, next_page_token } = page(url, changes, 50);
  return { body: { changes: items, next_page_token } };
}

function personFromBody(body: unknown, id: string): Person | undefined {
  const fields = bodyRecord(body);
  const identities = Array.isArray(fields["identities"]) ? fields["identities"] : [];
  if (typeof fields["name"] !== "string") return undefined;
  const parsed = identities.flatMap((raw) => {
    const identity = bodyRecord(raw);
    const kind = IDENTITY_KINDS.find((candidate) => candidate === identity["identity_kind"]);
    return kind === undefined || typeof identity["identity"] !== "string"
      ? []
      : [{ identity: identity["identity"], identity_kind: kind }];
  });
  return { id, name: fields["name"], identities: parsed };
}

const IDENTITY_KINDS = ["email", "host", "account", "scry_person"] as const;

function createPerson({ edits, body }: RouteInput): HandlerResult {
  const person = personFromBody(body, crypto.randomUUID());
  if (person === undefined) return INVALID;
  replaceItems(edits.people, [...edits.people, person]);
  return { status: 201, body: person };
}

function replacePerson({ edits, params, body }: RouteInput): HandlerResult {
  if (!edits.people.some((person) => person.id === params[0])) return NOT_FOUND;
  const person = personFromBody(body, params[0] ?? "");
  if (person === undefined) return INVALID;
  replaceItems(
    edits.people,
    edits.people.map((candidate) => (candidate.id === person.id ? person : candidate)),
  );
  return { body: person };
}

function deletePerson({ edits, params }: RouteInput): HandlerResult {
  if (!edits.people.some((person) => person.id === params[0])) return NOT_FOUND;
  replaceItems(
    edits.people,
    edits.people.filter((person) => person.id !== params[0]),
  );
  return { status: 204, body: null };
}

function createPrice({ world, edits, body }: RouteInput): HandlerResult {
  const fields = bodyRecord(body);
  const bucket = PRICE_BUCKETS.find((candidate) => candidate === fields["bucket"]);
  if (
    typeof fields["model"] !== "string" ||
    typeof fields["nano_usd_per_mtok"] !== "number" ||
    bucket === undefined
  )
    return INVALID;
  const price: Price = {
    id: crypto.randomUUID(),
    model: fields["model"],
    bucket,
    nano_usd_per_mtok: fields["nano_usd_per_mtok"],
    speed: speedOf(fields["speed"]),
    prompt_tier: fields["prompt_tier"] === "long" ? "long" : "base",
    service_tier: typeof fields["service_tier"] === "string" ? fields["service_tier"] : "",
    region: typeof fields["region"] === "string" ? fields["region"] : "",
    effective_from:
      typeof fields["effective_from"] === "string"
        ? fields["effective_from"]
        : iso(world.nowMs).slice(0, 10),
    origin: "user",
  };
  edits.userPrices.unshift(price);
  return { status: 201, body: price };
}

function createModelAlias({ world, edits, body }: RouteInput): HandlerResult {
  const fields = bodyRecord(body);
  if (typeof fields["alias"] !== "string" || typeof fields["model"] !== "string") return INVALID;
  const alias: ModelAlias = {
    id: crypto.randomUUID(),
    alias: fields["alias"],
    model: fields["model"],
    effective_from:
      typeof fields["effective_from"] === "string"
        ? fields["effective_from"]
        : iso(world.nowMs).slice(0, 10),
    origin: "user",
  };
  replaceItems(edits.modelAliases, [...edits.modelAliases, alias]);
  return { status: 201, body: alias };
}

function replaceSharedAccounts({ edits, body }: RouteInput): HandlerResult {
  const accounts = bodyRecord(body)["accounts"];
  if (!Array.isArray(accounts)) return INVALID;
  replaceItems(
    edits.sharedAccounts,
    accounts.filter((account): account is string => typeof account === "string"),
  );
  return { body: { accounts: edits.sharedAccounts } };
}

/** What no total counts: two lines of one session, and in the rough set a line of every reason in
 * the newest sessions, with files the agent can't read. */
function uncounted({ world, url }: RouteInput): { body: unknown } {
  const { fromMs, toMs } = rangeOf(url, world);
  const sessionId = url.searchParams.get("session_id");
  const ofKind = (
    record_kind: string | null,
    reason: UncountedRecord["reason"],
    may_be_reply: boolean,
  ) => ({ record_kind, reason, may_be_reply });
  const kinds = world.profile.isRough
    ? [
        ofKind("assistant", "implausible_tokens", true),
        ofKind(null, "damaged", true),
        ofKind("assistant", "damaged", true),
        ofKind("cost-ledger", "unknown_kind", false),
        ofKind(null, "too_large", true),
      ]
    : [ofKind(null, "damaged", true), ofKind("assistant", "implausible_tokens", true)];
  const roots = [...world.sessions.values()].filter(
    (session) => session.summary.parent_session_id === null,
  );
  const sessions = world.profile.isRough ? roots.slice(-4).toReversed() : roots.slice(-3, -2);
  const records = (world.dataset === "new-install" ? [] : sessions)
    .flatMap(({ summary, startMs, endMs }, session) =>
      kinds.map((kind, index): UncountedRecord => {
        const file =
          summary.harness === "codex"
            ? `/root/.codex/sessions/rollout-${summary.id}.jsonl`
            : `/root/.claude/projects/-root-work-checkout/${summary.id}.jsonl`;
        const line = 212 * (session + 1) + 37 * index;
        return {
          id: (session * 16 + index).toString(16).padStart(32, "0"),
          at: iso(startMs + ((endMs - startMs) * (index + 1)) / (kinds.length + 1)),
          harness: summary.harness,
          session_id: summary.id,
          ...kind,
          // Codex names its replies' records otherwise.
          record_kind:
            kind.record_kind === "assistant" && summary.harness === "codex"
              ? "event_msg/token_count"
              : kind.record_kind,
          file,
          line,
          offset: line * 1_843,
        };
      }),
    )
    .filter(
      (record) =>
        Date.parse(record.at) >= fromMs &&
        Date.parse(record.at) < toMs &&
        (sessionId === null || record.session_id === sessionId),
    )
    .toSorted((a, b) => Date.parse(b.at) - Date.parse(a.at));
  const paths: UnreadPath[] =
    world.profile.isRough && sessionId === null
      ? [
          {
            path: "/root/.claude/projects/-root-work-payments-gateway/archive",
            harness: "claude-code",
            reason: "link_outside",
          },
          {
            path: "/root/.codex/sessions/2026/11/02/rollout-locked.jsonl",
            harness: "codex",
            reason: "unreadable",
          },
        ]
      : [];
  const { items, next_page_token } = page(url, records, 100);
  const replies = records.filter((record) => record.may_be_reply);
  return {
    body: {
      reply_count: replies.length,
      own_reply_count: replies.filter(
        (record) => sessionId === null || record.session_id === sessionId,
      ).length,
      next_page_token,
      record_count: records.length,
      records: items,
      paths,
    },
  };
}

function harnesses(world: World): HarnessStatus[] {
  const isNew = world.dataset === "new-install";
  const claudeSettings = [
    "CLAUDE_CODE_ENABLE_TELEMETRY",
    "OTEL_LOGS_EXPORTER",
    "OTEL_LOG_USER_PROMPTS",
    "OTEL_LOG_TOOL_DETAILS",
    "hooks.SessionStart",
    "hooks.PreToolUse",
    "hooks.PostToolUse",
    "hooks.Stop",
  ];
  const codexSettings = [
    "otel.exporter",
    "otel.log_user_prompt",
    "hooks.SessionStart",
    "hooks.PreToolUse",
    "hooks.PostToolUse",
  ];
  const isOff = (key: string) =>
    (world.profile.isRough && key.includes("PROMPT")) || (isNew && key.startsWith("hooks."));
  return [
    {
      harness: "claude-code",
      install: isNew
        ? { kind: "absent" }
        : {
            kind: "found",
            binary: "/usr/local/bin/claude",
            version: { text: "2.1.312", is_untested: false },
          },
      settings: isNew ? [] : claudeSettings.map((key) => ({ key, is_on: !isOff(key) })),
      plan: world.profile.isRough
        ? [{ file: "~/.claude/settings.json", text: '"env": {\n  "OTEL_LOG_USER_PROMPTS": "1"\n}' }]
        : [],
      streams: pipelineCatalog.streams
        .filter((entry) => entry.stream.startsWith("claude-code."))
        .map(streamOf),
    },
    {
      harness: "codex",
      install: {
        kind: "found",
        binary: "/usr/local/bin/codex",
        version: { text: "0.165.0", is_untested: isNew },
      },
      settings: codexSettings.map((key) => ({ key, is_on: !isOff(key) })),
      plan: isNew
        ? [
            {
              file: "~/.codex/config.toml",
              text: '[hooks]\nSessionStart = "scry hook codex"',
            },
          ]
        : [],
      streams: pipelineCatalog.streams
        .filter((entry) => entry.stream.startsWith("codex."))
        .map(streamOf),
    },
  ];
}

function streamOf(entry: { stream: string; role: string | null }): {
  stream: string;
  role: "session_log" | "otel" | "hooks" | "custom";
} {
  const role =
    entry.role === "session_log" || entry.role === "otel" || entry.role === "hooks"
      ? entry.role
      : "custom";
  return { stream: entry.stream, role };
}

function pipelineLag({ world }: RouteInput): { body: unknown } {
  const rng = rngFor(`${world.dataset}/lag`);
  const isRough = world.profile.isRough;
  const cursors = pipelineCatalog.cursors.map((cursor, index): CursorLag => {
    const isFailing = isRough && index % 23 === 4;
    return {
      ...cursor,
      pass: cursor.pass === "backfill" ? "backfill" : "live",
      // One cursor whose row count a rough week can't read, which the lag then leaves out.
      ...(isRough && index === 6
        ? {
            rows: null,
            rows_error:
              "Code: 241. DB::Exception: Memory limit (total) exceeded: would use 3.51 GiB, maximum: 3.50 GiB. (MEMORY_LIMIT_EXCEEDED)",
          }
        : { rows: isRough && index % 9 === 2 ? rng.int(2_000, 60_000) : 0, rows_error: null }),
      failing_since: isFailing ? iso(world.nowMs - rng.int(20, 300) * 60_000) : null,
      last_error: isFailing
        ? "Code: 252. DB::Exception: Too many parts (3001) in table core_tool_call. Merges are processing significantly slower than inserts. (TOO_MANY_PARTS)"
        : null,
    };
  });
  // Each linker version's settle loop; a rough week has one whose units keep failing to link.
  const linkers = new Map(
    cursors.flatMap(({ consumer, version }) =>
      version === null ? [] : [[`${consumer} v${String(version)}`, { consumer, version }] as const],
    ),
  );
  const settleLoops = [...linkers.values()].map(
    ({ consumer, version }, index): SettleLoopHealth => {
      const isFailing = isRough && index === 1;
      return {
        consumer,
        version,
        failing_since: isFailing ? iso(world.nowMs - rng.int(2, 30) * HOUR_MS) : null,
        last_error: isFailing
          ? "cannot link 3 of the 3 due units, the last unit 0123456789abcdef0123456789abcdef: no raw line where a row of the unit says it is"
          : null,
      };
    },
  );
  return {
    body: {
      counting_start: iso(world.nowMs - world.profile.historyMs),
      lag_rows: world.profile.lagRows,
      cursors,
      settle_loops: settleLoops,
      freshness: pipelineCatalog.streams
        .filter((entry) => world.dataset !== "new-install" || entry.stream.startsWith("codex."))
        .map((entry, index) => ({
          ...streamOf(entry),
          newest: iso(
            world.nowMs -
              (isRough && index % 4 === 1 ? rng.int(2, 9) * HOUR_MS : rng.int(5, 90) * 1_000),
          ),
        })),
      freshness_errors: isRough
        ? [
            {
              table: "raw_codex_rollout",
              error:
                "Code: 159. DB::Exception: Timeout exceeded: elapsed 60.2 seconds, maximum: 60. (TIMEOUT_EXCEEDED)",
            },
          ]
        : [],
      normalizer_inputs: pipelineCatalog.normalizer_inputs,
      replays: replays(world).filter((run) => run.ended_at === null),
    },
  };
}

function replays(world: World): ReplayRun[] {
  const rng = rngFor(`${world.dataset}/replays`);
  if (world.dataset === "new-install") return [];
  const finished: ReplayRun = {
    id: rng.uuid(),
    trigger: "version_bump",
    owner: null,
    session_id: null,
    started_at: iso(world.nowMs - 5 * 24 * HOUR_MS),
    ended_at: iso(world.nowMs - 5 * 24 * HOUR_MS + 41 * 60_000),
    steps_done: 1_284,
    steps_total: 1_284,
    stall: null,
    bumps: [
      { kind: "changed", normalizer: "claude-code.transcript", from_version: 3, to_version: 4 },
    ],
  };
  if (!world.profile.isRough) return [finished];
  return [
    {
      id: rng.uuid(),
      trigger: "all",
      owner: world.people[0]?.name ?? null,
      session_id: null,
      started_at: iso(world.nowMs - 3 * HOUR_MS),
      ended_at: null,
      steps_done: 3_912,
      steps_total: 11_840,
      stall: {
        kind: "waiting",
        reason: "the collector's queue is above its limit",
        since: iso(world.nowMs - 25 * 60_000),
      },
      bumps: [{ kind: "added", normalizer: "codex.rollout.compaction", to_version: 1 }],
    },
    finished,
  ];
}

function purges(world: World): Purge[] {
  if (world.dataset !== "typical") return [];
  const rng = rngFor(`${world.dataset}/purges`);
  const session = [...world.sessions.values()][0];
  return [
    {
      id: rng.uuid(),
      requested_at: iso(world.nowMs - 9 * 24 * HOUR_MS),
      requested_by: world.people[1]?.name ?? "scry",
      ended_at: iso(world.nowMs - 9 * 24 * HOUR_MS + 3 * 60_000),
      steps_done: 14,
      steps_total: 14,
      stall: null,
      target: {
        kind: "secret",
        rule: "github_token",
        session_count: 2,
        masked_span_count: 3,
        masked: [{ table: "core_content_messages", row_count: 3 }],
      },
    },
    ...(session === undefined
      ? []
      : [
          {
            id: rng.uuid(),
            requested_at: iso(world.nowMs - 12 * 24 * HOUR_MS),
            requested_by: world.people[0]?.name ?? "scry",
            ended_at: iso(world.nowMs - 12 * 24 * HOUR_MS + 60_000),
            steps_done: 9,
            steps_total: 9,
            stall: null,
            target: {
              kind: "session" as const,
              session_id: session.summary.id,
              deleted: [{ table: "core_session", row_count: 1 }],
            },
          },
        ]),
  ];
}

function extraUsage(world: World): ExtraUsage {
  const logins = world.accounts.filter(
    (account) =>
      account.harness === "claude-code" && world.profile.harnesses.includes("claude-code"),
  );
  return {
    readings_days: Math.max(1, Math.round(world.profile.historyMs / (24 * HOUR_MS))),
    accounts: logins.slice(0, 1).map((login) => ({
      account: login.account,
      currency: "USD",
      fetched_at: iso(world.nowMs - 6 * 60_000),
      is_enabled: world.profile.isExtraUsageOn,
      disabled_reason: world.profile.isExtraUsageOn ? null : "org_level_disabled_until",
      is_spend_limit_reached: !world.profile.isExtraUsageOn,
      is_user_disabled: false,
      monthly_limit_cents: world.profile.isExtraUsageOn ? 50_000 : null,
      since: iso(world.nowMs - 12 * 24 * HOUR_MS),
    })),
  };
}

function latestReadings(world: World): Fact[] {
  const latest = new Map<string, Fact>();
  for (const fact of world.quotaFacts) {
    const key = JSON.stringify([fact.dims["harness"], fact.dims["account"], fact.dims["window"]]);
    const previous = latest.get(key);
    if (previous === undefined || fact.tsMs >= previous.tsMs) latest.set(key, fact);
  }
  return [...latest.values()];
}

function statusLine({ world, url }: RouteInput): HandlerResult {
  const from = Date.parse(url.searchParams.get("from") ?? "");
  if (!(from <= world.nowMs)) {
    return {
      status: 400,
      body: problem(400, "Invalid request", "/problems/invalid-request", null),
    };
  }
  const facts = world.callFacts.filter((fact) => fact.tsMs >= from && fact.tsMs <= world.nowMs);
  const total = usageSum(facts);
  const paid = (kind: string) =>
    usageSum(facts.filter((fact) => (fact.dims["billing_kind"] ?? "unknown") === kind)).cost_usd;
  return {
    body: {
      // All running sessions in the synthetic state table are working with visible approvals.
      waiting: {},
      unseen_approvals: 0,
      today: {
        cost_usd:
          total.unpriced_line_count > 0 && Number(total.cost_usd) === 0 ? null : total.cost_usd,
        billing: {
          metered: paid("metered"),
          overflow: paid("overflow"),
          included: paid("included"),
          unknown: paid("unknown"),
        },
        is_incomplete: total.unpriced_line_count > 0 || historyImport(world).is_importing,
      },
      quota: latestReadings(world)
        .filter((fact) => fact.tsMs >= world.nowMs - 8 * 24 * HOUR_MS)
        .map((fact) => ({
          harness: fact.dims["harness"] ?? "claude-code",
          account: fact.dims["account"] ?? null,
          email: fact.dims["email"] ?? null,
          window: fact.dims["window"] ?? "seven_day",
          used_percent: fact.values["used_percent"] ?? null,
          resets_at: tightness(world, fact).resets_at,
          fetched_at: iso(fact.tsMs),
        })),
    } satisfies StatusLine,
  };
}

function routeHint({ world, url }: RouteInput): { body: RouteHint } {
  const wanted = url.searchParams.get("harness");
  const byAccount = new Map<string, Fact[]>();
  for (const fact of latestReadings(world)) {
    const account = fact.dims["account"] ?? "";
    byAccount.set(account, [...(byAccount.get(account) ?? []), fact]);
  }
  const options = [...byAccount.values()].flatMap((facts) => {
    const first = facts[0];
    if (first === undefined || (wanted !== null && first.dims["harness"] !== wanted)) return [];
    const windows = [
      ...facts.map((fact) => ({
        window: fact.dims["window"] ?? "seven_day",
        used_percent: fact.values["used_percent"] ?? null,
        tightness: tightness(world, fact),
      })),
      // In a rough week a Codex login's reading also names a window it gives no used share of.
      ...(world.profile.isRough && first.dims["harness"] === "codex"
        ? [
            {
              window: "one_day",
              used_percent: null,
              tightness: { kind: "runway_unknown" as const, resets_at: null },
            },
          ]
        : []),
    ];
    const byUse = [...windows];
    byUse.sort((a, b) => (b.used_percent ?? 0) - (a.used_percent ?? 0));
    const [tightest] = byUse;
    if (tightest === undefined) return [];
    return [
      {
        harness: first.dims["harness"] ?? "claude-code",
        account: first.dims["account"] ?? null,
        email: first.dims["email"] ?? null,
        tightest,
        windows,
        reason: `its ${tightest.window} window is ${Math.round(tightest.used_percent ?? 0)}% used`,
      },
    ];
  });
  options.sort((a, b) => (a.tightest.used_percent ?? 0) - (b.tightest.used_percent ?? 0));
  return {
    body: {
      options,
      readings_days: Math.max(1, Math.round(world.profile.historyMs / (24 * HOUR_MS))),
    },
  };
}

function tightness(world: World, fact: Fact): Tightness {
  const used = fact.values["used_percent"] ?? 0;
  const resetsAt = iso((fact.values["resets_at"] ?? 0) * 1_000);
  if (used >= 100) return { kind: "used_up", resets_at: resetsAt };
  const runwayHours = fact.values["runway_hours"] ?? 0;
  const hoursToReset = ((fact.values["resets_at"] ?? 0) * 1_000 - world.nowMs) / HOUR_MS;
  if (runwayHours <= 0) return { kind: "runway_unknown", resets_at: resetsAt };
  return runwayHours < hoursToReset
    ? { kind: "runs_out_before_reset", resets_at: resetsAt, runway_hours: runwayHours }
    : { kind: "lasts", resets_at: resetsAt, runway_hours: runwayHours };
}
