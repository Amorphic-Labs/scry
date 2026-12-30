import type { Tooltip as TooltipPrimitive } from "@base-ui/react/tooltip";
import { createContext, use, useState } from "react";

/**
 * Whether the row's own target, the link or button `j` and `k` focus, holds the focus, which
 * `TableRow` provides; false outside a row, where no row focus can open a tooltip.
 */
export const RowFocusContext = createContext(false);

/** What a tooltip in a table row passes to `Tooltip` (`open`, `onOpenChange`) and `TooltipContent` (`isInstant`). */
interface RowTooltip {
  readonly open: boolean;
  readonly onOpenChange: NonNullable<TooltipPrimitive.Root.Props["onOpenChange"]>;
  readonly isInstant: boolean;
}

/**
 * A table row's tooltip, open on hover and while its row's own target holds the focus, since `j`
 * and `k` move between rows rather than cells; Escape closes one the focus opened until that
 * target loses the focus (WCAG 1.4.13), and the focus opens it without a fade.
 */
export function useRowTooltip(): RowTooltip {
  const isRowFocused = use(RowFocusContext);
  const [isHovered, setIsHovered] = useState(false);
  const [isDismissed, setIsDismissed] = useState(false);
  if (isDismissed && !isRowFocused) setIsDismissed(false);
  return {
    open: (isHovered || isRowFocused) && !isDismissed,
    onOpenChange: (open, details) => {
      setIsHovered(open);
      if (!open && details.reason === "escape-key") setIsDismissed(true);
    },
    isInstant: isRowFocused,
  };
}
