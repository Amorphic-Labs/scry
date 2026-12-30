import { useEffect, useEffectEvent, useState } from "react";
import type { ReactNode } from "react";
import { PointerCard, cardAnchorAt } from "#/components/ui/hover-card";
import type { CardAnchor } from "#/components/ui/hover-card";
import { useTimeCursorSelect } from "#/lib/time-cursor";

interface PointerReadoutProps<T> {
  target: HTMLElement | null;
  read: (event: PointerEvent) => T | null;
  children: (value: T) => ReactNode;
}

/**
 * A hand-drawn chart's hover card that listens to `target` itself, so a pointer move re-renders
 * only this readout, never the chart (web/DESIGN.md "Charts"): `read` names what is under the
 * pointer, or null, and `children` draws it. It shows while the shared cursor does, which every
 * exit, scroll, blur and Escape clears.
 */
export function PointerReadout<T>({ target, read, children }: PointerReadoutProps<T>) {
  const [tip, setTip] = useState<{ value: T; anchor: CardAnchor } | null>(null);
  const isCursorShown = useTimeCursorSelect((cursor) => cursor !== null);
  const readNow = useEffectEvent((event: PointerEvent) => read(event));
  useEffect(() => {
    if (target === null) return undefined;
    const move = (event: PointerEvent) => {
      const value = readNow(event);
      setTip(value === null ? null : { value, anchor: cardAnchorAt(event.clientX, event.clientY) });
    };
    const leave = () => setTip(null);
    target.addEventListener("pointermove", move);
    target.addEventListener("pointerleave", leave);
    return () => {
      target.removeEventListener("pointermove", move);
      target.removeEventListener("pointerleave", leave);
    };
  }, [target]);
  return tip === null || !isCursorShown ? null : (
    <PointerCard anchor={tip.anchor} onDismiss={() => setTip(null)}>
      {children(tip.value)}
    </PointerCard>
  );
}
