import * as React from "react";
import { Dialog as SheetPrimitive } from "@base-ui/react/dialog";
import { cn } from "cn";

import { useIsPhone } from "#/lib/breakpoints";
import { Button } from "./button";
import { BACKDROP_MOTION } from "./popup-motion";
import XIcon from "lucide-react/icons/x";

/** Whether the open sheet sits beside the page, without a backdrop, rather than over it. */
const SheetBesideContext = React.createContext(false);

/**
 * A side sheet. `modal={false}` makes it a panel beside the list it details: no backdrop, the
 * page stays usable, and only Escape or its close button closes it. `modal="trap-focus"` draws the
 * same panel but keeps the focus in it until it closes, for a panel that covers part of the page.
 * On a phone it stays modal, since it fills the screen.
 */
function Sheet({ modal = true, disablePointerDismissal, ...props }: SheetPrimitive.Root.Props) {
  const isPhone = useIsPhone();
  const isBeside = !isPhone && modal !== true;
  return (
    <SheetBesideContext value={isBeside}>
      <SheetPrimitive.Root
        data-slot="sheet"
        modal={isBeside ? modal : true}
        disablePointerDismissal={isBeside || disablePointerDismissal}
        {...props}
      />
    </SheetBesideContext>
  );
}

function SheetPortal({ ...props }: SheetPrimitive.Portal.Props) {
  return <SheetPrimitive.Portal data-slot="sheet-portal" {...props} />;
}

interface SheetOverlayProps extends SheetPrimitive.Backdrop.Props {
  isInstant: boolean;
}

function SheetOverlay({ className, isInstant, ...props }: SheetOverlayProps) {
  return (
    <SheetPrimitive.Backdrop
      data-slot="sheet-overlay"
      className={cn("fixed inset-0 z-50 bg-scrim", !isInstant && BACKDROP_MOTION, className)}
      {...props}
    />
  );
}

interface SheetContentProps extends SheetPrimitive.Popup.Props {
  side?: "top" | "right" | "bottom" | "left";
  showCloseButton?: boolean;
  /** Opens and closes without sliding, for a sheet opened from the keyboard (web/DESIGN.md Motion). */
  isInstant?: boolean;
  /**
   * `panel` frames a sheet beside a list as one of the page's panels from 1100px up: rounded,
   * ringed, flat, and only as tall as its content. Below that it covers the page edge to edge.
   */
  frame?: "edge" | "panel";
}

function SheetContent({
  className,
  children,
  side = "right",
  showCloseButton = true,
  isInstant = false,
  frame = "edge",
  ...props
}: SheetContentProps) {
  const isBeside = React.use(SheetBesideContext);
  return (
    <SheetPortal>
      {!isBeside && <SheetOverlay isInstant={isInstant} />}
      <SheetPrimitive.Popup
        data-slot="sheet-content"
        data-side={side}
        className={cn(
          "fixed z-50 flex max-h-dvh flex-col overflow-y-auto overscroll-contain bg-card text-sm text-card-foreground shadow-md data-ending-style:opacity-0 data-starting-style:opacity-0 data-[side=bottom]:inset-x-0 data-[side=bottom]:bottom-0 data-[side=bottom]:h-auto data-[side=bottom]:data-ending-style:translate-y-10 data-[side=bottom]:data-starting-style:translate-y-10 data-[side=left]:inset-y-0 data-[side=left]:left-0 data-[side=left]:h-full data-[side=left]:w-3/4 data-[side=left]:data-ending-style:-translate-x-10 data-[side=left]:data-starting-style:-translate-x-10 data-[side=right]:inset-y-0 data-[side=right]:right-0 data-[side=right]:size-full data-[side=right]:data-ending-style:translate-x-10 data-[side=right]:data-starting-style:translate-x-10 data-[side=top]:inset-x-0 data-[side=top]:top-0 data-[side=top]:h-auto data-[side=top]:data-ending-style:-translate-y-10 data-[side=top]:data-starting-style:-translate-y-10 motion-reduce:transition-none sm:data-[side=left]:max-w-sm sm:data-[side=right]:w-115",
          !isInstant &&
            "transition-[opacity,translate] duration-150 ease-out data-ending-style:duration-100",
          frame === "panel" &&
            "min-[1101px]:rounded-lg min-[1101px]:shadow-none min-[1101px]:ring-1 min-[1101px]:ring-line min-[1101px]:data-[side=right]:h-auto min-[1101px]:data-[side=right]:max-h-[calc(100dvh-84px)]",
          className,
        )}
        {...props}
      >
        {children}
        {showCloseButton && (
          <SheetPrimitive.Close
            data-slot="sheet-close"
            render={
              <Button
                variant="ghost"
                className="absolute top-2.5 right-2"
                size="icon"
                aria-label="Close"
              />
            }
          >
            <XIcon />
          </SheetPrimitive.Close>
        )}
      </SheetPrimitive.Popup>
    </SheetPortal>
  );
}

function SheetHeader({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="sheet-header"
      className={cn("flex flex-col gap-0.5 px-4 py-3.5", className)}
      {...props}
    />
  );
}

interface SheetTitleProps extends SheetPrimitive.Title.Props {
  /** `medium` sets the title at a panel heading's weight, for a sheet framed as a panel. */
  weight?: "semibold" | "medium";
}

/** A sheet's title, on one line that ends in an ellipsis. */
function SheetTitle({ className, weight = "semibold", ...props }: SheetTitleProps) {
  return (
    <SheetPrimitive.Title
      data-slot="sheet-title"
      className={cn(
        "truncate text-sm text-foreground",
        weight === "medium" ? "font-medium" : "font-semibold",
        className,
      )}
      {...props}
    />
  );
}

function SheetDescription({ className, ...props }: SheetPrimitive.Description.Props) {
  return (
    <SheetPrimitive.Description
      data-slot="sheet-description"
      className={cn("text-xs text-muted-foreground", className)}
      {...props}
    />
  );
}

export { Sheet, SheetContent, SheetHeader, SheetTitle, SheetDescription };
