// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { lastBucketStartMs, versionSinceMs } from "./outcome-history";
import type { OutcomeHistories } from "./outcome-history";
import type { Outcome } from "./record-accounting";

const HOUR_MS = 3_600_000;
const FIRST_MS = Date.parse("2026-11-01T00:00:00Z");

/** Four 4-hour buckets of `records` for one stream, harness version and outcome. */
function history(
  harnessVersion: string | null,
  outcome: Outcome,
  records: readonly number[],
  stream = "codex.otel.traces",
): OutcomeHistories["histories"][number] {
  return { harness: "codex", stream, harnessVersion, outcome, records };
}

const HISTORIES: OutcomeHistories = {
  times: [0, 1, 2, 3].map((index) => FIRST_MS + index * 4 * HOUR_MS),
  bucket: { count: 4, unit: "hour", time_zone: "UTC" },
  histories: [
    history("0.165.0", "mapped", [5, 5, 0, 0]),
    history("0.166.0", "mapped", [0, 0, 7, 7]),
    history("0.166.0", "unmapped", [0, 0, 2, 0]),
    history("0.166.0", "unmapped", [4, 4, 4, 4], "codex.other"),
  ],
};

test("finds the newest bucket a stream's records of a version had an outcome", () => {
  const unmapped = {
    stream: "codex.otel.traces",
    harnessVersion: "0.166.0",
    outcome: "unmapped",
  } as const;
  expect(lastBucketStartMs(HISTORIES, unmapped)).toBe(FIRST_MS + 2 * 4 * HOUR_MS);
  expect(lastBucketStartMs(HISTORIES, { ...unmapped, outcome: "malformed" })).toBeNull();
  expect(lastBucketStartMs(HISTORIES, { ...unmapped, harnessVersion: "0.165.0" })).toBeNull();
});

test("dates a version from the bucket its records first carry it, unless it came first", () => {
  const stream = "codex.otel.traces";
  expect(versionSinceMs(HISTORIES, { stream, harnessVersion: "0.166.0" })).toBe(
    FIRST_MS + 2 * 4 * HOUR_MS,
  );
  // The oldest version may have begun before the range.
  expect(versionSinceMs(HISTORIES, { stream, harnessVersion: "0.165.0" })).toBeNull();
});
