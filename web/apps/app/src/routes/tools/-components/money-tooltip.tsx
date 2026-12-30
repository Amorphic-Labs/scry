import { use } from "react";
import type { ReactNode } from "react";
import { CardDivider } from "#/components/ui/hover-card";
import { RowFocusContext, useRowTooltip } from "#/components/ui/row-tooltip";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";

/** Which money cell a row's keyboard focus opens, with a neighbouring split in that same tooltip. */
type RowFocus = { effect: "opens"; neighbour: ReactNode } | { effect: "defers" };

interface MoneyTooltipProps {
  /** The cell's money, such as a `MoneyCell`, or words such as "No price". */
  shown: ReactNode;
  label: string;
  content: ReactNode;
  rowFocus: RowFocus;
}

/** A billing split on hover or row focus; only one money cell opens while its row holds focus. */
export function MoneyTooltip({ shown, label, content, rowFocus }: MoneyTooltipProps) {
  const { open, onOpenChange, isInstant } = useRowTooltip();
  const isRowFocused = use(RowFocusContext);
  const opens = rowFocus.effect === "opens";
  return (
    <Tooltip {...(opens ? { open, onOpenChange } : {})}>
      <TooltipTrigger render={<span className="cursor-default" />}>
        {shown}
        <span className="sr-only">, {label}</span>
      </TooltipTrigger>
      {/* While the row holds focus, the deferring cell's split is in the tooltip that opens. */}
      {(opens || !isRowFocused) && (
        <TooltipContent side="left" isInstant={opens && isInstant}>
          {content}
          {rowFocus.effect === "opens" && rowFocus.neighbour !== null && (
            <CardDivider>{rowFocus.neighbour}</CardDivider>
          )}
        </TooltipContent>
      )}
    </Tooltip>
  );
}
