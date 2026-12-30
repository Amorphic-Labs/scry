// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { DAY_MS } from "#/lib/time-range";
import { recordOutcomesOptions, sourceOutcomesOptions } from "./pipeline-queries";

test("the records table reads its groups a thousand to a page", () => {
  const options = recordOutcomesOptions(
    { range: { kind: "relative", durationMs: 7 * DAY_MS }, compare: "previous" },
    Date.parse("2026-11-05T12:00:00Z"),
  );
  // A smaller page reads the range's outcomes once per 100 groups, one query after another.
  expect(options.queryKey[1]).toMatchObject({ limit: 1000 });
});

test("source totals read seven days of one stream with all outcome identities and the existing page limit", () => {
  const options = sourceOutcomesOptions(
    { range: { kind: "relative", durationMs: DAY_MS / 24 }, compare: "off" },
    Date.parse("2026-11-09T12:00:00Z"),
    "codex.rollout",
  );
  expect(options.queryKey[1]).toMatchObject({
    range: "7d",
    group_by: ["harness", "stream", "harness_version", "record_kind", "outcome", "skip_rule"],
    filter: ["stream:codex.rollout"],
    limit: 1000,
  });
});
