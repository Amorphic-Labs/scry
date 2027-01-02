"use client";

import * as React from "react";
import { Popover as PopoverPrimitive } from "@base-ui/react/popover";
import { cn } from "cn";
import { HOVER_CARD } from "./hover-card";
import { POPUP_MOTION } from "./popup-motion";

/** A popover's trigger id, which names its popup unless the popup carries a name. */
interface TriggerIds {
  /** The id the trigger takes when its caller gives it none. */
  readonly ownId: string;
  /** The id the trigger has, its own or one a wrapper such as a tooltip's trigger gave it. */
  readonly triggerId: string;
  readonly setTriggerId: (id: string) => void;
}

const TriggerIdsContext = React.createContext<TriggerIds | null>(null);

function useTriggerIds(): TriggerIds {
  const ids = React.use(TriggerIdsContext);
  if (ids === null) throw new Error("a popover's part belongs inside its Popover");
  return ids;
}

function Popover({ ...props }: PopoverPrimitive.Root.Props) {
  const ownId = React.useId();
  const [triggerId, setTriggerId] = React.useState(ownId);
  return (
    // oxlint-disable-next-line react/jsx-no-constructed-context-values -- React Compiler memoizes this object
    <TriggerIdsContext value={{ ownId, triggerId, setTriggerId }}>
      <PopoverPrimitive.Root data-slot="popover" {...props} />
    </TriggerIdsContext>
  );
}

const FOCUS_RING =
  "focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring";

// A trigger's look, by where it sits; `default` leaves it to the element it renders.
const TRIGGER_VARIANTS = {
  default: "",
  // The folded sidebar's Filters button, a rail row (web/DESIGN.md "Shell"), selected while open.
  rail: `gap-2 rounded-sm text-sm text-fg-1 hover:bg-rail-hover hover:text-foreground aria-expanded:bg-rail-active ${FOCUS_RING}`,
  // The development data menu's row at the sidebar's foot, muted as development-only.
  "rail-menu": `gap-2 rounded-sm px-2 text-sm text-muted-foreground hover:bg-rail-hover hover:text-foreground ${FOCUS_RING}`,
  // The sparkline sits flush against the tile's edges, so its highlight stays inside them.
  spark: `hover:bg-accent focus-visible:bg-accent data-popup-open:bg-accent ${FOCUS_RING}`,
} as const;

interface PopoverTriggerProps extends PopoverPrimitive.Trigger.Props {
  variant?: keyof typeof TRIGGER_VARIANTS;
}

function PopoverTrigger({ id, variant = "default", className, ...props }: PopoverTriggerProps) {
  const { ownId, setTriggerId } = useTriggerIds();
  const triggerId = id ?? ownId;
  // The popup renders in a portal apart from the trigger, so the trigger reports the id it has.
  React.useLayoutEffect(() => setTriggerId(triggerId), [setTriggerId, triggerId]);
  return (
    <PopoverPrimitive.Trigger
      data-slot="popover-trigger"
      id={triggerId}
      className={
        typeof className === "function"
          ? (state) => cn(TRIGGER_VARIANTS[variant], className(state))
          : cn(TRIGGER_VARIANTS[variant], className)
      }
      {...props}
    />
  );
}

// A panel's surface and padding: `flush` for content with its own sections, `list` for rows that
// run to its sides, `compact` for a small menu, `hover-card` for a tip's card (web/DESIGN.md
// "Hover cards"), which closes at once and only fades in.
const CONTENT_VARIANTS = {
  default: "gap-3 p-4",
  flush: "gap-0 p-0",
  list: "gap-0 px-0 py-2",
  compact: "gap-2 p-3",
  "hover-card": cn(HOVER_CARD.surface, "w-auto gap-1.5 data-ending-style:transition-none"),
} as const;

interface PopoverContentProps
  extends
    PopoverPrimitive.Popup.Props,
    Pick<
      PopoverPrimitive.Positioner.Props,
      "align" | "alignOffset" | "positionMethod" | "side" | "sideOffset"
    > {
  variant?: keyof typeof CONTENT_VARIANTS;
}

function PopoverContent({
  className,
  align = "center",
  alignOffset = 0,
  positionMethod,
  side = "bottom",
  sideOffset = 4,
  variant = "default",
  ...props
}: PopoverContentProps) {
  const { triggerId } = useTriggerIds();
  return (
    <PopoverPrimitive.Portal>
      <PopoverPrimitive.Positioner
        align={align}
        alignOffset={alignOffset}
        positionMethod={positionMethod}
        side={side}
        sideOffset={sideOffset}
        className="isolate z-50"
      >
        <PopoverPrimitive.Popup
          data-slot="popover-content"
          // A dialog needs a name: its trigger's, such as "Menu" or a tip's "About the query".
          aria-labelledby={props["aria-label"] === undefined ? triggerId : undefined}
          className={cn(
            "z-50 flex max-h-(--available-height) w-72 max-w-(--available-width) origin-(--transform-origin) flex-col overflow-y-auto overscroll-contain rounded-lg bg-popover text-sm text-popover-foreground shadow-md outline-none",
            POPUP_MOTION,
            CONTENT_VARIANTS[variant],
            className,
          )}
          {...props}
        />
      </PopoverPrimitive.Positioner>
    </PopoverPrimitive.Portal>
  );
}

/** A button in the popover that closes it as it acts, such as one that opens a sheet over it. */
function PopoverClose({ ...props }: PopoverPrimitive.Close.Props) {
  return <PopoverPrimitive.Close data-slot="popover-close" {...props} />;
}

export { Popover, PopoverClose, PopoverContent, PopoverTrigger };
