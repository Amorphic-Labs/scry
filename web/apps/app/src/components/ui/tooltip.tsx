import { Tooltip as TooltipPrimitive } from "@base-ui/react/tooltip";
import { cn } from "cn";
import { HOVER_CARD } from "./hover-card";
import { POPUP_MOTION } from "./popup-motion";

/** How long a pointer rests on a trigger before its tooltip opens, for every tooltip in the app. */
export const TOOLTIP_DELAY_MS = 400;

function TooltipProvider({ delay = TOOLTIP_DELAY_MS, ...props }: TooltipPrimitive.Provider.Props) {
  return <TooltipPrimitive.Provider data-slot="tooltip-provider" delay={delay} {...props} />;
}

function Tooltip({ ...props }: TooltipPrimitive.Root.Props) {
  return <TooltipPrimitive.Root data-slot="tooltip" {...props} />;
}

function TooltipTrigger({ ...props }: TooltipPrimitive.Trigger.Props) {
  return <TooltipPrimitive.Trigger data-slot="tooltip-trigger" {...props} />;
}

interface TooltipContentProps
  extends
    TooltipPrimitive.Popup.Props,
    Pick<
      TooltipPrimitive.Positioner.Props,
      "align" | "alignOffset" | "anchor" | "side" | "sideOffset"
    > {
  /**
   * Opens without a fade, for a tooltip its caller opens from the keyboard, such as on a row
   * `j` focuses; Base UI marks only the opens it makes itself (web/DESIGN.md Motion).
   */
  isInstant?: boolean;
}

function TooltipContent({
  className,
  side = "top",
  sideOffset = 4,
  align = "center",
  alignOffset = 0,
  isInstant = false,
  anchor,
  children,
  ...props
}: TooltipContentProps) {
  return (
    <TooltipPrimitive.Portal>
      <TooltipPrimitive.Positioner
        align={align}
        alignOffset={alignOffset}
        side={side}
        sideOffset={sideOffset}
        {...(anchor === undefined ? {} : { anchor })}
        className="isolate z-50"
      >
        <TooltipPrimitive.Popup
          data-slot="tooltip-content"
          className={cn(
            HOVER_CARD.surface,
            "z-50 w-fit origin-(--transform-origin)",
            !isInstant && POPUP_MOTION,
            // A hover card closes at once (web/DESIGN.md "Hover cards"); only its open fades.
            "data-ending-style:transition-none",
            className,
          )}
          {...props}
        >
          {children}
        </TooltipPrimitive.Popup>
      </TooltipPrimitive.Positioner>
    </TooltipPrimitive.Portal>
  );
}

export { Tooltip, TooltipTrigger, TooltipContent, TooltipProvider };
