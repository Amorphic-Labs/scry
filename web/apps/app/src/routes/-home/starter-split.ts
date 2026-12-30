import type { QueryResultOutput } from "@scry/api/model";
import { z } from "zod";
import { NANO_USD_PER_USD, isBasisKind, isBillingKind } from "#/lib/billing";
import type { SpendBasis } from "#/lib/billing";
import type { MoneyRibbonSegment } from "#/components/viz/money-ribbon";

const StarterRow = z.tuple([z.string(), z.string(), z.number().nullable()]);

/**
 * Read the starter and billing totals from the same rows as the token price breakdown.
 */
export function starterParts(result: QueryResultOutput, basis: SpendBasis): MoneyRibbonSegment[] {
  const byStarter = new Map<string, number>();
  const starterIndex = result.columns.indexOf("started_by");
  const kindIndex = result.columns.indexOf("billing_kind");
  const amountIndex = result.columns.indexOf("cost_nano_usd");
  if (result.is_truncated || starterIndex < 0 || kindIndex < 0 || amountIndex < 0)
    throw new Error("incomplete turn starter breakdown");
  for (const row of result.rows) {
    const [starter, kind, nano] = StarterRow.parse([
      row[starterIndex],
      row[kindIndex],
      row[amountIndex],
    ]);
    if (!isBillingKind(kind) || !isBasisKind(kind, basis)) continue;
    byStarter.set(starter, (byStarter.get(starter) ?? 0) + (nano ?? 0) / NANO_USD_PER_USD);
  }
  const unknown = byStarter.get("") ?? 0;
  return [
    { key: "person", label: "Person", amount: byStarter.get("person") ?? 0 },
    { key: "harness", label: "Harness", amount: byStarter.get("harness") ?? 0 },
    ...(unknown > 0
      ? [{ key: "unknown", label: "Not recorded", amount: unknown, tone: "muted" as const }]
      : []),
  ];
}
