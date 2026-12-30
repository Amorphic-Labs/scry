import type { PeriodSpend } from "#/components/ui/money-split";
import { MoneyCell } from "#/components/ui/money-cell";
import type { BillingAmounts } from "#/lib/billing";
import { SplitTooltip } from "./split-tooltip";

interface SplitSpendProps {
  /** The spend per billing kind, in dollars; the cell shows their sum with the split on hover. */
  amounts: BillingAmounts;
  /**
   * The compared period's spend, split beside the range's, for a row whose change cell opens its
   * own split on hover only; null for none.
   */
  previous: PeriodSpend | null;
  /** A line under the split, such as the call lines the spend leaves out; null for none. */
  note: string | null;
}

/** A table's spend toward the top bar's basis (`MoneyCell`), with its split by billing kind on hover. */
export function SplitSpend({ amounts, previous, note }: SplitSpendProps) {
  return (
    <SplitTooltip amounts={amounts} previous={previous} note={note} opensOnRowFocus>
      <MoneyCell amounts={amounts} />
    </SplitTooltip>
  );
}
