// @vitest-environment node
import type { InboxMuteOutput } from "@scry/api/model";
import BellOffIcon from "lucide-react/icons/bell-off";
import CheckIcon from "lucide-react/icons/check";
import CircleAlertIcon from "lucide-react/icons/circle-alert";
import CircleCheckIcon from "lucide-react/icons/circle-check";
import HourglassIcon from "lucide-react/icons/hourglass";
import { expect, test } from "vite-plus/test";
import { accountDisplayNames } from "./group-label";
import {
  coarseAge,
  hasAccountAlert,
  isActionableItem,
  itemDetail,
  itemStatus,
  rawItemDetail,
  sessionLabel,
} from "./inbox";
import { alertItem, SESSION, waitItem } from "./inbox-fixtures";

/** A mute of `SESSION` for good. */
const SESSION_MUTE: InboxMuteOutput = {
  subject: { kind: "session", id: SESSION.id },
  muted_at: "2026-01-01T00:21:00Z",
  muted_until: null,
};

test("only open waits and firing alerts that are unacknowledged and unmuted are actionable", () => {
  expect(isActionableItem(alertItem(1, "critical"))).toBe(true);
  expect(isActionableItem(alertItem(2, "warning"))).toBe(true);
  expect(isActionableItem(waitItem())).toBe(true);
  const settled = [
    { ...waitItem(), mute: SESSION_MUTE },
    { ...waitItem(), acknowledged_at: "2026-01-01T00:25:00Z" },
    { ...alertItem(1, "critical"), resolved_at: "2026-01-01T00:30:00Z" },
    { ...alertItem(2, "critical"), acknowledged_at: "2026-01-01T00:25:00Z" },
    { ...alertItem(3, "warning"), mute: SESSION_MUTE },
  ];
  for (const item of settled) expect(isActionableItem(item)).toBe(false);
});

test("a row names where its item stands, most settled state first", () => {
  expect(itemStatus(waitItem())).toEqual({
    level: "warning",
    label: "Waiting",
    icon: HourglassIcon,
  });
  expect(itemStatus(alertItem(1, "critical"))).toEqual({
    level: "critical",
    label: "Firing",
    icon: CircleAlertIcon,
  });
  expect(itemStatus(alertItem(2, "warning"))).toEqual({
    level: "warning",
    label: "Firing",
    icon: CircleAlertIcon,
  });
  const acknowledged = { ...alertItem(3, "critical"), acknowledged_at: "2026-01-01T00:25:00Z" };
  const acknowledgedAndMuted = {
    ...acknowledged,
    mute: SESSION_MUTE,
  };
  const resolvedAndAcknowledged = { ...acknowledged, resolved_at: "2026-01-01T00:30:00Z" };
  expect(itemStatus(acknowledged)).toEqual({
    level: "healthy",
    label: "Acknowledged",
    icon: CheckIcon,
  });
  expect(itemStatus(acknowledgedAndMuted)).toEqual({
    level: "healthy",
    label: "Muted",
    icon: BellOffIcon,
  });
  expect(itemStatus(resolvedAndAcknowledged)).toEqual({
    level: "healthy",
    label: "Resolved",
    icon: CircleCheckIcon,
  });
});

test("a row's detail names a wait's prompt and an alert's group but its session", () => {
  expect(itemDetail(waitItem())).toBe("Permission prompt");
  expect(rawItemDetail(waitItem())).toBe(itemDetail(waitItem()));
  // The session is the row's own column, so the group leaves it out.
  expect(itemDetail(alertItem(4, "warning"))).toBe("tool_call_id call4");
  expect(rawItemDetail(alertItem(4, "warning"))).toBe("tool_call_id call4");
  expect(hasAccountAlert(alertItem(4, "warning"))).toBe(false);
});

test("account alert details use matching harness and account quota hints, else a short fallback, while preserving raw detail", () => {
  const uuid = "d882a1b2-3c4d-5e6f-7a8b-9c0d1e2f3a4b";
  const base = alertItem(1, "critical");
  const { detail } = base;
  if (detail.kind !== "alert" || detail.alert.state.kind !== "firing") {
    throw new Error("expected firing alert fixture");
  }
  const { state } = detail.alert;
  const withGroup = (group: ReadonlyArray<{ dimension: string; value: string }>) => ({
    ...base,
    session: null,
    detail: {
      ...detail,
      alert: {
        ...detail.alert,
        state: {
          ...state,
          target: { kind: "group" as const, group: [...group] },
        },
      },
    },
  });
  const claudeQuota = withGroup([
    { dimension: "harness", value: "claude-code" },
    { dimension: "account", value: uuid },
    { dimension: "window", value: "five_hour" },
  ]);
  const codexQuota = withGroup([
    { dimension: "harness", value: "codex" },
    { dimension: "account", value: uuid },
  ]);
  const accountOnly = withGroup([{ dimension: "account", value: uuid }]);
  const names = accountDisplayNames({
    readings_days: 7,
    options: [
      {
        harness: "claude-code",
        account: uuid,
        email: "odile@larkspur.example",
        reason: "test",
        tightest: {
          window: "five_hour",
          used_percent: 92,
          tightness: { kind: "lasts", resets_at: null, runway_hours: null },
        },
        windows: [],
      },
    ],
  });

  expect(hasAccountAlert(claudeQuota)).toBe(true);
  expect(hasAccountAlert(accountOnly)).toBe(false);
  expect(itemDetail(claudeQuota, { accountNames: names })).toBe(
    "Claude Code, odile@larkspur.example, 5-hour window",
  );
  expect(itemDetail(claudeQuota)).toBe("Claude Code, account d882a1b2, 5-hour window");
  expect(rawItemDetail(claudeQuota)).toBe(`harness claude-code, account ${uuid}, window five_hour`);
  expect(itemDetail(codexQuota, { accountNames: names })).toBe("Codex, account d882a1b2");
  expect(itemDetail(accountOnly, { accountNames: names })).toBe("account d882a1b2");
});

test("a session reads by its title, else its folder and branch, else its id", () => {
  const item = waitItem();
  expect(sessionLabel(item)).toBe("Fix the build");
  const untitled = (cwd: string | null, branch: string | null) => ({
    ...item,
    session: { ...SESSION, title: null, cwd, git_branch: branch },
  });
  const cases: Array<[cwd: string | null, branch: string | null, label: string]> = [
    ["/work/repo", "feat/x", "repo feat/x"],
    ["/work/repo/", "main", "repo main"],
    ["/work/repo", null, "repo"],
    [null, "main", "main"],
    ["/", null, "/"],
    [null, null, SESSION.id],
  ];
  for (const [cwd, branch, label] of cases) {
    expect(sessionLabel(untitled(cwd, branch)), `${cwd} ${branch}`).toBe(label);
  }
  // A title of only spaces names nothing.
  const blank = {
    ...item,
    session: { ...SESSION, title: "  ", cwd: "/work/repo", git_branch: null },
  };
  expect(sessionLabel(blank)).toBe("repo");
  // Its first prompt comes before its folder.
  const prompted = {
    ...blank,
    session: { ...blank.session, first_prompt: "Why does the import stall?" },
  };
  expect(sessionLabel(prompted)).toBe("Why does the import stall?");
});

test("coarseAge reads an age in its largest whole unit, a minute at least", () => {
  const minute = 60_000;
  expect(coarseAge(0)).toBe("1 min");
  expect(coarseAge(11 * minute)).toBe("11 min");
  expect(coarseAge(59 * minute)).toBe("59 min");
  expect(coarseAge(60 * minute)).toBe("1 h");
  expect(coarseAge(23 * 60 * minute)).toBe("23 h");
  expect(coarseAge(23.6 * 60 * minute)).toBe("1 d");
  expect(coarseAge(76 * 60 * minute)).toBe("3 d");
});
