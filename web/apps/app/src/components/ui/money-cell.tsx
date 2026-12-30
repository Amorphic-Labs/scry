import { cn } from "cn";
import { formatMoney } from "#/components/charts/format";
import {
  BILLING_NAMES,
  MONEY_SYMBOLS,
  SPEND_BASIS_NAMES,
  SPEND_BASIS_PHRASES,
  basisAmount,
  useSpendBasis,
} from "#/lib/billing";
import type { BillingAmounts, MoneyKind } from "#/lib/billing";

/**
 * A spend as one figure toward the top bar's basis (`useSpendBasis`), as every cell shows it
 * (web/DESIGN.md "Colour"): the basis's prefix (bare for money spent, `≈` for plan value and the
 * total) in a fixed slot before its `$`, in tabular figures, so a column's amounts end on one
 * right edge and their dollar signs line up; a spent figure keeps the empty slot. The cell's hover
 * card splits it by billing kind (`MoneySplit`). `prefix="inline"` drops the slot for a value
 * outside a table's number column.
 */
export function MoneyCell({
  amounts,
  prefix = "slot",
}: {
  amounts: BillingAmounts;
  prefix?: MoneyPrefix;
}) {
  const basis = useSpendBasis();
  return <MoneyFigure kind={basis} dollars={basisAmount(amounts, basis)} prefix={prefix} />;
}

/**
 * Where a figure's prefix sits: in the fixed slot, for a right-aligned number column of a table
 * whose dollar signs line up; or inline, so a value in a label-value list, a sentence or a run of
 * facts starts on its own left edge, a spent figure with its `$`.
 */
export type MoneyPrefix = "slot" | "inline";

// What a screen reader says before a figure's amount, in place of its prefix: nothing for money
// spent, the kind's name from the hover card's split for plan value and billing unknown, and the
// basis's name and phrase for the total.
const SPOKEN_KINDS = {
  spent: "",
  plan_value: `${BILLING_NAMES.included}, `,
  unknown: `${BILLING_NAMES.unknown}, `,
  total: `${SPEND_BASIS_NAMES.total} ${SPEND_BASIS_PHRASES.total}, `,
} as const satisfies Record<MoneyKind, string>;

/** One figure of one kind: its prefix, in the slot or inline (`MoneyPrefix`), then the amount. */
export function MoneyFigure({
  kind,
  dollars,
  prefix = "slot",
}: {
  kind: MoneyKind;
  dollars: number;
  prefix?: MoneyPrefix;
}) {
  return (
    <span className="inline-flex items-baseline tabular-nums">
      <span
        aria-hidden="true"
        className={cn(
          "text-muted-foreground",
          prefix === "slot" && "inline-block w-2.5 text-right",
        )}
      >
        {MONEY_SYMBOLS[kind]}
      </span>
      <span className="sr-only">{SPOKEN_KINDS[kind]}</span>
      {formatMoney(dollars)}
    </span>
  );
}
