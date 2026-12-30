import type { ReactNode } from "react";
import { CardNote } from "#/components/ui/hover-card";
import { MoneySplit, RANGE_NAME } from "#/components/ui/money-split";
import type { PeriodSpend } from "#/components/ui/money-split";
import { useRowTooltip } from "#/components/ui/row-tooltip";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { billingSplit } from "#/lib/billing";
import type { BillingAmounts } from "#/lib/billing";

interface SplitTooltipProps {
  /** The spend per billing kind, in dollars. */
  amounts: BillingAmounts;
  /** The compared period's spend, split beside it; null without one. */
  previous: PeriodSpend | null;
  note: string | null;
  opensOnRowFocus: boolean;
  children: ReactNode;
}

/**
 * A table cell's value with its split by billing kind on hover and for screen readers, and, when
 * `opensOnRowFocus`, shown while its row's own target holds the focus, since `j` and `k` move
 * between rows rather than cells. A row opens at most one on its focus, so two never overlap. The
 * Spend column's header defines the billing kinds, so the split holds none of their reasons.
 */
export function SplitTooltip({
  amounts,
  previous,
  note,
  opensOnRowFocus,
  children,
}: SplitTooltipProps) {
  const { open, onOpenChange, isInstant } = useRowTooltip();
  const spoken = [
    ...(previous === null
      ? [billingSplit(amounts)]
      : [
          `${RANGE_NAME}: ${billingSplit(amounts)}`,
          `${previous.name}: ${billingSplit(previous.amounts)}`,
        ]),
    ...(note === null ? [] : [note]),
  ];
  return (
    <Tooltip {...(opensOnRowFocus ? { open, onOpenChange } : {})}>
      {/* Above a row's stretched link, so the pointer reaches it. */}
      <TooltipTrigger render={<span className="relative z-1 cursor-default" />}>
        {children}
        <span className="sr-only">, {spoken.join(". ")}</span>
      </TooltipTrigger>
      {/* Beside the cell, clear of the row above that `k` returns to; a row's focus never fades. */}
      <TooltipContent side="left" isInstant={opensOnRowFocus && isInstant}>
        <MoneySplit amounts={amounts} previous={previous} />
        {note !== null && <CardNote>{note}</CardNote>}
      </TooltipContent>
    </Tooltip>
  );
}
