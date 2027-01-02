import type { CostByBillingKind, ExactCost, RankingPage } from "@scry/api/model";
import { sumCosts } from "./world.ts";

/** The synthetic data starts with whole nano-dollars. */
export function exactDollars(cost: Partial<CostByBillingKind> = {}): ExactCost {
  function amount(nanos = 0): string {
    const n = BigInt(Math.round(nanos));
    return `${String(n / 1000000000n)}.${String(n % 1000000000n).padStart(9, "0")}000000`;
  }
  return {
    included: amount(cost.included),
    metered: amount(cost.metered),
    overflow: amount(cost.overflow),
    unknown: amount(cost.unknown),
  };
}

/** Pages of a single fixed synthetic table. */
export function ranked<T extends { cost_estimated_nano_usd: CostByBillingKind }>(
  rows: readonly T[],
  limit = rows.length,
  start = 0,
): RankingPage & { items: T[] } {
  const end = start + limit;
  const costs = rows.map((row) => row.cost_estimated_nano_usd);
  return {
    items: rows.slice(start, end),
    table: "1",
    total_usd: exactDollars(sumCosts(costs)),
    omitted_usd: exactDollars(sumCosts([...costs.slice(0, start), ...costs.slice(end)])),
    next_page_token: end < rows.length ? String(end) : null,
  };
}
