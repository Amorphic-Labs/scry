// @vitest-environment node
import { expect, test } from "vite-plus/test";
import { foldedSeries } from "./series";

const series = (id: string, values: Array<number | null>) => ({ id, name: id, values });

test("the largest series stay, largest first, and the rest sum into Other", () => {
  const folded = foldedSeries(
    [
      series("haiku", [1, 1]),
      series("opus", [5, 5]),
      series("o3", [null, 2]),
      series("sonnet", [3, 4]),
      series("o4-mini", [null, null]),
    ],
    2,
  );

  expect(folded).toEqual([
    series("opus", [5, 5]),
    series("sonnet", [3, 4]),
    { id: "other", name: "Other", values: [1, 3] },
  ]);
});

test("a bucket where every folded series is null stays null", () => {
  const folded = foldedSeries(
    [series("a", [4, 4]), series("b", [null, 1]), series("c", [null, 2])],
    1,
  );

  expect(folded.at(-1)?.values).toEqual([null, 3]);
});

test("as many series as kept come back unfolded", () => {
  expect(foldedSeries([series("a", [1]), series("b", [2])], 2).map((s) => s.id)).toEqual([
    "b",
    "a",
  ]);
});
