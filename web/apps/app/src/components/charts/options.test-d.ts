import { expectTypeOf, test } from "vite-plus/test";
import type { StackedTimeData } from "./options";

/** The tests' bucket, as the API names it. */
const HOURLY = { count: 1, unit: "hour", time_zone: "UTC" } as const;

const api = { id: "api", name: "API", values: [1, 2] };
const plan = { id: "plan", name: "Plan value", values: [3, 4] };

test("a compared period carries its own split", () => {
  const compared = {
    bucket: HOURLY,
    times: [0, 3_600_000],
    series: [api, plan],
    previous: { name: "Previous period", values: [5, 6], split: [api, plan] },
    totalSplit: [api, plan],
  } satisfies StackedTimeData;
  expectTypeOf(compared).toExtend<StackedTimeData>();

  const unsplit = {
    bucket: HOURLY,
    times: [0, 3_600_000],
    series: [api, plan],
    previous: { name: "Previous period", values: [5, 6] },
    totalSplit: [api, plan],
  };
  // @ts-expect-error -- a compared total without its split would show in the tooltip unsplit.
  expectTypeOf(unsplit).toExtend<StackedTimeData>();
});
