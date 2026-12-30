// @vitest-environment node
import type { RouteHintOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import {
  accountDisplayNames,
  distinctAccountNames,
  formatDimensionTuple,
  formatDimensionValue,
  formatGroupLabel,
  formatMetricGroupNames,
  formatRawGroupLabel,
  hasAccountDimensions,
  hasAccountGroup,
  NO_ACCOUNT_NAMES,
  shortAccountId,
} from "./group-label";

const CLAUDE_UUID = "d882a1b2-3c4d-5e6f-7a8b-9c0d1e2f3a4b";
const CODEX_UUID = "9911ffee-3c4d-5e6f-7a8b-9c0d1e2f3a4b";

function routeHint(
  options: ReadonlyArray<{ harness: string; account: string | null; email: string | null }>,
): RouteHintOutput {
  const window = {
    window: "five_hour",
    used_percent: 40,
    tightness: { kind: "lasts", resets_at: null, runway_hours: null },
  } as const;
  return {
    readings_days: 7,
    options: options.map((option) => ({
      ...option,
      reason: "test",
      tightest: window,
      windows: [window],
    })),
  };
}

test("tool labels retain every part of MCP names and leave incomplete identifiers intact", () => {
  expect(formatDimensionValue("tool", "mcp__github__list__issues")).toBe("List issues · github");
  expect(formatDimensionValue("tool", "mcp__github__namespace:my__tool")).toBe(
    "namespace:my__tool · github",
  );
  expect(formatDimensionValue("tool", "mcp____list_issues")).toBe("mcp____list_issues");
  expect(formatDimensionValue("tool", "mcp__github__")).toBe("mcp__github__");
});

test("accountDisplayNames indexes non-empty emails by both harness and account", () => {
  const names = accountDisplayNames(
    routeHint([
      { harness: "claude-code", account: CLAUDE_UUID, email: "  odile@larkspur.example  " },
      { harness: "codex", account: CLAUDE_UUID, email: "codex@larkspur.example" },
      { harness: "claude-code", account: CODEX_UUID, email: null },
      { harness: "claude-code", account: null, email: "orphan@larkspur.example" },
      { harness: "claude-code", account: "blank-email", email: "   " },
    ]),
  );

  expect(
    formatDimensionValue("account", CLAUDE_UUID, { harness: "claude-code", accountNames: names }),
  ).toBe("odile@larkspur.example");
  expect(
    formatDimensionValue("account", CLAUDE_UUID, { harness: "codex", accountNames: names }),
  ).toBe("codex@larkspur.example");
  expect(
    formatDimensionValue("account", CODEX_UUID, { harness: "claude-code", accountNames: names }),
  ).toBe("9911ffee");
  expect(
    formatDimensionValue("account", "blank-email", { harness: "claude-code", accountNames: names }),
  ).toBe("blank-em");
  expect(accountDisplayNames(undefined)).toBe(NO_ACCOUNT_NAMES);
});

test("shortAccountId keeps emails and short ids and trims opaque uuids to 8 characters", () => {
  expect(shortAccountId(CLAUDE_UUID)).toBe("d882a1b2");
  expect(shortAccountId("acct-1")).toBe("acct-1");
  expect(shortAccountId("12345678")).toBe("12345678");
  expect(shortAccountId("dev@example.com")).toBe("dev@example.com");
  expect(shortAccountId("   ")).toBe("unknown");
});

test("matching emails stay distinguishable even for IDs with matching prefixes and suffixes", () => {
  const email = "shared@example.com";
  const accounts = [CLAUDE_UUID, CLAUDE_UUID.replace("3c4d", "dead")];
  const names = accountDisplayNames(
    routeHint(accounts.map((account) => ({ harness: "codex", account, email }))),
  );
  const groups = accounts.map((value) => [
    { dimension: "harness", value: "codex" },
    { dimension: "account", value },
  ]);
  const accountNames = distinctAccountNames(groups, names);
  expect(groups.map((group) => formatGroupLabel(group, { accountNames }))).toEqual(
    accounts.map((account) => `Codex, ${email} · ${account}`),
  );
  expect(formatDimensionValue("account", CLAUDE_UUID, { accountNames })).toBe("d882a1b2");
});

test("hasAccountGroup and hasAccountDimensions require both harness and account", () => {
  expect(
    hasAccountGroup([
      { dimension: "harness", value: "claude-code" },
      { dimension: "account", value: CLAUDE_UUID },
    ]),
  ).toBe(true);
  expect(hasAccountGroup([{ dimension: "account", value: CLAUDE_UUID }])).toBe(false);
  expect(hasAccountGroup([{ dimension: "harness", value: "claude-code" }])).toBe(false);
  expect(
    hasAccountGroup([
      { dimension: "harness", value: "" },
      { dimension: "account", value: CLAUDE_UUID },
    ]),
  ).toBe(false);

  expect(hasAccountDimensions(["harness", "account", "window"])).toBe(true);
  expect(hasAccountDimensions(["account", "window"])).toBe(false);
  expect(hasAccountDimensions(["harness"])).toBe(false);
});

test("formatGroupLabel resolves email only when both harness and account match, else falls back cleanly", () => {
  const names = accountDisplayNames(
    routeHint([{ harness: "claude-code", account: CLAUDE_UUID, email: "odile@larkspur.example" }]),
  );

  // Matching harness + account uses friendly harness name and email.
  expect(
    formatGroupLabel(
      [
        { dimension: "harness", value: "claude-code" },
        { dimension: "account", value: CLAUDE_UUID },
        { dimension: "window", value: "five_hour" },
      ],
      { accountNames: names },
    ),
  ).toBe("Claude Code, odile@larkspur.example, 5-hour window");

  // Colon separator (Monitors Firings and chart) keeps the colon on generic dimensions and fallback accounts.
  expect(
    formatGroupLabel(
      [
        { dimension: "harness", value: "claude-code" },
        { dimension: "account", value: CLAUDE_UUID },
        { dimension: "window", value: "five_hour" },
      ],
      { accountNames: names, separator: ": " },
    ),
  ).toBe("Claude Code, odile@larkspur.example, 5-hour window");

  // Same UUID on a different harness must NOT reuse Claude Code's email.
  expect(
    formatGroupLabel(
      [
        { dimension: "harness", value: "codex" },
        { dimension: "account", value: CLAUDE_UUID },
      ],
      { accountNames: names },
    ),
  ).toBe("Codex, account d882a1b2");

  // Account group without a harness dimension must NOT match across harnesses.
  expect(
    formatGroupLabel([{ dimension: "account", value: CLAUDE_UUID }], {
      accountNames: names,
      separator: ": ",
    }),
  ).toBe("account: d882a1b2");

  // Raw group preserves exact identifiers unchanged.
  expect(
    formatRawGroupLabel(
      [
        { dimension: "session_id", value: "sess-1" },
        { dimension: "harness", value: "claude-code" },
        { dimension: "account", value: CLAUDE_UUID },
      ],
      { exclude: ["session_id"] },
    ),
  ).toBe(`harness claude-code, account ${CLAUDE_UUID}`);

  // Unknown harnesses keep their dimension prefix; known harness alone drops it.
  expect(formatGroupLabel([{ dimension: "harness", value: "codex" }])).toBe("Codex");
  expect(formatGroupLabel([{ dimension: "harness", value: "custom-agent" }])).toBe(
    "harness custom-agent",
  );
  expect(formatGroupLabel([], { emptyLabel: "All rows" })).toBe("All rows");
});

test("metric legends distinguish matching agent labels even when a custom type already uses a number", () => {
  const types = ["code_reviewer", "code-reviewer", "#1 · Code reviewer", "explorer"];
  const { series } = formatMetricGroupNames(
    {
      times: [1_000],
      bucket: { unit: "hour", count: 1, time_zone: "UTC" },
      series: types.map((name, index) => ({ id: JSON.stringify([name]), name, values: [index] })),
    },
    {
      dimensions: ["subagent_type"],
      series: types.map((name) => ({ dimensions: [name], points: [] })),
    },
    NO_ACCOUNT_NAMES,
  );
  expect(series.map((line) => line.name)).toEqual([
    "#3 · Code reviewer",
    "#2 · Code reviewer",
    "#1 · Code reviewer",
    "Explorer",
  ]);
  expect(series.map((line) => line.id)).toEqual(types.map((name) => JSON.stringify([name])));
});

test("formatDimensionTuple and formatMetricGroupNames format display names while preserving series ids", () => {
  const names = accountDisplayNames(
    routeHint([{ harness: "claude-code", account: CLAUDE_UUID, email: "odile@larkspur.example" }]),
  );

  expect(
    formatDimensionTuple(
      ["harness", "account", "window"],
      ["claude-code", CLAUDE_UUID, "five_hour"],
      {
        accountNames: names,
      },
    ),
  ).toBe("Claude Code, odile@larkspur.example, 5-hour");
  expect(
    formatDimensionTuple(["harness", "account", "window"], ["codex", CLAUDE_UUID, "seven_day"], {
      accountNames: names,
    }),
  ).toBe("Codex, d882a1b2, 7-day");
  expect(
    formatDimensionTuple(["harness", "account"], ["claude-code", null], { accountNames: names }),
  ).toBe("Claude Code, –");
  expect(formatDimensionTuple([], [], { accountNames: names })).toBe("All");
  expect(
    formatDimensionTuple(["harness", "account", "harness"], ["claude-code", CLAUDE_UUID, "codex"], {
      accountNames: names,
    }),
  ).toBe("Claude Code, d882a1b2, Codex");

  const rawId = JSON.stringify(["claude-code", CLAUDE_UUID, "five_hour"]);
  const formatted = formatMetricGroupNames(
    {
      times: [1_000],
      bucket: { unit: "hour", count: 1, time_zone: "UTC" },
      series: [{ id: rawId, name: `claude-code, ${CLAUDE_UUID}, five_hour`, values: [92] }],
    },
    {
      dimensions: ["harness", "account", "window"],
      series: [
        {
          dimensions: ["claude-code", CLAUDE_UUID, "five_hour"],
          points: [{ start: "2026-01-01T00:00:00Z", samples: 1, values: [92] }],
        },
      ],
    },
    names,
  );
  expect(formatted.series).toEqual([
    { id: rawId, name: "Claude Code, odile@larkspur.example, 5-hour", values: [92] },
  ]);
});
