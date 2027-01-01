import type { SessionListItem, SessionSummary, TreeRollup } from "@scry/api/model";
import { focusManager } from "@tanstack/react-query";
import { act } from "@testing-library/react";

const NO_COST = { included: 0, overflow: 0, metered: 0, unknown: 0 };
const NO_TOKENS = {
  input_uncached: 0,
  cache_read: 0,
  cache_write_5m: 0,
  cache_write_1h: 0,
  cache_write_unspecified: 0,
  output: 0,
};

/** A Claude Code root session that ended well, with `overrides`. */
export function sessionSummary(overrides: Partial<SessionSummary>): SessionSummary {
  const id = overrides.id ?? "0".repeat(32);
  return {
    id,
    harness: "claude-code",
    harness_version: "2.1.318",
    entrypoint: "cli",
    title: "Write the plan",
    first_prompt: null,
    cwd: "/work/scry",
    project: null,
    is_running: false,
    git_branch: "main",
    codex_git_commit: null,
    git_repository_url: null,
    start: "2026-11-01T01:00:00Z",
    end: "2026-11-01T01:20:00Z",
    status: "ok",
    end_reason: null,
    last_activity_at: "2026-11-01T01:19:00Z",
    settled_at: "2026-11-01T01:20:00Z",
    parent_session_id: null,
    root_session_id: id,
    relation: null,
    spawned_by_tool_call_id: null,
    is_background: false,
    orchestrator: null,
    models: ["claude-opus-4"],
    accounts: [],
    installs: [],
    install_host_names: [],
    account_emails: [],
    person_ids: [],
    turn_count: 3,
    harness_turn_count: 0,
    llm_call_count: 12,
    tool_call_count: 20,
    failed_tool_call_count: 0,
    denied_tool_call_count: 0,
    error_count: 0,
    retryable_error_count: 0,
    wait_count: 0,
    wait_ms: 0,
    compaction_count: 0,
    hook_run_count: 0,
    tokens: NO_TOKENS,
    cost_estimated_nano_usd: NO_COST,
    unpriced_line_count: 0,
    cost_reported_nano_usd: null,
    context_peak_tokens: null,
    context_window_tokens: null,
    artifacts: [],
    replay: null,
    ...overrides,
  };
}

/** A tree of the session alone, with `overrides`. */
export function treeRollup(overrides: Partial<TreeRollup>): TreeRollup {
  return {
    child_session_count: 0,
    failed_child_session_count: 0,
    cancelled_child_session_count: 0,
    duration_ms: 0,
    llm_call_count: 0,
    tool_call_count: 0,
    failed_tool_call_count: 0,
    error_count: 0,
    tokens: NO_TOKENS,
    cost_estimated_nano_usd: NO_COST,
    unpriced_line_count: 0,
    cost_reported: null,
    ...overrides,
  };
}

/** A list item of `session` and `tree`. */
export function listItem(
  session: Partial<SessionSummary>,
  tree: Partial<TreeRollup> = {},
): SessionListItem {
  return { session: sessionSummary(session), tree: treeRollup(tree) };
}

/**
 * Makes the page's queries refetch, as a reader returning to the tab does. The window stays
 * focused until each test file's `afterEach` resets it with `focusManager.setFocused(undefined)`
 * after `cleanup()`, when no mounted query is left to refetch.
 */
export function refocus() {
  act(() => {
    focusManager.setFocused(false);
    focusManager.setFocused(true);
  });
}
