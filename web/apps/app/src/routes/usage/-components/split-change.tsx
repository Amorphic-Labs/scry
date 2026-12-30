import type { ReactNode } from "react";
import type { PeriodSpend } from "#/components/ui/money-split";
import type { BillingAmounts } from "#/lib/billing";
import { SplitTooltip } from "./split-tooltip";

interface SplitChangeProps {
  /** The range's spend per billing kind, in dollars. */
  amounts: BillingAmounts;
  /** The compared period's spend. */
  previous: PeriodSpend;
  /** The change itself, such as a `Delta` of the two totals. */
  children: ReactNode;
}

/**
 * A table's change in spend, with each period's split by billing kind on hover, so spend that
 * moved from one kind to another never reads as no change. Its row's
 * focus opens the spend cell's split instead, which carries both periods.
 */
export function SplitChange({ amounts, previous, children }: SplitChangeProps) {
  return (
    <SplitTooltip amounts={amounts} previous={previous} note={null} opensOnRowFocus={false}>
      {children}
    </SplitTooltip>
  );
}
