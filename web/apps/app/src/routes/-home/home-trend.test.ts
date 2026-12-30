// @vitest-environment node
import type { MetricResponseOutput, UsageFigurePeriodOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { homeLines, sessionCounts } from "./home-trend";

const FROM = "2026-12-01T00:00:00Z";
const TO = "2026-12-01T01:00:00Z";

function answer(dimensions: string[], rows: Array<[string[], number]>): MetricResponseOutput {
  return {
    metric: "scry.tokens",
    dimensions,
    from: FROM,
    to: TO,
    bucket: null,
    values: [
      { name: "tokens", unit: "tokens", description: "", is_additive: true, empty_bucket: "zero" },
    ],
    series: rows.map(([keys, value]) => ({
      dimensions: keys,
      points: [{ start: FROM, samples: 1, values: [value] }],
    })),
    next_page_token: null,
  };
}

const total = answer(
  ["model", "speed", "started_by"],
  [
    [["m1", "standard", "person"], 10],
    [["m1", "fast", "person"], 30],
    [["m2", "fast", "harness"], 20],
    [["m3", "fast", "harness"], 17],
    [["m4", "standard", ""], 12],
    [["m5", "standard", ""], 8],
    [["m6", "standard", ""], 3],
  ],
);
const period: UsageFigurePeriodOutput = {
  total,
  buckets: { ...total, bucket: { count: 1, unit: "hour", time_zone: "UTC" } },
  headline: total,
  groupings: null,
};

test("Home ranks models across speeds and folds exactly the tail into Other", () => {
  const folded = homeLines(period, "model", 1, { isExpanded: false });
  expect(folded.map((line) => line.overall)).toEqual([40, 20, 17, 12, 11]);
  expect(folded.at(-1)?.values).toEqual([11]);
  const all = homeLines(period, "model", 1, { isExpanded: true });
  expect(all.map((line) => line.overall)).toEqual([40, 20, 17, 12, 8, 3]);
});

test("speed and turn starter partition all the work, including missing attribution", () => {
  const speed = homeLines(period, "speed", 1, { isExpanded: false });
  expect(speed.map((line) => [line.name, line.values])).toEqual([
    ["Standard", [33]],
    ["Fast", [67]],
  ]);
  const starters = homeLines(period, "started_by", 1, { isExpanded: false });
  expect(starters.map((line) => [line.name, line.overall])).toEqual([
    ["Person", 40],
    ["Harness", 37],
    ["Not recorded", 23],
  ]);
});

test("sessions use the distinct counts for each grouping and never add up the model counts", () => {
  const models = answer(
    ["model"],
    [
      [["m1"], 4],
      [["m2"], 3],
    ],
  );
  const harness = answer(["harness"], [[["codex"], 5]]);
  const sessions = {
    ...period,
    groupings: {
      overall: harness,
      model: { total: models, buckets: models },
      harness: { total: harness, buckets: harness },
    },
  };
  expect(sessionCounts(sessions, "model").get("m1")).toBe(4);
  expect(sessionCounts(sessions, "harness").get("codex")).toBe(5);
  expect(sessionCounts(sessions, "speed").size).toBe(0);
});
