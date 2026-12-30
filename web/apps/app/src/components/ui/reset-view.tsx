import { createContext, use } from "react";
import type { ReactNode } from "react";
import { createPortal } from "react-dom";
import RotateCcwIcon from "lucide-react/icons/rotate-ccw";
import { Button } from "./button";
import { Tooltip, TooltipContent, TooltipTrigger } from "./tooltip";

// The title row's reset slot, where a chart or table in the section puts its reset button.
const ResetSlotContext = createContext<HTMLElement | null>(null);

/**
 * The slot at a title row's right content edge for its section's reset button (web/DESIGN.md
 * "Charts", "Sections"): 28px, reserved once a chart or table registers, so nothing shifts when the
 * button shows. Wraps the section's content, which reaches the slot through context.
 */
export function ResetSlotProvider({
  slot,
  children,
}: {
  slot: HTMLElement | null;
  children: ReactNode;
}) {
  return <ResetSlotContext value={slot}>{children}</ResetSlotContext>;
}

interface ResetSlotProps {
  ref: (element: HTMLElement | null) => void;
  isReserved?: boolean;
}

/** The slot element itself; `ref` gives it to `ResetSlotProvider`. */
export function ResetSlot({ ref, isReserved = false }: ResetSlotProps) {
  // A chart title always gets a reset, so reserve it even before the plot loads.
  return (
    <span
      ref={ref}
      className={isReserved ? "-mr-2 flex size-7 shrink-0" : "-mr-2 flex shrink-0 empty:hidden"}
    />
  );
}

/**
 * "Reset view": restores a chart's or table's default view (hidden series, sort, filters,
 * widths, scroll). Shown while the view differs from its default; invisible otherwise, its place
 * kept. In the section's title row when it has a reset slot, else over its block's top right (the
 * block positioned).
 */
export function ResetView({
  isChanged,
  onReset,
  label = "Reset view",
}: {
  isChanged: boolean;
  onReset: () => void;
  label?: string;
}) {
  const slot = use(ResetSlotContext);
  const button = (
    <Tooltip>
      <TooltipTrigger
        render={
          <Button
            variant="ghost"
            size="icon"
            aria-label={label}
            // Invisible, not removed, so the title row keeps its layout while the view is default.
            className={isChanged ? undefined : "invisible"}
            aria-hidden={!isChanged}
            tabIndex={isChanged ? 0 : -1}
            onClick={onReset}
          />
        }
      >
        <RotateCcwIcon aria-hidden="true" />
      </TooltipTrigger>
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  );
  // Without a title row to hold it, it floats at its block's top right, taking no room.
  return slot === null ? (
    <span className="absolute top-0 right-0 z-10">{button}</span>
  ) : (
    createPortal(button, slot)
  );
}
