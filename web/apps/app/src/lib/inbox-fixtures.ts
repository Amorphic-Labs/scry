import type { InboxItemOutput } from "@scry/api/model";

/** The session the fixtures' items happened in. */
const SESSION_ID = "000000000000000000000000000000a1";

/** How the inbox labels `SESSION_ID`. */
export const SESSION = {
  id: SESSION_ID,
  harness: "claude-code",
  title: "Fix the build",
  first_prompt: null,
  cwd: "/work/repo",
  git_branch: "feat/x",
};

/** A monitor's id the fixtures' alerts belong to. */
const MONITOR_ID = "00000000-0000-4000-8000-00000000001a";

/** What every fixture item shares: open, unacknowledged and unmuted, in `SESSION_ID`. */
function base(
  id: string,
  fingerprint: string,
  { title, isUrgent }: { title: string; isUrgent: boolean },
): Omit<InboxItemOutput, "detail"> {
  return {
    id,
    fingerprint,
    subjects: [{ kind: "session", id: SESSION_ID }],
    session: SESSION,
    title,
    is_urgent: isUrgent,
    opened_at: "2026-01-01T00:20:00Z",
    resolved_at: null,
    acknowledged_at: null,
    mute: null,
  };
}

/** A permission wait on `Bash`, open now. */
export function waitItem(): InboxItemOutput {
  return {
    ...base("0b1", "attention.wait:0b1", { title: "Bash waits for permission", isUrgent: true }),
    detail: {
      kind: "wait",
      turn_id: "0c1",
      harness: "claude-code",
      wait_kind: "permission",
      tool: "Bash",
      tool_kind: "builtin",
      mcp_server: null,
    },
  };
}

/** The stuck monitor's alert of `severity`, firing, about `SESSION_ID`; `n` keys its group. */
export function alertItem(n: number, severity: "warning" | "critical"): InboxItemOutput {
  const fingerprint = `monitors:${MONITOR_ID}:${n}`;
  const alertId = `00000000-0000-4000-8000-0000000000${String(n).padStart(2, "0")}`;
  return {
    ...base(alertId, fingerprint, { title: "Agent stuck", isUrgent: severity === "critical" }),
    subjects: [
      { kind: "monitor", id: MONITOR_ID },
      { kind: "session", id: SESSION_ID },
    ],
    detail: {
      kind: "alert",
      alert: {
        monitor_id: MONITOR_ID,
        name: "Agent stuck",
        category: "behaviour",
        subject: `monitor:${MONITOR_ID}`,
        fingerprint,
        state: {
          kind: "firing",
          alert_id: alertId,
          target: {
            kind: "group",
            group: [
              { dimension: "session_id", value: SESSION_ID },
              { dimension: "tool_call_id", value: `call${n}` },
            ],
          },
          severity,
          unit: null,
          fired_at: "2026-01-01T00:20:00Z",
          value: null,
        },
      },
    },
  };
}
