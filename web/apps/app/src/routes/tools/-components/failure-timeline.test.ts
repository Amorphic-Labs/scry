// @vitest-environment node
import type { MetricResponseOutput } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { lanesOf } from "./failure-timeline";

const HOUR = 3_600_000;
const START = Date.parse("2026-11-01T00:00:00Z");

/** An hourly answer whose one series holds `failed`, `denied` and `calls` per bucket. */
function hourly(rows: ReadonlyArray<readonly [failed: number, denied: number, calls: number]>) {
  const response: MetricResponseOutput = {
    metric: "tools.calls",
    bucket: { count: 1, unit: "hour", time_zone: "UTC" },
    dimensions: ["tool"],
    from: new Date(START).toISOString(),
    to: new Date(START + rows.length * HOUR).toISOString(),
    next_page_token: null,
    values: ["failed_count", "denied_count", "call_count"].map((name) => ({
      name,
      description: name,
      unit: "count",
      empty_bucket: "zero",
      is_additive: true,
    })),
    series: [
      {
        dimensions: ["Bash"],
        points: rows.map((values, index) => ({
          start: new Date(START + index * HOUR).toISOString(),
          samples: 1,
          values: [...values],
        })),
      },
    ],
  };
  const [series] = response.series;
  if (series === undefined) throw new Error("no series");
  return { response, series };
}

test("a lane has a bar per bucket with failures, on a scale shared with the other lanes", () => {
  const { response, series } = hourly([
    [0, 0, 4],
    [1, 2, 4],
    [4, 0, 8],
  ]);
  const base = { label: "Bash", name: "Bash", series, countValue: "call_count" };
  const { lanes, peak, bars } = lanesOf(
    response,
    [
      { ...base, id: "failed", value: "failed_count", verb: "failed", tone: "critical" },
      { ...base, id: "denied", value: "denied_count", verb: "denied", tone: "warning" },
    ],
    { spanMs: 3 * HOUR },
  );
  expect(peak).toBe(4);
  const [failed, denied] = lanes;
  expect(failed).toMatchObject({ id: "failed", tone: "critical", aside: "5 failed" });
  expect(denied).toMatchObject({ id: "denied", tone: "warning", aside: "2 denied" });
  // The empty bucket has no cell; a cell's height is its share of the peak.
  expect(failed?.cells.map((cell) => [cell.startMs, cell.endMs, cell.share])).toEqual([
    [START + HOUR, START + 2 * HOUR, 0.25],
    [START + 2 * HOUR, START + 3 * HOUR, 1],
  ]);
  // A dot marks a bucket where half or more of the calls failed.
  expect(failed?.cells.map((cell) => cell.isMarked)).toEqual([false, true]);
  expect(denied?.cells.map((cell) => cell.isMarked)).toEqual([true]);
  expect(failed?.cells[1]?.text).toContain("4 failed of 8 (50%)");
  expect(bars.map((bar) => bar.value)).toEqual([0, 3, 4]);
});

test("a lane's color follows its tone, not its id", () => {
  const { response, series } = hourly([[1, 0, 1]]);
  const base = { label: "Bash", name: "Bash", series, countValue: "call_count" };
  const { lanes } = lanesOf(
    response,
    [
      { ...base, id: "denied", value: "failed_count", verb: "failed", tone: "critical" },
      { ...base, id: "refused", value: "denied_count", verb: "refused", tone: "warning" },
    ],
    { spanMs: 3 * HOUR },
  );
  expect(lanes.map((lane) => lane.tone)).toEqual(["critical", "warning"]);
});

test("an answer with no buckets has no lanes", () => {
  const { response, series } = hourly([[1, 0, 1]]);
  expect(
    lanesOf(
      { ...response, bucket: null },
      [
        {
          id: "failed",
          label: "Bash",
          name: "Bash",
          series,
          value: "failed_count",
          countValue: "call_count",
          verb: "failed",
          tone: "critical",
        },
      ],
      { spanMs: HOUR },
    ),
  ).toEqual({ lanes: [], peak: 0, bars: [] });
});
