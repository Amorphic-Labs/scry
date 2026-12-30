import type { UsageFiguresOutput } from "@scry/api/model";
import { NO_BILLING_AMOUNTS, basisAmount } from "#/lib/billing";
import type { BillingAmounts, SpendBasis } from "#/lib/billing";
import { modelRows, newTokensAnswer } from "./usage-data";
import type { ModelRow } from "./usage-data";
import { figureAnswer } from "./usage-queries";

/** What a model or harness took in one period. */
interface PeriodTotals {
  readonly newTokens: number;
  /** Null when calls were recorded but none had a price. */
  readonly amounts: BillingAmounts | null;
}

/** One model under one harness, in this period and the one before. */
export interface ModelStanding extends PeriodTotals {
  readonly id: string;
  readonly model: string | null;
  readonly harness: string | null;
  readonly calls: number;
  readonly cacheHit: number | null;
  /** Every billing kind's API-price cost per million new tokens: a rate, never a money figure. */
  readonly usdPerMillion: number | null;
  readonly previous: PeriodTotals | null;
}

/** One harness's totals, summed over its models. */
export interface HarnessStanding extends PeriodTotals {
  readonly harness: string;
  readonly usdPerMillion: number | null;
  readonly previous: { readonly newTokens: number } | null;
}

/** Spend on the selected basis in dollars, or null for an unpriced row. */
export function standingSpend(row: PeriodTotals, basis: SpendBasis): number | null {
  return row.amounts === null ? null : basisAmount(row.amounts, basis);
}

/** The price per million new tokens, or null with no tokens or no priced spend to divide. */
function priceOf(amounts: BillingAmounts | null, newTokens: number): number | null {
  if (amounts === null) return null;
  const base = basisAmount(amounts, "total");
  return newTokens === 0 || base === 0 ? null : (base / newTokens) * 1e6;
}

function addAmounts(a: BillingAmounts | null, b: BillingAmounts | null): BillingAmounts | null {
  if (a === null) return b;
  if (b === null) return a;
  return {
    metered: a.metered + b.metered,
    overflow: a.overflow + b.overflow,
    included: a.included + b.included,
    unknown: a.unknown + b.unknown,
  };
}

function rowsOf(figures: UsageFiguresOutput, period: "current" | "compared"): ModelRow[] | null {
  const spend = figureAnswer(figures, "spend")[period];
  const calls = figureAnswer(figures, "calls")[period];
  const tokens = newTokensAnswer(figureAnswer(figures, "tokens"))[period];
  const hit = figureAnswer(figures, "hit")[period];
  if (spend === null || calls === null || tokens === null || hit === null) return null;
  return modelRows({
    spend: spend.total,
    calls: calls.total,
    tokens: tokens.total,
    cacheHit: hit.total,
  });
}

/**
 * Every model's standing over the range, the most new tokens first, and each harness's; none when
 * the range has no calls.
 */
export function standings(figures: UsageFiguresOutput): {
  models: ModelStanding[];
  harnesses: HarnessStanding[];
} {
  const current = rowsOf(figures, "current") ?? [];
  // With no calls in the range nothing stands, so the boards show their empty states rather than
  // each compared harness at nothing.
  if (current.length === 0) return { models: [], harnesses: [] };
  const before = rowsOf(figures, "compared");
  const beforeById = new Map((before ?? []).map((row) => [row.id, row]));
  const models = current
    .map((row): ModelStanding => {
      const prev = beforeById.get(row.id);
      return {
        id: row.id,
        model: row.model,
        harness: row.harness,
        calls: row.calls,
        newTokens: row.tokens,
        cacheHit: row.cacheHit,
        amounts: row.amounts,
        usdPerMillion: priceOf(row.amounts, row.tokens),
        previous:
          before === null
            ? null
            : {
                newTokens: prev?.tokens ?? 0,
                amounts: prev === undefined ? NO_BILLING_AMOUNTS : prev.amounts,
              },
      };
    })
    .toSorted((a, b) => b.newTokens - a.newTokens || a.id.localeCompare(b.id));

  const byHarness = new Map<string, HarnessStanding>();
  for (const model of models) {
    const key = model.harness ?? "unknown";
    const seen = byHarness.get(key);
    const previous = model.previous;
    byHarness.set(key, {
      harness: key,
      newTokens: (seen?.newTokens ?? 0) + model.newTokens,
      amounts: addAmounts(seen?.amounts ?? null, model.amounts),
      usdPerMillion: null,
      previous:
        previous === null
          ? null
          : {
              newTokens: (seen?.previous?.newTokens ?? 0) + previous.newTokens,
            },
    });
  }
  // A model the compared period had but this one lacks still counts toward its harness's past, and
  // a harness only the compared period used is listed with nothing now.
  for (const row of before ?? []) {
    if (current.some((model) => model.id === row.id)) continue;
    const key = row.harness ?? "unknown";
    const seen = byHarness.get(key) ?? {
      harness: key,
      newTokens: 0,
      amounts: NO_BILLING_AMOUNTS,
      usdPerMillion: null,
      previous: { newTokens: 0 },
    };
    byHarness.set(key, {
      ...seen,
      previous: {
        newTokens: (seen.previous?.newTokens ?? 0) + row.tokens,
      },
    });
  }
  const harnesses = [...byHarness.values()]
    .map((standing) => ({
      ...standing,
      usdPerMillion: priceOf(standing.amounts, standing.newTokens),
    }))
    .toSorted((a, b) => b.newTokens - a.newTokens);
  return { models, harnesses };
}
