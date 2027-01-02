import { Monitor as MonitorSchema } from "@scry/api/model";
import type {
  Alert,
  ChangeMarker,
  CostByBillingKind,
  ErrorGroup,
  ErrorGroupFailure,
  Monitor,
  Person,
  PublishedArtifact,
  SessionSummary,
  TokenCounts,
  ToolCategory,
  ToolKind,
  TreeRollup,
} from "@scry/api/model";
import monitorCatalog from "./catalog/monitors.json" with { type: "json" };
import type { MockDataset } from "./datasets.ts";

/**
 * One synthetic world: everything a data set's API answers derive from, built from a seed so the
 * same data set gives the same ids and figures, with every time placed relative to `nowMs`.
 */
export interface World {
  readonly dataset: MockDataset;
  readonly nowMs: number;
  readonly profile: Profile;
  /** The oldest call, as Usage's "data since" reads it; null without calls. */
  readonly firstLineMs: number | null;
  readonly people: readonly Person[];
  readonly accounts: readonly Account[];
  /** Every session, oldest start first. */
  readonly sessions: ReadonlyMap<string, SessionRecord>;
  /** Model-call lines, one per session, hour it was active in and billing kind. */
  readonly callFacts: readonly Fact[];
  /** Tool calls, one per session, tool (or shell program) and outcome. */
  readonly toolFacts: readonly Fact[];
  readonly hookFacts: readonly Fact[];
  /** Quota readings, one per login, window and hour. */
  readonly quotaFacts: readonly Fact[];
  readonly errorGroups: readonly ErrorGroup[];
  /** The harness versions and models the hosts switched to, the earliest first. */
  readonly changeMarkers: readonly ChangeMarker[];
  readonly monitors: readonly Monitor[];
  /** Each monitor's state, as one alert per crossing group for a firing or pending monitor. */
  readonly alerts: readonly Alert[];
}

/** A record the metric reads aggregate: its dimensions and its values. */
export interface Fact {
  readonly tsMs: number;
  readonly sessionId: string | null;
  /** How many raw lines the fact stands for, which a metric point reports as `samples`. */
  readonly samples: number;
  readonly dims: Readonly<Record<string, string | null>>;
  readonly values: Readonly<Record<string, number>>;
}

export interface SessionRecord {
  readonly summary: SessionSummary;
  readonly tree: TreeRollup;
  readonly startMs: number;
  /** The last activity, or now for a running session. */
  readonly endMs: number;
  readonly childIds: readonly string[];
  readonly subagentType: string | null;
  readonly tools: readonly ToolSpec[];
}

interface Account {
  readonly account: string;
  readonly email: string | null;
  readonly harness: Harness;
  readonly personId: string;
}

type Harness = "claude-code" | "codex";

/** How a data set differs: its size, its harness and billing mix, and how badly things go. */
interface Profile {
  readonly seed: number;
  readonly historyMs: number;
  readonly rootSessions: number;
  /** Harnesses a root session picks from, repeated to weight the pick. */
  readonly harnesses: readonly Harness[];
  /** How much bigger than typical a session is. */
  readonly sessionScale: number;
  readonly isBillingKnown: boolean;
  /** Whether things go badly: long text, failures, slow calls and a lagging pipeline. */
  readonly isRough: boolean;
  /** Each harness's current use of its 7-day window, in percent. */
  readonly quotaUsed: Readonly<Record<Harness, number>>;
  readonly isExtraUsageOn: boolean;
  readonly firingMonitors: readonly string[];
  readonly errorGroupCount: number;
  readonly lagRows: number;
  /** The share of read paths that answer late, between 2 and 6 s. */
  readonly slowReadShare: number;
  /** Read paths that fail with the API's problem body. */
  readonly failingReads: readonly string[];
}

interface ToolSpec {
  readonly tool: string;
  readonly kind: ToolKind;
  readonly category: ToolCategory | null;
  readonly mcpServer: string | null;
  readonly skill: string | null;
  /** A shell tool's commands; a null program is one that didn't parse. */
  readonly programs: ReadonlyArray<readonly [program: string | null, subcommand: string | null]>;
}

const HOUR_MS = 3_600_000;
const DAY_MS = 24 * HOUR_MS;

const PROFILES: Readonly<Record<MockDataset, Profile>> = {
  typical: {
    seed: 7307,
    historyMs: 30 * DAY_MS,
    rootSessions: 1_140,
    harnesses: ["claude-code", "claude-code", "codex"],
    sessionScale: 1,
    isBillingKnown: true,
    isRough: false,
    quotaUsed: { "claude-code": 58, codex: 23 },
    isExtraUsageOn: true,
    firingMonitors: ["Tool failing"],
    errorGroupCount: 7,
    lagRows: 0,
    slowReadShare: 0,
    failingReads: [],
  },
  "new-install": {
    seed: 4021,
    historyMs: 2 * HOUR_MS,
    rootSessions: 3,
    harnesses: ["codex"],
    sessionScale: 0.4,
    isBillingKnown: false,
    isRough: false,
    quotaUsed: { "claude-code": 0, codex: 4 },
    isExtraUsageOn: false,
    firingMonitors: [],
    errorGroupCount: 1,
    lagRows: 0,
    slowReadShare: 0,
    failingReads: [],
  },
  rough: {
    seed: 9157,
    historyMs: 30 * DAY_MS,
    rootSessions: 8_000,
    harnesses: ["claude-code", "claude-code", "claude-code", "codex"],
    sessionScale: 3,
    isBillingKnown: true,
    isRough: true,
    quotaUsed: { "claude-code": 100, codex: 91 },
    isExtraUsageOn: false,
    firingMonitors: [
      "Tool failing",
      "Quota window nearly used",
      "Quota runs out before it resets",
      "Daily spend",
      "Session spend",
      "Unmapped records",
      "ClickHouse memory near its cap",
      "Rate-limit burst",
    ],
    errorGroupCount: 64,
    lagRows: 184_302,
    slowReadShare: 0.3,
    failingReads: [
      "/api/v0/metrics/latency.ttft_ms",
      "/api/v0/metrics/tools.context_cost",
      "/api/v0/metrics/pipeline.part_memory",
      "/api/v0/pipeline/links",
      "/api/v0/quota/extra-usage",
    ],
  },
};

/** The read paths `dataset` fails with the API's busy problem. */
export function failingReadsOf(dataset: MockDataset): readonly string[] {
  return PROFILES[dataset].failingReads;
}

/** A seeded random source: the same seed gives the same sequence. */
export interface Rng {
  /** A float in [0, 1). */
  readonly next: () => number;
  /** An integer in [min, max]. */
  readonly int: (min: number, max: number) => number;
  readonly chance: (probability: number) => boolean;
  readonly pick: <T>(items: readonly T[]) => T;
  /** One of `choices`, each as likely as its weight. */
  readonly weighted: <T>(choices: ReadonlyArray<readonly [choice: T, weight: number]>) => T;
  /** A value around `median`, skewed right: most near it, a few far above. */
  readonly skewed: (median: number, spread: number) => number;
  readonly hex: (length: number) => string;
  readonly uuid: () => string;
}

/** A random source seeded from `text`, for values that must not depend on generation order. */
export function rngFor(text: string): Rng {
  // FNV-1a over the text gives the 32-bit seed.
  let hash = 2_166_136_261;
  for (let index = 0; index < text.length; index += 1) {
    hash = Math.imul(hash ^ text.charCodeAt(index), 16_777_619);
  }
  return rngFrom(hash >>> 0);
}

function rngFrom(seed: number): Rng {
  // mulberry32: small, fast and good enough for synthetic data; never for anything secret.
  let state = seed >>> 0;
  const next = () => {
    state = (state + 0x6d_2b_79_f5) >>> 0;
    let mixed = state;
    mixed = Math.imul(mixed ^ (mixed >>> 15), mixed | 1);
    mixed ^= mixed + Math.imul(mixed ^ (mixed >>> 7), mixed | 61);
    return ((mixed ^ (mixed >>> 14)) >>> 0) / 4_294_967_296;
  };
  const int = (min: number, max: number) => min + Math.floor(next() * (max - min + 1));
  const hex = (length: number) =>
    Array.from({ length }, () => Math.floor(next() * 16).toString(16)).join("");
  const pick = <T>(items: readonly T[]): T => {
    const item = items[Math.floor(next() * items.length)];
    if (item === undefined) throw new Error("cannot pick from an empty list");
    return item;
  };
  return {
    next,
    int,
    hex,
    pick,
    chance: (probability) => next() < probability,
    weighted: (choices) => {
      let left = next() * sumOf(choices, ([, weight]) => weight);
      for (const [choice, weight] of choices) {
        left -= weight;
        if (left < 0) return choice;
      }
      const last = choices.at(-1);
      if (last === undefined) throw new Error("cannot pick from no choices");
      return last[0];
    },
    skewed: (median, spread) => median * Math.exp((next() + next() + next() - 1.5) * spread),
    uuid: () => `${hex(8)}-${hex(4)}-4${hex(3)}-${pick(["8", "9", "a", "b"])}${hex(3)}-${hex(12)}`,
  };
}

/** The sum of `value` over `items`. */
export function sumOf<T>(items: readonly T[], value: (item: T) => number): number {
  let total = 0;
  for (const item of items) total += value(item);
  return total;
}

/** ISO 8601 with milliseconds, as the API writes times. */
export function iso(ms: number): string {
  return new Date(ms).toISOString();
}

// The world's vocabulary: invented people, repositories, tools and titles.
const PEOPLE = [
  { name: "Odile Achterberg", email: "odile@larkspur.example", host: "lark-ws-04" },
  { name: "Kwabena Lindqvist", email: "kwabena@larkspur.example", host: "lark-ws-11" },
  { name: "Rosalind Petrakis", email: "rosalind@larkspur.example", host: "lark-build-2" },
] as const;

/** The person who pays per token: their Claude Code calls are metered. */
const METERED_PERSON = 2;

const REPOSITORIES = ["ledgerline", "tern-api", "quayside-web", "brine-infra", "ostrich-cli"];

const MODELS: Readonly<Record<Harness, readonly string[]>> = {
  "claude-code": ["claude-opus-5-5", "claude-opus-5-5", "claude-sonnet-5-5"],
  codex: ["gpt-6.1-sol", "gpt-6.1-sol", "gpt-6-astra", "gpt-5.6-terra"],
};

const SUBAGENT_MODEL = "claude-haiku-5-5";

/** A model the price table lacks in a rough week, so its lines show as unpriced. */
const UNPRICED_MODEL = "gpt-5.6-terra";

/** US dollars per million tokens: uncached input, output, cache read, 5-minute and 1-hour cache writes. */
const PRICES: Readonly<Record<string, readonly [number, number, number, number, number]>> = {
  "claude-opus-5-5": [5, 25, 0.5, 6.25, 10],
  "claude-sonnet-5-5": [3, 15, 0.3, 3.75, 6],
  "claude-haiku-5-5": [1, 5, 0.1, 1.25, 2],
  "gpt-6.1-sol": [1.75, 14, 0.175, 0, 0],
  "gpt-6-astra": [1.25, 10, 0.125, 0, 0],
  "gpt-5.6-terra": [0.4, 3.2, 0.04, 0, 0],
};

const VERBS = [
  "Fix",
  "Add",
  "Refactor",
  "Investigate",
  "Port",
  "Speed up",
  "Document",
  "Review",
  "Split",
  "Harden",
];

const OBJECTS = [
  "the settlement batch exporter",
  "retry backoff in the webhook relay",
  "pagination on ledger search",
  "the auth middleware",
  "cold start in the SSR worker",
  "Terraform provider pins",
  "the CSV importer's streaming parser",
  "flaky reconciliation snapshot test",
  "currency rounding in invoice totals",
  "the config loader",
  "rate limits on the public search endpoint",
  "the nightly backup verification job",
  "dark mode tokens",
  "Postgres index on settlement_lines",
];

const PROMPT_OPENERS = ["can you", "please", "let's", "we need to"];

const PROMPT_DETAILS = [
  "it broke after the last deploy",
  "keep the public API as it is",
  "check what the last PR changed first",
  "and write a test that fails without it",
  "the on-call notes have the details",
];

const LONG_TITLE_TAIL =
  " and then reconcile every downstream consumer of the settlement ledger, including the quarterly export, the auditor's read replica, the webhook relay's dead-letter queue and the three dashboards that still read the legacy column names";

const SUBAGENT_TYPES = ["Explore", "code-reviewer", "test-runner", "general-purpose"];

const LONG_MCP_TOOL =
  "mcp__larkspur-observability-gateway__query_distributed_trace_spans_by_service_and_operation_name";

const SHELL_PROGRAMS = [
  ["git", "status"],
  ["git", "diff"],
  ["git", "commit"],
  ["git", "push"],
  ["cargo", "test"],
  ["cargo", "clippy"],
  ["pnpm", "test"],
  ["rg", null],
  ["sed", null],
  ["gh", "pr"],
  ["just", "check"],
  ["python", null],
  ["uv", "run"],
  ["ls", null],
  [null, null],
] as const;

const TOOLS: Readonly<Record<Harness, readonly ToolSpec[]>> = {
  "claude-code": [
    { ...tool("Bash", "builtin", "shell"), programs: SHELL_PROGRAMS },
    tool("Read", "builtin", "file_read"),
    tool("Edit", "builtin", "file_edit"),
    tool("Write", "builtin", "file_write"),
    tool("Grep", "builtin", "code_search"),
    tool("Glob", "builtin", "code_search"),
    tool("WebFetch", "builtin", "web_fetch"),
    tool("TodoWrite", "builtin", "plan"),
    { ...tool("mcp__github__get_pull_request", "mcp", null), mcpServer: "github" },
    { ...tool("mcp__docs-index__search", "mcp", null), mcpServer: "docs-index" },
    { ...tool("Skill", "skill", null), skill: "release-notes" },
  ],
  codex: [
    { ...tool("shell", "builtin", "shell"), programs: SHELL_PROGRAMS },
    tool("apply_patch", "builtin", "file_edit"),
    tool("update_plan", "builtin", "plan"),
    tool("web_search", "builtin", "web_search"),
    tool("view_image", "builtin", "image"),
  ],
};

function tool(name: string, kind: ToolKind, category: ToolCategory | null): ToolSpec {
  return { tool: name, kind, category, mcpServer: null, skill: null, programs: [] };
}

/** The world of `dataset` at `nowMs`; pure, so the same arguments give the same world. */
export function buildWorld(dataset: MockDataset, nowMs: number): World {
  const profile = PROFILES[dataset];
  const rng = rngFrom(profile.seed);
  const people = PEOPLE.map(({ name, email, host }): Person => ({
    id: rng.uuid(),
    name,
    identities: [
      { identity: email, identity_kind: "email" },
      { identity: host, identity_kind: "host" },
    ],
  }));
  const accounts = people.flatMap((person, index): Account[] => {
    const email = PEOPLE[index]?.email ?? null;
    return [
      {
        account: rng.uuid(),
        email: profile.isBillingKnown ? email : null,
        harness: "claude-code",
        personId: person.id,
      },
      { account: rng.uuid(), email, harness: "codex", personId: person.id },
    ];
  });
  const builder = sessionBuilder({ rng, profile, nowMs, people, accounts });
  for (let index = 0; index < profile.rootSessions; index += 1) {
    builder.addRoot();
  }
  const sessions = builder.finish();
  const monitors = monitorList(rng);
  return {
    dataset,
    nowMs,
    profile,
    firstLineMs: oldestMs(builder.callFacts),
    people,
    accounts,
    sessions,
    callFacts: builder.callFacts,
    toolFacts: builder.toolFacts,
    hookFacts: builder.hookFacts,
    quotaFacts: quotaFacts({ profile, nowMs, accounts }),
    errorGroups: errorGroups({ rng, profile, nowMs, sessions }),
    changeMarkers: changeMarkers(dataset, { profile, nowMs }),
    monitors,
    alerts: alerts({ rng, profile, nowMs, monitors, sessions }),
  };
}

function oldestMs(facts: readonly Fact[]): number | null {
  let oldest: number | null = null;
  for (const fact of facts) if (oldest === null || fact.tsMs < oldest) oldest = fact.tsMs;
  return oldest;
}

interface BuildContext {
  readonly rng: Rng;
  readonly profile: Profile;
  readonly nowMs: number;
  readonly people: readonly Person[];
  readonly accounts: readonly Account[];
}

type BillingKind = keyof CostByBillingKind;

export const BILLING_KINDS = ["included", "overflow", "metered", "unknown"] as const;

const TOKEN_BUCKETS = [
  "input_uncached",
  "cache_read",
  "cache_write_5m",
  "cache_write_1h",
  "cache_write_unspecified",
  "output",
] as const;

const ZERO_COST: CostByBillingKind = { included: 0, overflow: 0, metered: 0, unknown: 0 };

const ZERO_TOKENS: TokenCounts = {
  input_uncached: 0,
  cache_read: 0,
  cache_write_5m: 0,
  cache_write_1h: 0,
  cache_write_unspecified: 0,
  output: 0,
};

interface SessionDraft {
  readonly summary: SessionSummary;
  readonly startMs: number;
  readonly endMs: number;
  readonly subagentType: string | null;
  readonly tools: readonly ToolSpec[];
  readonly childIds: string[];
}

interface NewSession {
  readonly harness: Harness;
  readonly personIndex: number;
  readonly startMs: number;
  readonly model: string;
  readonly parent: SessionDraft | null;
  readonly relation: SessionSummary["relation"];
  readonly subagentType: string | null;
  readonly sizeScale: number;
}

/** What the calls of one session add up to, for its summary. */
interface CallTotals {
  readonly tokens: TokenCounts;
  readonly cost: CostByBillingKind;
  readonly unpricedLineCount: number;
  readonly costReported: number;
}

/** What the tool calls of one session add up to, for its summary. */
interface ToolTotals {
  readonly failed: number;
  readonly denied: number;
  readonly waitCount: number;
  readonly waitMs: number;
}

function sessionBuilder(context: BuildContext) {
  const { rng, profile, nowMs } = context;
  const drafts = new Map<string, SessionDraft>();
  const callFacts: Fact[] = [];
  const toolFacts: Fact[] = [];
  const hookFacts: Fact[] = [];
  const startOfHistory = nowMs - profile.historyMs;

  // Sessions start mostly in each day's twelve hours before now's hour, and more on recent days.
  // Hours count back from now, never from the clock, so a later now shifts the same world.
  const startTime = () => {
    for (;;) {
      const startMs = Math.round(startOfHistory + rng.next() * profile.historyMs);
      const isWorkingHour = Math.floor((nowMs - startMs) / HOUR_MS) % 24 < 12;
      const recency = 0.55 + (0.45 * (startMs - startOfHistory)) / profile.historyMs;
      if (rng.chance((isWorkingHour ? 1 : 0.2) * recency)) return startMs;
    }
  };

  const billingKindFor = (harness: Harness, personIndex: number): BillingKind => {
    if (!profile.isBillingKnown) return "unknown";
    if (harness === "codex")
      return rng.weighted([
        ["included", 0.85],
        ["unknown", 0.15],
      ]);
    if (personIndex === METERED_PERSON) return "metered";
    return rng.weighted([
      ["included", 0.88],
      ["unknown", 0.12],
    ]);
  };

  // A Claude Code plan past its limit bills the rest of a session as overflow.
  const overflowShareFor = (harness: Harness, billingKind: BillingKind): number => {
    if (billingKind !== "included" || harness !== "claude-code") return 0;
    if (profile.quotaUsed["claude-code"] >= 100) return 0.85;
    return rng.chance(0.15) ? 0.5 : 0;
  };

  /** The session's calls, one fact per active hour and billing kind. */
  const addCalls = (input: {
    id: string;
    session: NewSession;
    account: Account | undefined;
    personId: string;
    callCount: number;
    endMs: number;
    billingKind: BillingKind;
  }): CallTotals => {
    const { id, session, account, personId, callCount, endMs, billingKind } = input;
    const { harness, model, startMs, subagentType } = session;
    const overflowShare = overflowShareFor(harness, billingKind);
    const hours = Math.max(1, Math.ceil((endMs - startMs) / HOUR_MS));
    const tokens = { ...ZERO_TOKENS };
    const cost = { ...ZERO_COST };
    // A rough week runs long contexts that rebuild their cache often.
    const contextScale = profile.isRough ? 9 : 1;
    let remainingCalls = callCount;
    let unpricedLineCount = 0;
    let costReported = 0;
    for (let hour = 0; hour < hours && remainingCalls > 0; hour += 1) {
      const isLastHour = hour === hours - 1;
      const sliceCalls = isLastHour
        ? remainingCalls
        : Math.max(0, Math.min(remainingCalls, Math.floor(callCount / hours) + rng.int(-1, 1)));
      remainingCalls -= sliceCalls;
      if (sliceCalls === 0) continue;
      const sliceTokens =
        harness === "codex"
          ? codexTokens(sliceCalls, contextScale)
          : claudeTokens(sliceCalls, contextScale);
      const slicePrice = linePrice(model, sliceTokens);
      const isUnpriced = profile.isRough && model === UNPRICED_MODEL && rng.chance(0.3);
      const sliceCost = { ...ZERO_COST };
      if (isUnpriced) {
        unpricedLineCount += sliceCalls;
      } else {
        const overflowPart = Math.round(slicePrice * overflowShare);
        sliceCost[billingKind] = slicePrice - overflowPart;
        sliceCost.overflow += overflowPart;
      }
      for (const bucket of TOKEN_BUCKETS) tokens[bucket] += sliceTokens[bucket];
      for (const kind of BILLING_KINDS) cost[kind] += sliceCost[kind];
      const reported = harness === "claude-code" ? Math.round(slicePrice * 1.02) : 0;
      costReported += reported;
      const startedBy = startedByFor(harness, subagentType);
      const requestMs =
        rng.skewed(model.includes("opus") ? 9_400 : 5_100, 0.4) * (profile.isRough ? 1.8 : 1);
      const errorCount = rng.chance(profile.isRough ? 0.25 : 0.05) ? rng.int(1, 4) : 0;
      // A cache write after an idle gap rebuilt the prompt cache.
      const rebuilt =
        harness === "claude-code" && rng.chance(0.2)
          ? linePrice(model, { ...ZERO_TOKENS, cache_write_5m: sliceTokens.cache_write_5m })
          : 0;
      const tsMs = Math.min(startMs + hour * HOUR_MS + rng.int(0, 50) * 60_000, endMs);
      const kinds = isUnpriced
        ? [billingKind]
        : BILLING_KINDS.filter((kind) => sliceCost[kind] > 0);
      for (const kind of kinds) {
        const share = isUnpriced ? 1 : sliceCost[kind] / slicePrice;
        const kindCalls = Math.max(1, Math.round(sliceCalls * share));
        callFacts.push({
          tsMs,
          sessionId: id,
          samples: kindCalls,
          dims: {
            model,
            harness,
            speed: model.includes("opus") && rng.chance(0.06) ? "fast" : "standard",
            billing_kind: kind,
            account: profile.isBillingKnown ? (account?.account ?? null) : null,
            account_kind: profile.isBillingKnown && account !== undefined ? "login" : null,
            email: account?.email ?? null,
            started_by: startedBy,
            source: "recorded",
            person_id: personId,
            session_id: id,
            subagent_type: subagentType,
            provider: harness === "codex" ? "openai" : "anthropic",
            status: isUnpriced ? "unpriced" : "priced",
          },
          values: {
            cost_estimated: sliceCost[kind],
            calls: kindCalls,
            call_count: kindCalls,
            ...scaledTokens(sliceTokens, kindCalls / sliceCalls),
            cost_reported: Math.round((reported * kindCalls) / sliceCalls),
            cache_rebuild_cost: kind === billingKind ? rebuilt : 0,
            request_ms: requestMs,
            ttft_ms: requestMs * rng.next() * 0.3 + 600,
            tokens_per_s: rng.skewed(harness === "codex" ? 92 : 64, 0.3),
            error_count: errorCount,
            failed_attempt_count: errorCount,
            attempts: 1 + errorCount / kindCalls,
            slow_count: requestMs > 15_000 ? kindCalls : 0,
            timed_count: kindCalls,
            ttft_count: Math.round(kindCalls * 0.92),
            context_tokens: Math.round(sliceTokens.cache_read / sliceCalls),
            unpriced_line_count: isUnpriced ? kindCalls : 0,
            priced_line_count: isUnpriced ? 0 : kindCalls,
            misses: rebuilt > 0 ? 1 : 0,
          },
        });
      }
    }
    return { tokens, cost, unpricedLineCount, costReported };
  };

  const codexTokens = (calls: number, contextScale: number): TokenCounts => ({
    input_uncached: Math.round(calls * rng.skewed(5_200, 0.6)),
    cache_read: Math.round(calls * Math.min(350_000, rng.skewed(42_000, 0.5) * contextScale)),
    cache_write_5m: 0,
    cache_write_1h: 0,
    cache_write_unspecified: 0,
    output: Math.round(calls * rng.skewed(820, 0.6)),
  });

  const claudeTokens = (calls: number, contextScale: number): TokenCounts => ({
    input_uncached: Math.round(calls * rng.int(4, 38)),
    cache_read: Math.round(calls * Math.min(900_000, rng.skewed(74_000, 0.5) * contextScale)),
    cache_write_5m: Math.round(calls * rng.skewed(2_900, 0.7) * Math.sqrt(contextScale)),
    cache_write_unspecified: 0,
    cache_write_1h: rng.chance(0.1) ? Math.round(calls * rng.skewed(1_800, 0.5)) : 0,
    output: Math.round(calls * rng.skewed(640, 0.6)),
  });

  const startedByFor = (harness: Harness, subagentType: string | null): string | null => {
    if (harness === "codex") return rng.chance(0.6) ? null : "person";
    return subagentType !== null || rng.chance(0.18) ? "harness" : "person";
  };

  /** The session's tool calls, one fact per tool (or shell program) and outcome. */
  const addToolCalls = (input: {
    id: string;
    tools: readonly ToolSpec[];
    harness: Harness;
    personId: string;
    billingKind: BillingKind;
    toolCallCount: number;
    startMs: number;
    endMs: number;
  }): ToolTotals => {
    const { id, tools, harness, personId, billingKind, toolCallCount, startMs, endMs } = input;
    const failureRate = profile.isRough ? 0.09 : 0.035;
    const totals = { failed: 0, denied: 0, waitCount: 0, waitMs: 0 };
    for (const spec of tools) {
      const share = TOOL_SHARE[spec.category ?? "other"] ?? 0.08;
      const calls = Math.max(1, Math.round(toolCallCount * share * rng.next() * 2));
      const programs =
        spec.programs.length === 0 ? [null] : [rng.pick(spec.programs), rng.pick(spec.programs)];
      for (const program of programs) {
        const programCalls = Math.max(1, Math.round(calls / programs.length));
        const failed = rng.chance(0.6)
          ? Math.round(programCalls * failureRate * rng.next() * 2)
          : 0;
        const denied = rng.chance(0.08) ? 1 : 0;
        const waits = rng.chance(0.15) ? rng.int(1, 3) : 0;
        const waitMs = waits * rng.skewed(14_000, 0.8);
        totals.failed += failed;
        totals.denied += denied;
        totals.waitCount += waits;
        totals.waitMs += Math.round(waitMs);
        const outcomes = [
          ["ok", programCalls - failed - denied],
          ["error", failed],
          ["denied", denied],
        ] as const;
        for (const [status, count] of outcomes) {
          if (count <= 0) continue;
          const durationMs = rng.skewed(spec.category === "shell" ? 2_400 : 140, 0.9);
          const contextTokens =
            count * rng.skewed(spec.category === "file_read" ? 1_900 : 700, 0.7);
          toolFacts.push({
            tsMs: startMs + rng.next() * (endMs - startMs),
            sessionId: id,
            samples: count,
            dims: {
              harness,
              tool: spec.tool,
              kind: spec.kind,
              category: spec.category,
              mcp_server: spec.mcpServer,
              skill: spec.skill,
              subagent_type: null,
              status,
              error_type: status === "error" && harness === "claude-code" ? "ShellError" : null,
              exit_code: exitCodeFor(status, program),
              permission_decision: decisionFor(status, spec),
              decision_source: decisionSourceFor(status, spec),
              bash_command_class: program === null ? null : commandClassFor(program[0]),
              // Each fact is one command, so its program is the call's lead program.
              lead_program: program === null ? null : (program[0] ?? "unparsed"),
              person_id: personId,
              program: program?.[0] ?? null,
              subcommand: program?.[1] ?? null,
              parse_status: parseStatusFor(program),
              wait_kind: waits > 0 ? "permission" : null,
              billing_kind: billingKind,
            },
            values: {
              call_count: count,
              run_count: count,
              failure_count: status === "error" ? count : 0,
              denied_count: status === "denied" ? count : 0,
              duration_ms: durationMs,
              execution_ms: durationMs * 0.8,
              result_bytes: rng.skewed(3_200, 1),
              permission_check_ms: rng.skewed(40, 1),
              context_tokens: contextTokens,
              measured_call_count: count,
              cost_estimated: Math.round(contextTokens * 3),
              unpriced_call_count: 0,
              wait_count: status === "ok" ? waits : 0,
              wait_ms: status === "ok" ? waitMs : 0,
            },
          });
        }
      }
    }
    return totals;
  };

  const exitCodeFor = (
    status: string,
    program: readonly [string | null, string | null] | null,
  ): string | null => {
    if (program === null) return null;
    return status === "error" ? String(rng.pick([1, 1, 2, 101, 128])) : "0";
  };

  /** The session's hook runs, one fact each. */
  const addHookRuns = (input: {
    id: string;
    harness: Harness;
    personId: string;
    startMs: number;
    endMs: number;
  }): number => {
    const { id, harness, personId, startMs, endMs } = input;
    const runCount = harness === "claude-code" ? rng.int(2, 12) : 0;
    if (runCount === 0) return 0;
    // One fact per outcome of the session's one hook, so a huge world stays small.
    const failed = Math.round(runCount * rng.next() * (profile.isRough ? 0.36 : 0.12));
    const event = rng.pick([
      "PreToolUse",
      "PostToolUse",
      "Stop",
      "SessionStart",
      "UserPromptSubmit",
    ]);
    const command = rng.pick(["scry hook", "prettier --write", "./.hooks/guard-secrets.sh"]);
    const outcomes = [
      ["ok", runCount - failed],
      ["error", failed],
    ] as const;
    for (const [status, count] of outcomes) {
      if (count === 0) continue;
      hookFacts.push({
        tsMs: startMs + rng.next() * (endMs - startMs),
        sessionId: id,
        samples: count,
        dims: {
          harness,
          event,
          command,
          status,
          exit_code: status === "error" ? "1" : "0",
          person_id: personId,
          match_query: null,
        },
        values: {
          run_count: count,
          event_count: count,
          hook_count: count,
          failure_count: status === "error" ? count : 0,
          blocking_count: 0,
          non_blocking_error_count: status === "error" ? count : 0,
          cancelled_count: 0,
          duration_ms: rng.skewed(180, 0.8),
        },
      });
    }
    return runCount;
  };

  const workingFolder = (repository: string, branch: string, isLong: boolean): string => {
    const worktree = `/work/.worktrees/${repository}/${branch.replaceAll("/", "-")}`;
    if (isLong) {
      return `${worktree}-reconcile-settlement-ledger-consumers/services/settlement-reconciliation/crates/ledger-export/src`;
    }
    return rng.chance(0.3) ? worktree : `/work/${repository}`;
  };

  const statusFor = (isRunning: boolean): SessionSummary["status"] => {
    if (isRunning) return "unknown";
    return rng.weighted([
      ["ok", 0.9],
      ["error", 0.06],
      ["cancelled", 0.04],
    ]);
  };

  const addSession = (session: NewSession): SessionDraft => {
    const { harness, personIndex, startMs, model, parent, relation, subagentType } = session;
    const person = context.people[personIndex] ?? context.people[0];
    if (person === undefined) throw new Error("the world has no people");
    const account = context.accounts.find(
      (candidate) => candidate.personId === person.id && candidate.harness === harness,
    );
    const id = rng.hex(32);
    const repository = parent?.summary.project?.split("/").at(-1) ?? rng.pick(REPOSITORIES);
    const branch = `${rng.pick(["fix", "feat", "chore"])}/${rng.pick(OBJECTS).split(" ").slice(-2).join("-").toLowerCase()}`;
    const isLong = profile.isRough && rng.chance(0.08);
    const cwd = workingFolder(repository, branch, isLong);
    const callCount = Math.max(
      2,
      Math.round(
        rng.skewed(subagentType === null ? 38 : 14, 1.1) * profile.sessionScale * session.sizeScale,
      ),
    );
    const durationMs = Math.min(
      9 * HOUR_MS,
      Math.round(callCount * rng.skewed(28_000, 0.5)) + rng.int(30_000, 240_000),
    );
    const isRunning = startMs + durationMs > nowMs;
    const endMs = Math.min(startMs + durationMs, nowMs);
    const billingKind = billingKindFor(harness, personIndex);
    const calls = addCalls({
      id,
      session,
      account,
      personId: person.id,
      callCount,
      endMs,
      billingKind,
    });
    const tools = [
      ...TOOLS[harness].filter(
        (spec) => spec.category === "shell" || rng.chance(spec.kind === "builtin" ? 0.5 : 0.25),
      ),
      ...(profile.isRough && harness === "claude-code" && rng.chance(0.2)
        ? [{ ...tool(LONG_MCP_TOOL, "mcp", null), mcpServer: "larkspur-observability-gateway" }]
        : []),
    ];
    const toolCallCount = Math.round(callCount * rng.skewed(0.9, 0.3));
    const toolTotals = addToolCalls({
      id,
      tools,
      harness,
      personId: person.id,
      billingKind,
      toolCallCount,
      startMs,
      endMs,
    });
    const hookRunCount = addHookRuns({ id, harness, personId: person.id, startMs, endMs });

    const turnCount = Math.max(1, Math.round(callCount / rng.int(4, 14)));
    const windowTokens = contextWindowFor(harness, model);
    const drawnPeakShare = rng.skewed(0.38, 0.6);
    // The context climbs from a fifth of its peak, so its calls read three fifths of it on average.
    // A rough week's calls read more than a window holds, so its peaks are drawn.
    const peakShare = Math.min(
      0.99,
      profile.isRough
        ? drawnPeakShare * 2
        : calls.tokens.cache_read / callCount / 0.6 / windowTokens,
    );
    const title =
      relation === "subagent"
        ? `${subagentType ?? "Agent"}: ${rng.pick(OBJECTS)}`
        : `${rng.pick(VERBS)} ${rng.pick(OBJECTS)}${isLong ? LONG_TITLE_TAIL : ""}`;
    const status = statusFor(isRunning);
    const isOrchestrated = parent === null && rng.chance(0.3);
    // Codex titles a session only when its person renames it. A stream of its own, so the draws
    // don't move the rest of the world.
    const namingRng = rngFor(`${id}/name`);
    const isUnnamed =
      rng.chance(0.03) || (parent === null && harness === "codex" && namingRng.chance(0.8));
    const isUntitled = isUnnamed && !isOrchestrated;
    const firstPrompt = `${namingRng.pick(PROMPT_OPENERS)} ${namingRng.pick(VERBS).toLowerCase()} ${namingRng.pick(OBJECTS)}, ${namingRng.pick(PROMPT_DETAILS)}`;
    const summary: SessionSummary = {
      id,
      harness,
      harness_version: harness === "codex" ? "0.165.0" : "2.1.312",
      entrypoint: harness === "claude-code" ? "cli" : null,
      title: isUntitled ? null : title,
      first_prompt: isUntitled && relation !== "subagent" ? firstPrompt : null,
      cwd,
      git_branch: branch,
      codex_git_commit: harness === "codex" ? rng.hex(40) : null,
      git_repository_url: `https://git.larkspur.example/larkspur/${repository}`,
      project: `git.larkspur.example/larkspur/${repository}`,
      start: iso(startMs),
      end: isRunning ? null : iso(endMs),
      status,
      is_running: isRunning,
      end_reason: endReasonFor(isRunning, status),
      last_activity_at: iso(endMs),
      settled_at: iso(Math.min(nowMs, endMs + 2 * HOUR_MS)),
      parent_session_id: parent?.summary.id ?? null,
      root_session_id: parent?.summary.root_session_id ?? id,
      relation,
      spawned_by_tool_call_id: relation === "subagent" ? rng.hex(32) : null,
      is_background: relation === "subagent" || (parent === null && rng.chance(0.04)),
      orchestrator: isOrchestrated
        ? { id: "t3code", thread_title: title, worktree: cwd, git_branch: branch }
        : null,
      models: [model],
      accounts: account === undefined || !profile.isBillingKnown ? [] : [account.account],
      account_emails: account === undefined || account.email === null ? [] : [account.email],
      installs: [],
      install_host_names: [],
      person_ids: [person.id],
      turn_count: turnCount,
      harness_turn_count: harness === "claude-code" ? Math.round(turnCount * 0.2) : 0,
      llm_call_count: callCount,
      tool_call_count: toolCallCount,
      failed_tool_call_count: toolTotals.failed,
      denied_tool_call_count: toolTotals.denied,
      error_count: Math.round(toolTotals.failed / 3),
      retryable_error_count: rng.chance(0.1) ? 1 : 0,
      wait_count: toolTotals.waitCount,
      wait_ms: toolTotals.waitMs,
      compaction_count: peakShare > 0.8 ? rng.int(1, 3) : 0,
      hook_run_count: hookRunCount,
      tokens: calls.tokens,
      cost_estimated_nano_usd: calls.cost,
      unpriced_line_count: calls.unpricedLineCount,
      cost_reported_nano_usd: harness === "claude-code" ? calls.costReported : null,
      context_peak_tokens: Math.round(windowTokens * peakShare),
      context_window_tokens: windowTokens,
      artifacts: parent === null ? artifacts({ rng, repository, startMs, endMs }) : [],
      replay: null,
    };
    const draft: SessionDraft = {
      summary,
      startMs,
      endMs: isRunning ? nowMs : endMs,
      subagentType,
      tools,
      childIds: [],
    };
    drafts.set(id, draft);
    parent?.childIds.push(id);
    return draft;
  };

  const addRoot = () => {
    const harness = rng.pick(profile.harnesses);
    const personIndex = rng.int(0, PEOPLE.length - 1);
    const startMs = startTime();
    const root = addSession({
      harness,
      personIndex,
      startMs,
      model: rng.pick(MODELS[harness]),
      parent: null,
      relation: null,
      subagentType: null,
      sizeScale: 1,
    });

    // Subagents, delegates, forks and resumes below the root.
    const childCount =
      harness === "claude-code" && rng.chance(0.35) ? rng.int(1, profile.isRough ? 14 : 5) : 0;
    for (let child = 0; child < childCount; child += 1) {
      const subagentType = rng.pick(SUBAGENT_TYPES);
      addSession({
        harness,
        personIndex,
        startMs: Math.round(startMs + (root.endMs - startMs) * rng.next() * 0.8),
        model: subagentType === "Explore" ? SUBAGENT_MODEL : rng.pick(MODELS[harness]),
        parent: root,
        relation: "subagent",
        subagentType,
        sizeScale: 0.6,
      });
    }
    if (harness === "codex" && rng.chance(0.06)) {
      addSession({
        harness,
        personIndex,
        startMs: Math.round(startMs + (root.endMs - startMs) * 0.5),
        model: rng.pick(MODELS.codex),
        parent: root,
        relation: "delegate",
        subagentType: null,
        sizeScale: 0.5,
      });
    }
    const followUp = rng.weighted<"fork" | "resume" | null>([
      ["fork", 0.04],
      ["resume", 0.05],
      [null, 0.91],
    ]);
    if (followUp !== null && root.endMs + HOUR_MS < nowMs) {
      addSession({
        harness,
        personIndex,
        startMs: root.endMs + rng.int(5, 50) * 60_000,
        model: root.summary.models[0] ?? rng.pick(MODELS[harness]),
        parent: root,
        relation: followUp,
        subagentType: null,
        sizeScale: 0.7,
      });
    }
  };

  const finish = (): ReadonlyMap<string, SessionRecord> => {
    const sorted = [...drafts.values()];
    sorted.sort((a, b) => a.startMs - b.startMs || a.summary.id.localeCompare(b.summary.id));
    const rollups = new Map<string, TreeRollup>();
    const rollup = (draft: SessionDraft): TreeRollup => {
      const cached = rollups.get(draft.summary.id);
      if (cached !== undefined) return cached;
      const children = draft.childIds.flatMap((childId) => {
        const child = drafts.get(childId);
        return child === undefined ? [] : [{ child, tree: rollup(child) }];
      });
      const trees = children.map(({ tree: childTree }) => childTree);
      const own = draft.summary;
      const tree: TreeRollup = {
        child_session_count: sumOf(trees, (childTree) => 1 + childTree.child_session_count),
        failed_child_session_count: children.filter(({ child }) => child.summary.status === "error")
          .length,
        cancelled_child_session_count: children.filter(
          ({ child }) => child.summary.status === "cancelled",
        ).length,
        duration_ms:
          Math.max(draft.endMs, ...children.map(({ child }) => child.endMs)) - draft.startMs,
        llm_call_count: own.llm_call_count + sumOf(trees, (childTree) => childTree.llm_call_count),
        tool_call_count:
          own.tool_call_count + sumOf(trees, (childTree) => childTree.tool_call_count),
        failed_tool_call_count:
          own.failed_tool_call_count +
          sumOf(trees, (childTree) => childTree.failed_tool_call_count),
        error_count: own.error_count + sumOf(trees, (childTree) => childTree.error_count),
        unpriced_line_count:
          own.unpriced_line_count + sumOf(trees, (childTree) => childTree.unpriced_line_count),
        tokens: sumTokens([own.tokens, ...trees.map((childTree) => childTree.tokens)]),
        cost_estimated_nano_usd: sumCosts([
          own.cost_estimated_nano_usd,
          ...trees.map((childTree) => childTree.cost_estimated_nano_usd),
        ]),
        cost_reported:
          own.cost_reported_nano_usd === null
            ? null
            : {
                nano_usd:
                  own.cost_reported_nano_usd +
                  sumOf(trees, (childTree) => childTree.cost_reported?.nano_usd ?? 0),
                session_count: 1 + trees.length,
              },
      };
      rollups.set(draft.summary.id, tree);
      return tree;
    };
    return new Map(
      sorted.map((draft) => [
        draft.summary.id,
        {
          summary: draft.summary,
          tree: rollup(draft),
          startMs: draft.startMs,
          endMs: draft.endMs,
          childIds: draft.childIds,
          subagentType: draft.subagentType,
          tools: draft.tools,
        },
      ]),
    );
  };

  return { addRoot, finish, callFacts, toolFacts, hookFacts };
}

/** Each tool category's share of a session's tool calls. */
const TOOL_SHARE: Readonly<Record<string, number>> = { shell: 0.34, file_read: 0.22 };

function decisionFor(status: string, spec: ToolSpec): string | null {
  if (status === "denied") return "reject";
  return spec.category === "shell" ? "accept" : null;
}

function decisionSourceFor(status: string, spec: ToolSpec): string | null {
  if (status === "denied") return "user_temporary";
  return spec.category === "shell" ? "config" : null;
}

/** How a fact's command parsed: null for a call that isn't a shell command. */
function parseStatusFor(program: readonly [string | null, string | null] | null): string | null {
  if (program === null) return null;
  return program[0] === null ? "fatal" : "clean";
}

function commandClassFor(program: string | null): string {
  return program === "git" ? "vcs" : "other";
}

function endReasonFor(isRunning: boolean, status: SessionSummary["status"]): string | null {
  if (isRunning) return null;
  return status === "cancelled" ? "interrupted" : "completed";
}

function contextWindowFor(harness: Harness, model: string): number {
  if (model.includes("opus")) return 1_000_000;
  return harness === "codex" ? 400_000 : 200_000;
}

/** The nano-dollar price of `tokens` on `model`; zero for a model with no price. */
export function linePrice(model: string, tokens: TokenCounts): number {
  const [input, output, cacheRead, write5m, write1h] = PRICES[model] ?? [0, 0, 0, 0, 0];
  // A dollar per million tokens is a thousand nano-dollars per token.
  return Math.round(
    1_000 *
      (tokens.input_uncached * input +
        tokens.output * output +
        tokens.cache_read * cacheRead +
        tokens.cache_write_5m * write5m +
        tokens.cache_write_1h * write1h),
  );
}

function scaledTokens(tokens: TokenCounts, share: number): Record<string, number> {
  return Object.fromEntries(
    TOKEN_BUCKETS.map((bucket) => [bucket, Math.round(tokens[bucket] * share)]),
  );
}

/** The sum of `costs` per billing kind. */
export function sumCosts(costs: readonly CostByBillingKind[]): CostByBillingKind {
  return {
    included: sumOf(costs, (cost) => cost.included),
    overflow: sumOf(costs, (cost) => cost.overflow),
    metered: sumOf(costs, (cost) => cost.metered),
    unknown: sumOf(costs, (cost) => cost.unknown),
  };
}

function sumTokens(counts: readonly TokenCounts[]): TokenCounts {
  return {
    input_uncached: sumOf(counts, (count) => count.input_uncached),
    cache_read: sumOf(counts, (count) => count.cache_read),
    cache_write_5m: sumOf(counts, (count) => count.cache_write_5m),
    cache_write_unspecified: sumOf(counts, (count) => count.cache_write_unspecified),
    cache_write_1h: sumOf(counts, (count) => count.cache_write_1h),
    output: sumOf(counts, (count) => count.output),
  };
}

function artifacts(input: {
  rng: Rng;
  repository: string;
  startMs: number;
  endMs: number;
}): PublishedArtifact[] {
  const { rng, repository, startMs, endMs } = input;
  if (!rng.chance(0.18)) return [];
  const opened = rng.int(180, 960);
  const referenced = Array.from({ length: rng.int(0, 4) }, () => opened - rng.int(1, 120));
  return [
    { number: opened, role: "opened" as const },
    ...referenced.map((number) => ({ number, role: "referenced" as const })),
  ].map(({ number, role }) => ({
    kind: "pull_request",
    number,
    repository: `larkspur/${repository}`,
    role,
    title: role === "opened" ? `${rng.pick(VERBS)} ${rng.pick(OBJECTS)}` : null,
    url: `https://git.larkspur.example/larkspur/${repository}/pull/${number}`,
    first_seen_at: iso(startMs + (endMs - startMs) * 0.7),
    last_seen_at: iso(endMs),
  }));
}

const QUOTA_WINDOWS = [
  { window: "five_hour", lengthMs: 5 * HOUR_MS, share: 0.6, elapsedMs: 3.2 * HOUR_MS },
  { window: "seven_day", lengthMs: 7 * DAY_MS, share: 1, elapsedMs: 4.6 * DAY_MS },
] as const;

/**
 * Hourly readings per login and window: each window fills from its start toward the data set's
 * current use, and resets at its end.
 */
function quotaFacts(input: {
  profile: Profile;
  nowMs: number;
  accounts: readonly Account[];
}): Fact[] {
  const { profile, nowMs, accounts } = input;
  const facts: Fact[] = [];
  // One login per harness reports quota: the first person's.
  const logins = profile.harnesses
    .filter((harness, index, all) => all.indexOf(harness) === index)
    .flatMap((harness) => accounts.find((account) => account.harness === harness) ?? []);
  for (const login of logins) {
    for (const { window, lengthMs, share, elapsedMs } of QUOTA_WINDOWS) {
      const current = Math.min(
        100,
        profile.quotaUsed[login.harness] * share + (window === "five_hour" ? 9 : 0),
      );
      const windowStartMs = nowMs - elapsedMs;
      for (
        let tsMs = nowMs - Math.min(profile.historyMs, 30 * DAY_MS);
        tsMs <= nowMs;
        tsMs += HOUR_MS
      ) {
        const sinceStartMs = (((tsMs - windowStartMs) % lengthMs) + lengthMs) % lengthMs;
        const resetsAtMs = tsMs + lengthMs - sinceStartMs;
        const used = Math.min(100, (current * sinceStartMs) / elapsedMs);
        const ratePerHour = used / Math.max(1, sinceStartMs / HOUR_MS);
        const runwayHours = ratePerHour <= 0 ? 0 : (100 - used) / ratePerHour;
        facts.push({
          tsMs,
          sessionId: null,
          samples: 1,
          dims: {
            harness: login.harness,
            account: login.account,
            email: login.email,
            person_id: login.personId,
            window,
            billing_kind: "overflow",
          },
          values: {
            used_percent: Math.round(used * 10) / 10,
            resets_at: Math.round(resetsAtMs / 1_000),
            runway_hours: runwayHours,
            margin_seconds: runwayHours * 3_600 - (resetsAtMs - tsMs) / 1_000,
            spent:
              profile.isExtraUsageOn && login.harness === "claude-code"
                ? Math.round(used * 12_000_000)
                : 0,
          },
        });
      }
    }
  }
  return facts;
}

const FAILURES: ReadonlyArray<
  readonly [title: string, failure: ErrorGroupFailure, template: string | null]
> = [
  [
    "cargo test exited 101",
    {
      kind: "tool_call",
      tool: "Bash",
      program: "cargo",
      subcommand: "test",
      exit_code: 101,
      refusal_rule: null,
    },
    "test result: FAILED. <n> passed; <n> failed",
  ],
  [
    "git push rejected",
    {
      kind: "tool_call",
      tool: "Bash",
      program: "git",
      subcommand: "push",
      exit_code: 1,
      refusal_rule: null,
    },
    "! [rejected] <branch> -> <branch> (non-fast-forward)",
  ],
  [
    "overloaded 529 overloaded_error",
    { kind: "request", http_status: 529, api_error_code: "overloaded_error", class: "overloaded" },
    "Overloaded",
  ],
  [
    "rate_limit 429 rate_limit_error",
    { kind: "request", http_status: 429, api_error_code: "rate_limit_error", class: "rate_limit" },
    "This request would exceed your rate limit",
  ],
  [
    "File too large to read",
    {
      kind: "tool_call",
      tool: "Read",
      program: null,
      subcommand: null,
      exit_code: null,
      refusal_rule: "claude_code.read_size_limit",
    },
    null,
  ],
  [
    "PreToolUse hook blocked the call",
    { kind: "hook_run", hook_event: "PreToolUse", exit_code: 2 },
    "guard-secrets: refusing to write <path>",
  ],
  [
    "pnpm test failed",
    {
      kind: "tool_call",
      tool: "shell",
      program: "pnpm",
      subcommand: "test",
      exit_code: 1,
      refusal_rule: null,
    },
    "<n> failed, <n> passed",
  ],
  [
    "Sleep blocked",
    {
      kind: "tool_call",
      tool: "Bash",
      program: "sleep",
      subcommand: null,
      exit_code: null,
      refusal_rule: "claude_code.sleep_blocker",
    },
    null,
  ],
];

/**
 * Claude Code releases about every day and a half and Codex weekly, each reaching the hosts over
 * the next day, and two models first used part way through; from a random source of their own, so
 * the rest of the world stays as it was.
 */
function changeMarkers(
  dataset: MockDataset,
  { profile, nowMs }: { profile: Profile; nowMs: number },
): ChangeMarker[] {
  const rng = rngFor(`${dataset}:changes`);
  const startMs = nowMs - profile.historyMs;
  const fleet = PEOPLE.map((person) => ({ host: rng.uuid(), name: person.host }));
  const hostsFrom = (atMs: number) =>
    fleet
      .filter(() => rng.chance(0.7))
      .map((host, index) => ({
        ...host,
        at: iso(Math.min(nowMs, atMs + index * rng.int(1, 20) * HOUR_MS)),
      }));
  const releases = (
    harness: Harness,
    gapDays: readonly [number, number],
    version: (n: number) => string,
  ) => {
    const markers: ChangeMarker[] = [];
    for (let atMs = startMs + DAY_MS, n = 1; atMs < nowMs; n += 1) {
      const hosts = hostsFrom(atMs);
      const first = hosts[0];
      if (first !== undefined) {
        markers.push({
          at: first.at,
          harness,
          change: { kind: "harness_version", version: version(n), previous: version(n - 1) },
          hosts,
        });
      }
      atMs += rng.int(gapDays[0] * 24, gapDays[1] * 24) * HOUR_MS;
    }
    return markers;
  };
  const firstUse = (harness: Harness, model: string, share: number): ChangeMarker[] => {
    const hosts = hostsFrom(startMs + share * profile.historyMs);
    const first = hosts[0];
    return first === undefined
      ? []
      : [{ at: first.at, harness, change: { kind: "model", model }, hosts }];
  };
  return [
    ...releases("claude-code", [1, 2], (n) => `2.1.${300 + n}`),
    ...releases("codex", [6, 8], (n) => `0.${165 + n}.0`),
    ...firstUse("claude-code", "claude-sonnet-5-5", 0.35),
    ...firstUse("codex", "gpt-6.1-sol", 0.6),
  ].toSorted((a, b) => Date.parse(a.at) - Date.parse(b.at));
}

function errorGroups(input: {
  rng: Rng;
  profile: Profile;
  nowMs: number;
  sessions: ReadonlyMap<string, SessionRecord>;
}): ErrorGroup[] {
  const { rng, profile, nowMs, sessions } = input;
  const sessionList = [...sessions.values()];
  if (sessionList.length === 0) return [];
  return Array.from({ length: profile.errorGroupCount }, (_, index): ErrorGroup => {
    const shape = FAILURES[index % FAILURES.length];
    if (shape === undefined) throw new Error("the failure list is empty");
    const [baseTitle, failure, template] = shape;
    const session = rng.pick(sessionList);
    const isCodexShell = failure.kind === "tool_call" && failure.tool === "shell";
    const harness = isCodexShell ? "codex" : session.summary.harness;
    const failureCount = Math.round(rng.skewed(profile.isRough ? 140 : 18, 1));
    const lastSeenMs = Math.max(
      session.startMs,
      nowMs - rng.next() * Math.min(profile.historyMs, 5 * DAY_MS),
    );
    const title =
      index < FAILURES.length
        ? baseTitle
        : `${baseTitle} in ${rng.pick(REPOSITORIES)}/${rng.pick(["services", "crates", "packages"])}/${rng.pick(OBJECTS).replaceAll(" ", "-")}`;
    return {
      id: rng.hex(16),
      fingerprint: rng.int(1, 2_000_000_000),
      title,
      message_template: template,
      harness,
      failure,
      failure_count: failureCount,
      session_count: Math.max(1, Math.min(failureCount, Math.round(failureCount / rng.int(1, 6)))),
      max_in_session: Math.max(1, Math.round(failureCount / rng.int(2, 8))),
      first_seen_at: iso(Math.max(nowMs - profile.historyMs, lastSeenMs - rng.next() * 9 * DAY_MS)),
      last_seen_at: iso(lastSeenMs),
      representative: {
        event_id: rng.hex(32),
        session_id: session.summary.id,
      },
      representative_tool:
        failure.kind === "tool_call" && failure.tool !== null
          ? {
              name: failure.tool,
              tool_kind: "builtin",
              category: failure.tool === "Read" ? "file_read" : "shell",
            }
          : null,
    };
  });
}

function monitorList(rng: Rng): Monitor[] {
  const builtins = MonitorSchema.array().parse(monitorCatalog);
  const custom: Monitor = {
    id: rng.uuid(),
    name: "Opus spend per day over budget",
    description: "Claude Opus spend in a day, past what the team planned for it.",
    category: "behaviour",
    origin: { kind: "custom" },
    query: {
      source: "metric",
      metric_id: "usage.cost_estimated",
      value_name: null,
      filters: [{ dimension: "model", value: "claude-opus-5-5" }],
    },
    condition: {
      kind: "threshold",
      comparison: "at_least",
      min_count: 0,
      thresholds: { warning: { value: 120_000_000_000, resolve_at: null }, critical: null },
    },
    group_by: ["billing_kind"],
    is_per_group: false,
    every_seconds: 300,
    range_seconds: 86_400,
    delay_seconds: 60,
    trigger_after_runs: 1,
    trigger_from_runs: 1,
    on_no_data: "keep",
    is_enabled: true,
    disabled_until: null,
    setting_key: null,
  };
  return [...builtins, custom];
}

function alerts(input: {
  rng: Rng;
  profile: Profile;
  nowMs: number;
  monitors: readonly Monitor[];
  sessions: ReadonlyMap<string, SessionRecord>;
}): Alert[] {
  const { rng, profile, nowMs, monitors, sessions } = input;
  const recent = [...sessions.values()].slice(-40);
  return monitors.flatMap((monitor): Alert[] => {
    const base = {
      monitor_id: monitor.id,
      name: monitor.name,
      category: monitor.category,
      subject: `monitor:${monitor.id}`,
    };
    if (!monitor.is_enabled) {
      return [
        { ...base, fingerprint: null, state: { kind: "disabled", since: iso(nowMs - 3 * DAY_MS) } },
      ];
    }
    if (!profile.firingMonitors.includes(monitor.name)) {
      return [
        {
          ...base,
          fingerprint: null,
          state: { kind: "ok", since: iso(nowMs - rng.int(1, 72) * HOUR_MS) },
        },
      ];
    }
    const severity = monitor.condition.kind === "match" ? monitor.condition.severity : "critical";
    const groupCount = profile.isRough ? rng.int(1, 4) : 1;
    return Array.from({ length: groupCount }, (_, index): Alert => {
      const group = monitor.group_by.map((dimension) => ({
        dimension,
        value: alertGroupValue(dimension, rng, recent),
      }));
      const alertId = rng.uuid();
      const sinceMs = nowMs - rng.int(10, profile.isRough ? 4_000 : 300) * 60_000;
      const opened = {
        alert_id: alertId,
        target: { kind: "group" as const, group },
        unit: null,
        value: rng.int(25, 60) / 100,
      };
      return {
        ...base,
        fingerprint: `monitors:${monitor.id}:${JSON.stringify(group)}`,
        // A rough week's second group is still pending and its third only a warning.
        state:
          index === 1
            ? { ...opened, kind: "pending", severity, pending_since: iso(sinceMs) }
            : {
                ...opened,
                kind: "firing",
                severity: index === 2 ? "warning" : severity,
                fired_at: iso(sinceMs),
              },
      };
    });
  });
}

function alertGroupValue(dimension: string, rng: Rng, recent: readonly SessionRecord[]): string {
  switch (dimension) {
    case "tool":
      return rng.pick(["Bash", "WebFetch", LONG_MCP_TOOL]);
    case "harness":
      return "claude-code";
    case "session_id":
      return rng.pick(recent).summary.id;
    case "window":
      return "seven_day";
    case "billing_kind":
      return "overflow";
    default:
      return rng.hex(12);
  }
}
