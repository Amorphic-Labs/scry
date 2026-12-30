import { expect, test } from "vite-plus/test";
import {
  basisAmount,
  billingSplit,
  dollarAmounts,
  isBillingKind,
  spendText,
  spentOf,
} from "./billing";

test("a spend's split names each billing kind with its amount, in the split's order", () => {
  expect(billingSplit({ unknown: 41.2, included: 210, overflow: 3.834, metered: 12.4 })).toBe(
    "API $12.40 · Extra usage $3.83 · Plan value ≈$210.00 · Billing unknown ?$41.20",
  );
});

test("a split leaves out the kinds with nothing billed", () => {
  expect(billingSplit({ metered: 12.4, overflow: 0, included: 210, unknown: 41.2 })).toBe(
    "API $12.40 · Plan value ≈$210.00 · Billing unknown ?$41.20",
  );
});

test("a spend of nothing reads as zero dollars rather than an empty split", () => {
  expect(billingSplit({ metered: 0, overflow: 0, included: 0, unknown: 0 })).toBe("$0.00");
});

test("only the API's four billing kinds read as billing kinds", () => {
  expect(["metered", "overflow", "included", "unknown", "api", ""].map(isBillingKind)).toEqual([
    true,
    true,
    true,
    true,
    false,
    false,
  ]);
});

test("a spend in nano-dollars reads in dollars, each billing kind apart", () => {
  expect(
    dollarAmounts({ metered: 12_400_000_000, overflow: 0, included: 210_000_000_000, unknown: 1 }),
  ).toEqual({ metered: 12.4, overflow: 0, included: 210, unknown: 1e-9 });
});

test("money spent adds metered and overflow, never plan value or billing unknown", () => {
  expect(spentOf({ metered: 12.4, overflow: 3.6, included: 210, unknown: 41.2 })).toBe(16);
});

test("each basis adds its own billing kinds: the total every kind, spent two, plan value one", () => {
  const amounts = { metered: 12.4, overflow: 3.6, included: 210, unknown: 41.2 };
  expect(basisAmount(amounts, "total")).toBeCloseTo(267.2);
  expect(basisAmount(amounts, "spent")).toBe(16);
  expect(basisAmount(amounts, "plan_value")).toBe(210);
});

test("a spend reads as one figure toward its basis, with the basis's prefix", () => {
  const amounts = { metered: 12.4, overflow: 3.6, included: 210, unknown: 41.2 };
  expect(spendText(amounts, "total")).toBe("≈$267.20");
  expect(spendText(amounts, "spent")).toBe("$16.00");
  expect(spendText(amounts, "plan_value")).toBe("≈$210.00");
  expect(spendText({ metered: 0, overflow: 0, included: 9.08, unknown: 0 }, "spent")).toBe("$0.00");
});
