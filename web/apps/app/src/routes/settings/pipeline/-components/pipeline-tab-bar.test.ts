// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { defaultTab } from "./pipeline-tab-bar";
import type { TabSummary } from "./pipeline-tab-bar";

const HEALTHY: TabSummary = { status: "known", level: "healthy", figure: "fine" };
const WARNING: TabSummary = { status: "known", level: "warning", figure: "look" };
const CRITICAL: TabSummary = { status: "known", level: "critical", figure: "lost" };

test.each([
  {
    name: "Records over scry itself when both have a problem and Sources none",
    summaries: { sources: HEALTHY, records: CRITICAL, replays: HEALTHY, self: WARNING },
    tab: "records",
  },
  {
    name: "the first tab when none has a problem",
    summaries: { sources: HEALTHY, records: HEALTHY, replays: HEALTHY, self: HEALTHY },
    tab: "sources",
  },
  {
    name: "the first tab while a tab before the one with a problem still loads",
    summaries: {
      sources: { status: "pending" },
      records: CRITICAL,
      replays: HEALTHY,
      self: HEALTHY,
    },
    tab: "sources",
  },
  {
    name: "past a tab whose state is unknown",
    summaries: {
      sources: { status: "unknown" },
      records: HEALTHY,
      replays: WARNING,
      self: HEALTHY,
    },
    tab: "replays",
  },
] as const)("opens $name", ({ summaries, tab }) => {
  expect(defaultTab(summaries)).toBe(tab);
});
