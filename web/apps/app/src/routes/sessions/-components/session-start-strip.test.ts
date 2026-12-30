import { expect, test } from "vite-plus/test";
import type { StartBucket } from "./session-list";
import { tickStartsMs } from "./session-start-strip";

function bucketsAt(...starts: Array<[number, number, number, number]>): StartBucket[] {
  return starts.map(([year, month, day, hour]) => ({
    startMs: new Date(year, month - 1, day, hour).getTime(),
    harnessCounts: new Map(),
    failedCount: 0,
  }));
}

test.each([
  {
    name: "the same day of another month is another day",
    // Ticks 28 days apart across February: Jan 31, Feb 28, Mar 28.
    buckets: bucketsAt([2027, 1, 31, 9], [2027, 2, 28, 9], [2027, 3, 28, 9], [2027, 4, 25, 9]),
    kept: 3,
  },
  {
    name: "two starts on one day name it once",
    buckets: bucketsAt([2027, 3, 1, 9], [2027, 3, 1, 15], [2027, 3, 2, 9], [2027, 3, 3, 9]),
    kept: 2,
  },
])("by day, $name", ({ buckets, kept }) => {
  expect(tickStartsMs(buckets, { byDay: true })).toHaveLength(kept);
});
