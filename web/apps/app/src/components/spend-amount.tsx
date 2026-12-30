import type { CostByBillingKindOutput } from "@scry/api/model";
import type { ReactNode } from "react";
import { CardNote } from "#/components/ui/hover-card";
import { MoneySplit } from "#/components/ui/money-split";
import { NO_VALUE, countOf } from "#/components/charts/format";
import { MoneyCell } from "#/components/ui/money-cell";
import type { MoneyPrefix } from "#/components/ui/money-cell";
import { useRowTooltip } from "#/components/ui/row-tooltip";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import {
  BILLING_UNKNOWN_REASON,
  billingSplit,
  dollarAmounts,
  presentBillingKinds,
  spendText,
  useSpendBasis,
} from "#/lib/billing";
import type { BillingAmounts, SpendBasis } from "#/lib/billing";

/** A spend as it reads: its amount, its split, and the notes that explain it. */
interface SpendReading {
  /**
   * The spend toward the top bar's basis (`spendText`); a dash when every call is unpriced rather
   * than a cost of nothing.
   */
  readonly amount: string;
  /** Its split by billing kind; null when every call is unpriced. */
  readonly split: string | null;
  /** Why any billing is unknown, and the call lines the estimate leaves out. */
  readonly notes: readonly string[];
}

/**
 * How `cost`, with `unpricedLineCount` call lines no price covers, reads toward `basis` wherever a
 * spend shows.
 */
export function spendReading(
  cost: CostByBillingKindOutput,
  unpricedLineCount: number,
  basis: SpendBasis,
): SpendReading {
  const amounts = dollarAmounts(cost);
  const hasPrice = !isUnpriced(amounts, unpricedLineCount);
  return {
    amount: hasPrice ? spendText(amounts, basis) : NO_VALUE,
    split: hasPrice ? billingSplit(amounts) : null,
    notes: [
      ...(amounts.unknown > 0 ? [BILLING_UNKNOWN_REASON] : []),
      ...(unpricedLineCount === 0
        ? []
        : [`Leaves out ${countOf(unpricedLineCount, "unpriced call line")}`]),
    ],
  };
}

/**
 * Whether a spend of `amounts`, with `unpricedLineCount` call lines no price covers, is unknown
 * rather than a cost of nothing: no call it counts had a price.
 */
export function isUnpriced(amounts: BillingAmounts, unpricedLineCount: number): boolean {
  return presentBillingKinds(amounts).length === 0 && unpricedLineCount > 0;
}

interface SpendAmountProps {
  /** The estimate, per billing kind, in nano-dollars. */
  cost: CostByBillingKindOutput;
  /** The call lines with no price in force, which the estimate leaves out. */
  unpricedLineCount: number;
  /** Where the figure's prefix sits: inline in a label-value list or a sentence (`MoneyPrefix`). */
  prefix?: MoneyPrefix;
  /** Another reading in the same row, so keyboard focus opens just one card. */
  focusDetail?: ReactNode;
}

/**
 * An estimated spend as one figure toward the top bar's basis (`MoneyCell`), with its split by
 * billing kind on hover, while its row's own target holds the focus and for screen
 * readers: why its billing is unknown when the split says so, and the call lines the estimate
 * leaves out. A spend whose calls are all unpriced shows a dash, not a cost of nothing.
 */
export function SpendAmount({
  cost,
  unpricedLineCount,
  prefix = "slot",
  focusDetail,
}: SpendAmountProps) {
  const { open, onOpenChange, isInstant } = useRowTooltip();
  const { amount, split, notes } = spendReading(cost, unpricedLineCount, useSpendBasis());
  const lines = [...(split === null ? [] : [split]), ...notes];
  return (
    <Tooltip open={open} onOpenChange={onOpenChange}>
      {/* Above a row's stretched link, so the pointer reaches it. */}
      <TooltipTrigger render={<span className="relative z-1 cursor-default" />}>
        {amount === NO_VALUE ? amount : <MoneyCell amounts={dollarAmounts(cost)} prefix={prefix} />}
        <span className="sr-only">, {lines.join(" ")}</span>
      </TooltipTrigger>
      <TooltipContent side="left" isInstant={isInstant}>
        {split !== null && <MoneySplit amounts={dollarAmounts(cost)} />}
        {notes.map((note) => (
          <CardNote key={note}>{note}</CardNote>
        ))}
        {isInstant && focusDetail}
      </TooltipContent>
    </Tooltip>
  );
}
