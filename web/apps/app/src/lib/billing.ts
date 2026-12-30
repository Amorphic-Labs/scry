import { CostliestSessionsParams } from "@scry/api/model";
import type {
  CostByBillingKindOutput,
  MetricResponseOutput,
  MetricSeriesOutput,
} from "@scry/api/model";
import { useSearch } from "@tanstack/react-router";
import { z } from "zod";
import { formatCompactMoney, formatMoney } from "#/components/charts/format";
import { dimensionOf } from "./metric-pages";

/**
 * How a call's spend is billed, by the API's `billing_kind`: per token (`metered`), past a plan's
 * limit (`overflow`), under a plan at API prices as an estimate (`included`), or with no evidence
 * of any of these (`unknown`).
 */
export type BillingKind = keyof CostByBillingKindOutput;

/**
 * Every billing kind, in the order a spend's split names them. A figure adds the kinds its basis
 * counts (`basisAmount`).
 *
 * @public for feature pages that split a spend by billing kind, such as a chart's series.
 */
export const BILLING_KINDS = [
  "metered",
  "overflow",
  "included",
  "unknown",
] as const satisfies readonly BillingKind[];

/**
 * Each billing kind's name as a spend's split shows it.
 *
 * @public for feature pages that name a billing kind, such as a chart series'.
 */
export const BILLING_NAMES = {
  metered: "API",
  overflow: "Extra usage",
  included: "Plan value",
  unknown: "Billing unknown",
} as const satisfies Record<BillingKind, string>;

/**
 * Why a spend's billing is unknown, which every place that names "Billing unknown" shows beside it
 * or on hover.
 *
 * @public for feature pages that show a spend's split.
 */
export const BILLING_UNKNOWN_REASON =
  "No record shows whether a plan covered these calls. For example, the plan ran out between two " +
  "quota readings, or no reading surrounds them.";

/**
 * The prefix each kind of money figure carries (web/DESIGN.md "Colour"): money spent bare; plan
 * value and the total `≈`, figures at API prices; billing unknown `?`.
 */
export const MONEY_SYMBOLS = { spent: "", plan_value: "≈", unknown: "?", total: "≈" } as const;
/** How a money figure was paid: spent, plan value, unknown billing, or all of them at API prices. */
export type MoneyKind = keyof typeof MONEY_SYMBOLS;
/** A figure with its kind's prefix: `$12.40`, `≈$12.40`, `?$12.40`. */
export function moneyText(kind: MoneyKind, dollars: number): string {
  return `${MONEY_SYMBOLS[kind]}${formatMoney(dollars)}`;
}
/** A compact figure with its kind's prefix: `$1.2K`, `≈$1.2K`, `?$1.2K`. */
export function compactMoneyText(kind: MoneyKind, dollars: number): string {
  return `${MONEY_SYMBOLS[kind]}${formatCompactMoney(dollars)}`;
}
/** The kind of money each billing kind's spend is, whose prefix its figure carries. */
export const MONEY_KIND_OF = {
  metered: "spent",
  overflow: "spent",
  included: "plan_value",
  unknown: "unknown",
} as const satisfies Record<BillingKind, MoneyKind>;

/** A spend per billing kind, in dollars. */
export type BillingAmounts = Readonly<Record<BillingKind, number>>;

/** Nano-dollars in a dollar, the unit the API writes every cost in. */
export const NANO_USD_PER_USD = 1e9;

/** A spend per billing kind in nano-dollars, as dollars. */
export function dollarAmounts(nano: CostByBillingKindOutput): BillingAmounts {
  return {
    metered: nano.metered / NANO_USD_PER_USD,
    overflow: nano.overflow / NANO_USD_PER_USD,
    included: nano.included / NANO_USD_PER_USD,
    unknown: nano.unknown / NANO_USD_PER_USD,
  };
}

/** A spend of nothing in every billing kind, to add amounts onto. */
export const NO_BILLING_AMOUNTS: BillingAmounts = {
  metered: 0,
  overflow: 0,
  included: 0,
  unknown: 0,
};

/** The billing kinds that are money spent: billed per token, or past a plan's limit. */
const SPENT_KINDS = ["metered", "overflow"] as const satisfies readonly BillingKind[];

/** Whether `kind` is money spent, which `spentOf` adds, rather than plan value or unknown. */
export function isSpentKind(kind: BillingKind): boolean {
  return SPENT_KINDS.some((spent) => spent === kind);
}

/** The money spent, billed per token (`metered`) or past a plan's limit (`overflow`). */
export function spentOf(amounts: BillingAmounts): number {
  return amounts.metered + amounts.overflow;
}

/**
 * Which money every view shows, the top bar's one pick: `total`, every call at API prices, every
 * billing kind added; `spent`, money spent (`spentOf`); or `plan_value`, plan value (`included`).
 * Its values are `GET /usage/sessions`' `rank_by`.
 */
export const SPEND_BASES = CostliestSessionsParams.shape.rank_by.unwrap().options;

/** One of the money bases (`SPEND_BASES`). */
export type SpendBasis = (typeof SPEND_BASES)[number];

/** The basis every view shows when the URL names none. */
export const DEFAULT_SPEND_BASIS = "total" satisfies SpendBasis;

/** Each basis's short name, as the top bar's button, figures, tiles and chart lines name it. */
export const SPEND_BASIS_NAMES = {
  total: "Total",
  spent: "Spent",
  plan_value: "Plan value",
} as const satisfies Record<SpendBasis, string>;

/** Each basis's full name, as the top bar's picker and a spend's split name it. */
export const SPEND_BASIS_LONG_NAMES = {
  total: "Total (API prices)",
  spent: "Spent",
  plan_value: "Plan value",
} as const satisfies Record<SpendBasis, string>;

/** What each basis counts, as the top bar's picker explains it. */
export const SPEND_BASIS_DESCRIPTIONS = {
  total: "Every call at API prices: spent, plan value and billing unknown added.",
  spent: "Billed per token, or as extra usage past a plan's limit.",
  plan_value: "Plan usage at API prices: an estimate, not money spent.",
} as const satisfies Record<SpendBasis, string>;

/** What follows an amount toward each basis in a sentence: "$12.40 spent", "≈$80 at API prices". */
export const SPEND_BASIS_PHRASES = {
  total: "at API prices",
  spent: "spent",
  plan_value: "of plan value",
} as const satisfies Record<SpendBasis, string>;

/** What a view toward each basis reads when it holds nothing: "No money spent in this range". */
export const SPEND_BASIS_EMPTY_PHRASES = {
  total: "No cost",
  spent: "No money spent",
  plan_value: "No plan value",
} as const satisfies Record<SpendBasis, string>;

/** Whether a spend of billing kind `kind` counts toward `basis`; billing unknown counts only toward the total. */
export function isBasisKind(kind: BillingKind, basis: SpendBasis): boolean {
  switch (basis) {
    case "total":
      return true;
    case "spent":
      return isSpentKind(kind);
    case "plan_value":
      return kind === "included";
    default: {
      const unknown: never = basis;
      throw new Error(`cannot count basis ${String(unknown)}`);
    }
  }
}

/** The billing kinds that count toward `basis`, in the split's order. */
export function basisKinds(basis: SpendBasis): BillingKind[] {
  return BILLING_KINDS.filter((kind) => isBasisKind(kind, basis));
}

/** The dollars of `amounts` toward `basis`: every kind added, money spent, or plan value. */
export function basisAmount(amounts: BillingAmounts, basis: SpendBasis): number {
  return basisKinds(basis).reduce((sum, kind) => sum + amounts[kind], 0);
}

/** A spend as one figure toward `basis`, with the basis's prefix: "≈$251.60", "$12.40". */
export function spendText(amounts: BillingAmounts, basis: SpendBasis): string {
  return moneyText(basis, basisAmount(amounts, basis));
}

declare module "@tanstack/react-router" {
  interface StaticDataRouteOption {
    /** Whether this page shows money, so the top bar offers the basis (`useSpendBasis`). */
    hasMoney?: true;
    /** On phones the page offers the basis next to its own readings, freeing toolbar space. */
    hasPhoneBasisInPage?: true;
  }
}

/** The root route's search key for the basis, left out of the URL while it is the default. */
export const spendBasisSearchSchema = z.object({
  basis: z.enum(SPEND_BASES).optional().catch(undefined),
});

/** The basis every view shows, from the root route's search (`DEFAULT_SPEND_BASIS` when unset). */
export function useSpendBasis(): SpendBasis {
  return useSearch({
    from: "__root__",
    select: (search) => search.basis ?? DEFAULT_SPEND_BASIS,
  });
}

/** Whether `id`, such as a metric's `billing_kind` dimension value, names a billing kind. */
export function isBillingKind(id: string): id is BillingKind {
  return BILLING_KINDS.some((kind) => kind === id);
}

/** The billing kind of a money metric's `series`, which carries one across all its buckets. */
export function billingKindOf(
  response: MetricResponseOutput,
  series: MetricSeriesOutput,
): BillingKind {
  const kind = dimensionOf(response, series, "billing_kind");
  if (kind === null || !isBillingKind(kind)) {
    throw new Error(`cannot read billing kind ${kind} of metric ${response.metric}`);
  }
  return kind;
}

/** The billing kinds `amounts` holds any spend in, in the split's order. */
export function presentBillingKinds(amounts: BillingAmounts): BillingKind[] {
  return BILLING_KINDS.filter((kind) => amounts[kind] !== 0);
}

/**
 * A spend's split by billing kind, naming only the kinds with spend, as every spend outside a
 * headline figure shows on hover, each kind with its prefix (`MONEY_KIND_OF`):
 * "API $12.40 · Plan value ≈$210.00 · Billing unknown ?$41.20".
 * A spend of nothing reads "$0.00".
 *
 * @public for feature pages that show a spend.
 */
export function billingSplit(amounts: BillingAmounts): string {
  const parts = presentBillingKinds(amounts).map(
    (kind) => `${BILLING_NAMES[kind]} ${moneyText(MONEY_KIND_OF[kind], amounts[kind])}`,
  );
  return parts.length === 0 ? formatMoney(0) : parts.join(" · ");
}
