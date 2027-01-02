// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { APPEARANCE_KEY } from "#/lib/appearance";
import { RAIL_KEY } from "#/lib/rail-state";
import openapi from "../../../packages/api/openapi.json" with { type: "json" };
import metricCatalog from "../dev-data/catalog/metrics.json" with { type: "json" };
import monitorCatalog from "../dev-data/catalog/monitors.json" with { type: "json" };
import pipelineCatalog from "../dev-data/catalog/pipeline.json" with { type: "json" };

// The pages' reads, held to what the API serves: a redesign that drops a read fails here until a
// page shows it again or it joins a group below, with the reason no page shows it. The dev-data
// catalog is the server's own registry, held current by scry-server's
// `the_dev_catalog_is_what_the_server_answers`.

/**
 * `text` without its comments: each `/* … *\/` block, JSX's `{/* … *\/}` among them, and each `//`
 * to its line's end that no string on the line holds, as a URL's `https://` is held.
 */
function withoutComments(text: string): string {
  return text
    .replaceAll(/\/\*[\s\S]*?\*\//gu, "")
    .replaceAll(/^((?:[^"'`\n/]|\/(?!\/)|"[^"\n]*"|'[^'\n]*'|`[^`\n]*`)*)\/\/.*$/gmu, "$1");
}

/** The app's own source without its comments, its tests and the generated route tree aside. */
const SOURCE = withoutComments(
  Object.values(
    import.meta.glob<string>(
      ["./**/*.{ts,tsx}", "!./**/*.test.{ts,tsx}", "!./**/*.test-d.ts", "!./routeTree.gen.ts"],
      { query: "?raw", import: "default", eager: true },
    ),
  ).join("\n"),
);

/**
 * The reads no page shows, by why: a group for each reason to serve reads through the API, MCP or
 * Query alone, and the reads found without a page that nobody has reviewed yet, each to go back on
 * a page or get its reason. A read a page takes up again leaves its group.
 */
const WITHOUT_A_PAGE: ReadonlyArray<{ readonly why: string; readonly reads: readonly string[] }> = [
  {
    why: "no page shows them yet",
    reads: [
      "GET /api/v0/activity/buckets",
      "GET /api/v0/activity/repositories",
      "GET /api/v0/activity/sessions",
      "GET /api/v0/health",
      "GET /api/v0/model-aliases",
      "GET /api/v0/people/{person_id}",
      "GET /api/v0/pipeline/links",
      "GET /api/v0/prices",
      "GET /api/v0/purges",
      "GET /api/v0/purges/{purge_id}",
      "GET /api/v0/sessions.csv",
      "GET /api/v0/sessions/states",
      "GET /api/v0/sessions/{session_id}/markdown",
      "GET /api/v0/status-line",
      "GET /api/v0/uncounted",
      "GET /api/v0/usage.csv",
      "GET /api/v0/usage/total",
      "pipeline.agent_distinct_tagged_values",
      "pipeline.agent_held_records",
      "pipeline.agent_suppressed_values",
      "pipeline.agent_tagged_values",
      "pipeline.compactions_without_otel_call",
      "pipeline.raw_line_read_fallbacks",
      "pipeline.unrecorded_requests",
      "pipeline.unresolved_tail_hashes",
      "quota.runway_hours",
      "tools.hook_events",
      "usage.context_growth",
      "usage.cost_reported",
      "usage.unpriced_tokens",
    ],
  },
  {
    why: "a diagnostic for custom queries and monitors: its count can't show a setting is off",
    reads: ["pipeline.missing_request_bodies"],
  },
];

const READS_WITHOUT_A_PAGE = WITHOUT_A_PAGE.flatMap((group) => group.reads);

/**
 * Strings in a metric id's shape that name no metric: the browser storage keys, and the label
 * Usage settings gives the `scry_person` identity kind.
 */
const NOT_METRIC_IDS = new Set([APPEARANCE_KEY, RAIL_KEY, "scry.person"]);

/** Whether `source` names `literal` as a string. */
function isNamedIn(source: string, literal: string): boolean {
  return source.includes(`"${literal}"`) || source.includes(`'${literal}'`);
}

/** Whether the app's source names `literal` as a string. */
function isNamed(literal: string): boolean {
  return isNamedIn(SOURCE, literal);
}

/** `operationId` in the generated client's case: `get_person` is `getPerson`. */
function camelCase(operationId: string): string {
  return operationId.replaceAll(/[_-]([a-z])/gu, (_, letter: string) => letter.toUpperCase());
}

/** Every name the source imports from the generated client's endpoints. */
const CLIENT_IMPORTS = new Set(
  [...SOURCE.matchAll(/import\s+(?:type\s+)?\{([^}]*)\}\s+from\s+"@scry\/api\/endpoints\/[^"]+"/gu)]
    .flatMap((match) => (match[1] ?? "").split(","))
    .map((name) => name.replace(/^\s*type\s+/u, "").trim())
    .filter((name) => name !== ""),
);

/**
 * Whether a page reads the GET operation at `path`: the source imports one of the generated
 * client's functions that fetch it, or names its path, as the live feed's `EventSource` does.
 */
function isOperationRead(path: string, operationId: string): boolean {
  const name = camelCase(operationId);
  const pascal = name.charAt(0).toUpperCase() + name.slice(1);
  const functions = [name, `get${pascal}QueryOptions`, `use${pascal}`];
  return functions.some((fn) => CLIENT_IMPORTS.has(fn)) || isNamed(path);
}

/** Every GET operation in the OpenAPI document, as `GET <path>`, with its operation id. */
const OPERATIONS = Object.entries(openapi.paths).flatMap(([path, methods]) =>
  "get" in methods ? [{ read: `GET ${path}`, path, operationId: methods.get.operationId }] : [],
);

const METRIC_IDS = metricCatalog.metrics.map((metric) => metric.id);

/** The metrics a built-in monitor watches, which Monitors shows. */
const MONITORED = new Set(
  monitorCatalog.flatMap((monitor) =>
    monitor.query.source === "metric" && "metric_id" in monitor.query
      ? [monitor.query.metric_id]
      : [],
  ),
);

test("every GET operation is read by a page or listed without one, and no listed one is read", () => {
  const unread = OPERATIONS.filter(({ path, operationId }) => !isOperationRead(path, operationId));
  expect(unread.map((operation) => operation.read)).toEqual(
    READS_WITHOUT_A_PAGE.filter((read) => read.startsWith("GET ")),
  );
});

test("every registered metric is read by a page or a built-in monitor, or listed without one", () => {
  const unread = METRIC_IDS.filter((id) => !isNamed(id) && !MONITORED.has(id));
  // The catalog orders metrics by id. The exceptions above group them by reason.
  const expected = READS_WITHOUT_A_PAGE.filter((read) => !read.startsWith("GET "));
  expect(unread).toEqual(expected.toSorted());
});

test("every read listed without a page is one the API serves, listed once", () => {
  for (const { reads } of WITHOUT_A_PAGE) {
    for (const read of reads) {
      const isServed =
        OPERATIONS.some((operation) => operation.read === read) || METRIC_IDS.includes(read);
      expect(isServed, `${read} is no API read`).toBe(true);
    }
  }
  expect(new Set(READS_WITHOUT_A_PAGE).size).toBe(READS_WITHOUT_A_PAGE.length);
});

const STREAMS = new Set(pipelineCatalog.streams.map((stream) => stream.stream));

/**
 * The strings in a metric id's shape, a lowercase namespace and name, that `source` names but the
 * registry doesn't have: neither a metric, a pipeline stream nor one of `NOT_METRIC_IDS`.
 */
function unknownMetricIds(source: string): string[] {
  const named = new Set(
    [...source.matchAll(/(["'`])([a-z][a-z0-9_]*\.[a-z0-9_]+)\1/gu)].map((match) => match[2] ?? ""),
  );
  return [...named].filter(
    (id) => !METRIC_IDS.includes(id) && !STREAMS.has(id) && !NOT_METRIC_IDS.has(id),
  );
}

test("every metric id the web names is in the registry", () => {
  expect(unknownMetricIds(SOURCE)).toEqual([]);
});

test.each([
  { text: 'read("usage.calls");', unknown: [] },
  { text: 'read("sessions.count");', unknown: ["sessions.count"] },
  { text: "read('usgae.calls');", unknown: ["usgae.calls"] },
  { text: "read(`sessions.count`);", unknown: ["sessions.count"] },
  { text: 'read("codex.rollout");', unknown: [] },
  { text: `store("${RAIL_KEY}");`, unknown: [] },
  { text: 'load("./usage-page.tsx", "https://example.test");', unknown: [] },
])("$text names the unregistered ids $unknown", ({ text, unknown }) => {
  expect(unknownMetricIds(text)).toEqual(unknown);
});

test.each([
  { form: "a block comment", text: '/* "usage.calls" */', isNamed: false },
  { form: "a JSX comment", text: '<p>{/* "usage.calls" */}</p>', isNamed: false },
  { form: "a line comment", text: '  // "usage.calls"', isNamed: false },
  { form: "a comment after code", text: 'read(); // "usage.calls"', isNamed: false },
  { form: "a string", text: 'read("usage.calls");', isNamed: true },
  { form: "a string after a URL", text: 'read("https://a.test", "usage.calls");', isNamed: true },
  {
    form: "a string after one holding //",
    text: 'const label = "Work // Cache"; read("usage.calls");',
    isNamed: true,
  },
])("an id quoted in $form counts as read: $isNamed", ({ text, isNamed: expected }) => {
  expect(isNamedIn(withoutComments(text), "usage.calls")).toBe(expected);
});
