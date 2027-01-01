import { ActivityState, SessionsParams } from "@scry/api/model";
import type {
  ActivityBucket,
  ActivityBuckets,
  ActivityRepositories,
  ActivitySegment,
  ActivitySessions,
  ActivityValues,
  SessionActivity,
  TimelineStep,
} from "@scry/api/model";
import { timelineSteps } from "./session-content.ts";
import type { SessionRecord, World } from "./world.ts";

function empty(): ActivityValues {
  return { waiting: 0, failed: 0, subagents: 0, model: 0, tool: 0, idle: 0 };
}

function append(spans: ActivitySegment[], span: ActivitySegment) {
  if (span.end_ms <= span.start_ms) return;
  const last = spans.at(-1);
  if (last?.state === span.state) last.end_ms = span.end_ms;
  else spans.push(span);
}

function stateOf({ detail, status }: TimelineStep): ActivityState | null {
  switch (detail.kind) {
    case "wait":
      return "waiting";
    case "llm_call":
      return status === "error" ? "failed" : "model";
    case "tool_call":
      if (detail.category === "question") return "waiting";
      if (status === "error") return "failed";
      return detail.tool_kind === "subagent" ? "subagents" : "tool";
    case "hook_run":
      return "tool";
    case "turn":
    case "compaction":
      return null;
    default: {
      const unknown: never = detail;
      throw new Error(`unknown timeline step ${JSON.stringify(unknown)}`);
    }
  }
}

// The three views share the same timeline. Keep only its intervals until the dev world expires.
const timelines = new WeakMap<SessionRecord, ActivitySegment[]>();

function intervals(world: World, record: SessionRecord): ActivitySegment[] {
  const cached = timelines.get(record);
  if (cached !== undefined) return cached;
  const { startMs: start, endMs: end } = record;
  const events = [];
  for (const step of timelineSteps(world, record)) {
    const state = stateOf(step);
    if (state === null || step.end === null) continue;
    const left = Math.max(start, Date.parse(step.start));
    const right = Math.min(end, Date.parse(step.end));
    if (left < right) events.push({ at: left, state, delta: 1 }, { at: right, state, delta: -1 });
  }
  events.sort((a, b) => a.at - b.at);
  const spans: ActivitySegment[] = [];
  const active = empty();
  let cursor = start;
  for (const { at, state, delta } of events) {
    if (at > cursor) {
      const holder = ActivityState.options.find((key) => active[key] > 0) ?? "idle";
      append(spans, { start_ms: cursor, end_ms: at, state: holder });
      cursor = at;
    }
    active[state] += delta;
  }
  append(spans, { start_ms: cursor, end_ms: end, state: "idle" });
  timelines.set(record, spans);
  return spans;
}

function accumulate(
  bins: ActivityBucket[],
  spans: readonly ActivitySegment[],
  from: number,
  width: number,
) {
  for (const span of spans) {
    const first = Math.floor((span.start_ms - from) / width);
    const end = Math.ceil((span.end_ms - from) / width);
    for (let index = first; index < end; index += 1) {
      const bin = bins[index];
      if (bin === undefined) throw new Error("span outside the plot");
      const overlap = Math.min(bin.end_ms, span.end_ms) - Math.max(bin.start_ms, span.start_ms);
      bin.average[span.state] += overlap / (bin.end_ms - bin.start_ms);
    }
  }
}

function buckets(from: number, to: number, width: number): ActivityBucket[] {
  return Array.from({ length: Math.ceil((to - from) / width) }, (_, index) => ({
    start_ms: from + index * width,
    end_ms: Math.min(to, from + (index + 1) * width),
    average: empty(),
  }));
}

function display(spans: ActivitySegment[], pixels: number): ActivitySegment[] {
  const first = spans[0];
  const last = spans.at(-1);
  if (spans.length <= pixels || first === undefined || last === undefined) return spans;
  const width = Math.ceil((last.end_ms - first.start_ms) / pixels);
  const bins = buckets(first.start_ms, last.end_ms, width);
  accumulate(bins, spans, first.start_ms, width);
  const merged: ActivitySegment[] = [];
  for (const { start_ms, end_ms, average } of bins) {
    let state: ActivityState = "waiting";
    for (const key of ActivityState.options) {
      if (average[key] > average[state]) state = key;
    }
    append(merged, { start_ms, end_ms, state });
  }
  return merged;
}

/** The same synthetic sessions supply bucket averages, display segments and repository totals. */
export function activity(
  world: World,
  url: URL,
): ActivityBuckets | ActivitySessions | ActivityRepositories | null {
  const query = url.searchParams;
  const sessions = url.pathname.endsWith("/sessions");
  const series = url.pathname.endsWith("/buckets");
  const ids = query.getAll("session_id").map((id) => id.toLowerCase());
  const after = query.get("after")?.toLowerCase() ?? "";
  const harnesses = query.getAll("harness");
  const single = [
    "from",
    "to",
    ...(sessions ? ["pixels", "after"] : []),
    ...(series ? ["bucket_seconds"] : []),
  ];
  const allowed = new Set(["harness", "project", "account", "host", "dataset", ...single]);
  if (sessions) allowed.add("session_id");
  if (
    [...query.keys()].some((key) => !allowed.has(key)) ||
    single.some((key) => query.getAll(key).length > 1) ||
    ids.some((id) => !/^[a-f0-9]{32}$/.test(id)) ||
    (query.has("after") && !/^[a-f0-9]{32}$/.test(after)) ||
    !SessionsParams.shape.harness.safeParse(harnesses).success
  )
    return null;
  const lifetime = sessions && ids.length > 0 && !query.has("from") && !query.has("to");
  const from = lifetime ? -Infinity : Date.parse(query.get("from") ?? "");
  const to = lifetime ? Infinity : Date.parse(query.get("to") ?? "");
  const unsigned = (name: string) => {
    const text = query.get(name) ?? "";
    return /^\d+$/.test(text) ? Number(text) : 0;
  };
  const pixels = unsigned("pixels");
  const width = unsigned("bucket_seconds") * 1000;
  if (
    !(from < to) ||
    (series && (width > 4_294_967_295_000 || width <= 0 || (to - from) / width > 4096)) ||
    (sessions && (!Number.isInteger(pixels) || pixels < 1 || pixels > 4096))
  )
    return null;

  const projects = query.getAll("project").map((project) => project.toLowerCase());
  const accounts = query.getAll("account");
  const hosts = query.getAll("host");
  const selected = [...world.sessions.values()].filter(
    ({ summary, startMs, endMs }) =>
      startMs < to &&
      endMs > from &&
      summary.id > after &&
      (ids.length === 0 || ids.includes(summary.id)) &&
      (projects.length === 0 || projects.includes(summary.project ?? "")) &&
      (harnesses.length === 0 || harnesses.includes(summary.harness)) &&
      (accounts.length === 0 || summary.accounts.some((id) => accounts.includes(id))) &&
      (hosts.length === 0 ||
        world.people.some(
          (person) =>
            summary.person_ids.includes(person.id) &&
            person.identities.some(
              (identity) => identity.identity_kind === "host" && hosts.includes(identity.identity),
            ),
        )),
  );
  selected.sort((a, b) => a.summary.id.localeCompare(b.summary.id));
  const page = sessions ? selected.slice(0, 100) : selected;
  const coverage = { sessions: page.length, without_hooks: 0, without_telemetry: 0, untimed: 0 };
  const bins = series ? buckets(from, to, width) : [];
  const rows: SessionActivity[] = [];
  const projectsById = new Map<string | null, ActivityValues>();
  for (const record of page) {
    const { summary } = record;
    const hasHooks = summary.hook_run_count > 0 || summary.wait_count > 0;
    const hasTelemetry = world.dataset !== "new-install";
    if (!hasHooks) coverage.without_hooks += 1;
    if (!hasTelemetry) coverage.without_telemetry += 1;
    const timeline = intervals(world, record);
    const spans =
      from <= record.startMs && to >= record.endMs
        ? timeline
        : timeline
            .filter((span) => span.start_ms < to && span.end_ms > from)
            .map((span) => ({
              ...span,
              start_ms: Math.max(span.start_ms, from),
              end_ms: Math.min(span.end_ms, to),
            }));
    if (series) {
      accumulate(bins, spans, from, width);
      continue;
    }
    const totals = sessions ? empty() : (projectsById.get(summary.project) ?? empty());
    for (const span of spans)
      totals[span.state] += (span.end_ms - span.start_ms) / (sessions ? 1000 : 3_600_000);
    if (sessions) {
      rows.push({
        session_id: summary.id,
        seconds: totals,
        segments: display(spans, pixels),
        has_hooks: hasHooks,
        has_telemetry: hasTelemetry,
        has_untimed_steps: false,
      });
    } else projectsById.set(summary.project, totals);
  }
  if (series) return { items: bins, coverage };
  if (sessions)
    return {
      items: rows,
      coverage,
      next: selected.length > rows.length ? (rows.at(-1)?.session_id ?? null) : null,
    };
  return {
    items: [...projectsById].map(([project, agent_hours]) => ({ project, agent_hours })),
    coverage,
  };
}
