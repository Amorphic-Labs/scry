import { useEffect, useId, useRef, useState } from "react";
import type {
  FocusEvent,
  HTMLAttributes,
  KeyboardEvent,
  PointerEvent,
  ReactElement,
  ReactNode,
  Ref,
} from "react";
import type { useRowTooltip } from "./row-tooltip";
import { TOOLTIP_DELAY_MS, Tooltip, TooltipContent } from "./tooltip";

interface TriggerProps extends Pick<
  HTMLAttributes<HTMLElement>,
  | "className"
  | "children"
  | "aria-describedby"
  | "onPointerEnter"
  | "onPointerLeave"
  | "onPointerDown"
  | "onPointerUp"
  | "onPointerCancel"
  | "onFocus"
  | "onBlur"
  | "onKeyDown"
> {
  "data-slot"?: string;
  ref?: Ref<HTMLElement>;
}

/** A tip that opens this soon after another closed opens at once, as moving along a row does. */
const WARM_MS = TOOLTIP_DELAY_MS;
/** How long a touch holds before the tip opens, and how long the tip then stays. */
const LONG_PRESS_MS = 500;
const TOUCH_TIP_MS = 4000;
let lastClosedAtMs = Number.NEGATIVE_INFINITY;

function markClosed(): void {
  lastClosedAtMs = performance.now();
}

function isWarm(): boolean {
  return performance.now() - lastClosedAtMs < WARM_MS;
}

interface TipTiming {
  delayMs: number;
  showMs?: number;
}

interface InlineTipProps {
  /** The mark or text to anchor the tip to. */
  children: ReactElement<TriggerProps>;
  /** With no tip, the children show only when the text is clipped. */
  tip?: ReactNode;
  side?: "top" | "bottom";
  /** Also open on the row's keyboard stop, using the same anchor as a long press. */
  row?: ReturnType<typeof useRowTooltip> | undefined;
}

/**
 * A row or a plot can hold hundreds of marks. Give each one its own hit area but mount the
 * floating surface only for the mark the reader is inspecting (web/DESIGN.md "Hover cards").
 */
export function InlineTip({ children, tip, side = "top", row }: InlineTipProps) {
  const rowAnchor = useRef<HTMLElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  // The element the open tip points at; null while it is closed.
  const [anchor, setAnchor] = useState<HTMLElement | null>(null);
  const isOpen = anchor !== null || row?.open === true;
  const tipId = useId();
  useEffect(() => () => clearTimeout(timer.current), []);

  // `showMs` closes the tip by itself, as a touch screen has no pointer leaving.
  const openAfter = (target: HTMLElement, { delayMs, showMs }: TipTiming) => {
    clearTimeout(timer.current);
    timer.current = setTimeout(() => {
      // Only measure text the pointer rested on. Sweeping a long list never needs layout.
      if (tip === undefined && target.scrollWidth <= target.clientWidth) return;
      setAnchor(target);
      if (showMs !== undefined) timer.current = setTimeout(() => setAnchor(null), showMs);
    }, delayMs);
  };
  const close = () => {
    clearTimeout(timer.current);
    if (isOpen) markClosed();
    setAnchor(null);
  };

  const { type: Element, props: own } = children;
  const trigger = (
    <Element
      {...own}
      {...(row === undefined ? {} : { ref: rowAnchor })}
      data-slot="tooltip-trigger"
      aria-describedby={isOpen ? tipId : own["aria-describedby"]}
      onPointerEnter={(event: PointerEvent<HTMLElement>) => {
        own.onPointerEnter?.(event);
        if (event.pointerType === "touch") return;
        openAfter(event.currentTarget, { delayMs: isWarm() ? 0 : TOOLTIP_DELAY_MS });
      }}
      onPointerLeave={(event: PointerEvent<HTMLElement>) => {
        own.onPointerLeave?.(event);
        // A touch leaves as it lifts, which would close the tip a long press just opened.
        if (event.pointerType !== "touch") close();
      }}
      onPointerDown={(event: PointerEvent<HTMLElement>) => {
        own.onPointerDown?.(event);
        if (event.pointerType === "touch")
          openAfter(event.currentTarget, { delayMs: LONG_PRESS_MS, showMs: TOUCH_TIP_MS });
        else close();
      }}
      onPointerUp={(event: PointerEvent<HTMLElement>) => {
        own.onPointerUp?.(event);
        if (event.pointerType === "touch" && !isOpen) clearTimeout(timer.current);
      }}
      onPointerCancel={(event: PointerEvent<HTMLElement>) => {
        own.onPointerCancel?.(event);
        close();
      }}
      onFocus={(event: FocusEvent<HTMLElement>) => {
        own.onFocus?.(event);
        if (event.currentTarget.matches(":focus-visible"))
          openAfter(event.currentTarget, { delayMs: 0 });
      }}
      onBlur={(event: FocusEvent<HTMLElement>) => {
        own.onBlur?.(event);
        close();
      }}
      onKeyDown={(event: KeyboardEvent<HTMLElement>) => {
        own.onKeyDown?.(event);
        if (event.key === "Escape" && isOpen) close();
      }}
    >
      {own.children}
    </Element>
  );
  return (
    <>
      {trigger}
      {isOpen && (
        <Tooltip
          open
          onOpenChange={(next, details) => {
            if (row?.isInstant === true) row.onOpenChange(next, details);
            if (!next) close();
          }}
        >
          <TooltipContent
            anchor={anchor ?? rowAnchor}
            id={tipId}
            side={side}
            isInstant={row?.isInstant === true}
          >
            {tip ?? own.children}
          </TooltipContent>
        </Tooltip>
      )}
    </>
  );
}
