import type {
  ContentBlock,
  Message,
  MessageContent,
  SessionDetail,
  SessionSummary,
  StepDetail,
  TimelineStep,
} from "@scry/api/model";
import { sessionSummary, treeRollup } from "#/routes/sessions/-components/session-fixtures";

/** A session's detail: `session`'s summary and a tree of it alone. */
export function sessionDetail(session: Partial<SessionSummary>): SessionDetail {
  const summary = sessionSummary(session);
  return {
    session: summary,
    tree: treeRollup({}),
    root_tree: {
      root_session_id: summary.id,
      nodes: [{ session: summary, tree: treeRollup({}), tree_parent_session_id: null }],
    },
    normalizer_versions: [{ stream: "claude-code.transcript", version: 3 }],
    billing: null,
    replaced_record_count: 0,
  };
}

/**
 * A step starting `startSecond` seconds after 01:00 and lasting `durationSeconds`, with `detail`;
 * a null duration leaves it with no end.
 */
export function step(
  id: string,
  detail: StepDetail,
  {
    turnId = null,
    parentId = null,
    startSecond = 0,
    durationSeconds = 1,
    status = "ok",
  }: {
    turnId?: string | null;
    parentId?: string | null;
    startSecond?: number;
    durationSeconds?: number | null;
    status?: TimelineStep["status"];
  } = {},
): TimelineStep {
  const at = (second: number) => new Date(Date.UTC(2026, 10, 1, 1, 0, second)).toISOString();
  return {
    id,
    turn_id: turnId,
    parent_id: parentId,
    start: at(startSecond),
    end: durationSeconds === null ? null : at(startSecond + durationSeconds),
    status,
    slow: null,
    detail,
  };
}

/** A turn a person started. */
export const TURN = {
  kind: "turn",
  started_by: "person",
  codex_ttft_ms: null,
  requested_model: null,
  reported_input_tokens: null,
  reported_output_tokens: null,
} as const satisfies StepDetail;

/** A Bash call that exited 0. */
export const BASH: Extract<StepDetail, { kind: "tool_call" }> = {
  kind: "tool_call",
  name: "Bash",
  tool_kind: "builtin",
  category: "shell",
  server: null,
  permission_decision: null,
  decision_source: null,
  exit_code: 0,
  result_size_bytes: 120,
  spawned_session_id: null,
  codex_has_run: null,
  shell_stages: [{ program: "git", subcommand: "status" }],
};

/** A model call that sent 85,000 tokens of context, most of it read from the cache. */
export const LLM_CALL: Extract<StepDetail, { kind: "llm_call" }> = {
  kind: "llm_call",
  duration_ms: null,
  requested_model: "claude-opus-4",
  served_model: "claude-opus-4",
  tokens: {
    input_uncached: 1000,
    cache_read: 84_000,
    cache_write_5m: 0,
    cache_write_1h: 0,
    cache_write_unspecified: 0,
    output: 500,
  },
  cost_estimated_nano_usd: { included: 0, overflow: 0, metered: 250_000_000, unknown: 0 },
  unpriced_line_count: 0,
  cost_reported_nano_usd: null,
  ttft_ms: 1200,
  stop_reason: "tool_use",
  service_tier: null,
  speed: null,
  failed_attempt_count: 0,
};

/** A message of `role` in the main thread, holding `content`. */
export function message(
  id: string,
  role: Message["role"],
  content: MessageContent,
  {
    turnId = null,
    isSidechain = false,
    llmCallId = null,
  }: { turnId?: string | null; isSidechain?: boolean; llmCallId?: string | null } = {},
): Message {
  return {
    id,
    turn_id: turnId,
    parent_id: null,
    ts: "2026-11-01T01:00:00Z",
    role,
    is_sidechain: isSidechain,
    is_injected: null,
    is_api_error: false,
    llm_call_id: llmCallId,
    content,
    // Fixture ids sort in the order the tests write their messages.
    position: id,
  };
}

/** The revision every fixture content row is read at; its hash needs every bit of a `UInt64`. */
export const CONTENT_REVISION = {
  normalizer_version: 3,
  content_hash: "18446744073709551615",
} as const;

/** Content of `blocks`. */
export function blocks(...contentBlocks: ContentBlock[]): MessageContent {
  return { kind: "blocks", blocks: contentBlocks, revision: CONTENT_REVISION };
}

/** A text block. */
export function text(words: string): ContentBlock {
  return { type: "text", text: words };
}
