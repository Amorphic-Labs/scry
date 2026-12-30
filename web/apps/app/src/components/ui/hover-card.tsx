import { cn } from "cn";
import { useEffect, useEffectEvent } from "react";
import type { CSSProperties, ReactNode } from "react";
import { createPortal } from "react-dom";
import { onTimeCursorReset } from "#/lib/time-cursor";

/**
 * Every hover card's anatomy (web/DESIGN.md "Hover cards"): the chart tooltips' surface, rows and
 * divider, as class names, so the canvas charts' HTML tooltips (`options.ts`) and the React cards
 * below draw from one source. A tooltip, a detail card and a pointer card all use them.
 */
export const HOVER_CARD = {
  surface: "max-w-80 bg-popover px-2.5 py-2 text-xs leading-5 text-popover-foreground shadow-md",
  /** What the card is about, such as a bucket's time or a step's name. */
  title: "mb-1.5 text-2xs leading-4 text-muted-foreground",
  row: "flex items-center gap-5",
  name: "flex min-w-0 items-center gap-2",
  value: "ml-auto whitespace-nowrap tabular-nums",
  /** A muted line under a row, such as what a total is made of. */
  detail: "leading-4 text-muted-foreground",
  /** The hairline over a card's footer rows, such as a total or the previous period. */
  divider: "mt-1.5 border-t border-line pt-1.5",
  /** A muted sentence after the rows, such as a caveat. */
  note: "mt-1.5 max-w-72 leading-4 text-muted-foreground",
} as const;

interface CardTitleProps {
  children: ReactNode;
}

/** A hover card's muted heading line, such as a bucket's time or a compared period's name. */
export function CardTitle({ children }: CardTitleProps) {
  return <p className={HOVER_CARD.title}>{children}</p>;
}

interface CardRowProps {
  /** The row's name, such as a series or a billing kind. */
  name: ReactNode;
  /** A swatch before the name, for a row that stands for a chart series. */
  swatch?: ReactNode;
  /** A muted line under the row. */
  detail?: ReactNode;
  className?: string;
  /** The row's value, right-aligned in tabular figures. */
  children: ReactNode;
}

/** One name and value line of a hover card, as the chart tooltips draw theirs. */
export function CardRow({ name, swatch, detail, className, children }: CardRowProps) {
  return (
    <>
      <div className={cn(HOVER_CARD.row, className)}>
        <span className={HOVER_CARD.name}>
          {swatch}
          {name}
        </span>
        <span className={HOVER_CARD.value}>{children}</span>
      </div>
      {detail !== undefined && <p className={HOVER_CARD.detail}>{detail}</p>}
    </>
  );
}

interface CardDividerProps {
  children: ReactNode;
}

/** A card's footer under the hairline, such as a total or a compared period. */
export function CardDivider({ children }: CardDividerProps) {
  return <div className={HOVER_CARD.divider}>{children}</div>;
}

interface CardNoteProps {
  children: ReactNode;
}

/** A muted sentence after a card's rows, such as a caveat about what its figures leave out. */
export function CardNote({ children }: CardNoteProps) {
  return <p className={HOVER_CARD.note}>{children}</p>;
}

/** The desired position of a pointer card, kept inside the viewport by `pointer-card`. */
export interface CardAnchor {
  readonly x: string;
  readonly y: string;
}

interface CardStyle extends CSSProperties {
  "--card-x": string;
  "--card-y": string;
}

/** Put the card on the roomier side of the mark, 12px clear of it. */
export function cardAnchorAt(x: number, y: number): CardAnchor {
  const offset = (point: number, size: number) =>
    point > size / 2 ? `calc(${point - 12}px - 100%)` : `${point + 12}px`;
  return {
    x: offset(x, globalThis.innerWidth),
    y: offset(y, globalThis.innerHeight),
  };
}

interface PointerCardProps {
  anchor: CardAnchor;
  onDismiss: () => void;
  children: ReactNode;
}

/**
 * A hand-drawn chart's hover card, which follows the pointer as the canvas charts' does: on the
 * body, outside clipping panels. Its marks name themselves to screen readers, so the card is
 * hidden from them. Scroll invalidates the anchor even if the pointer never leaves the mark.
 */
export function PointerCard({ anchor, onDismiss, children }: PointerCardProps) {
  const style: CardStyle = { "--card-x": anchor.x, "--card-y": anchor.y };
  const dismiss = useEffectEvent(onDismiss);
  useEffect(() => onTimeCursorReset(() => dismiss()), []);
  return createPortal(
    <div
      aria-hidden="true"
      data-slot="hover-card"
      className={cn(
        HOVER_CARD.surface,
        "pointer-events-none fixed top-0 left-0 z-50 w-max pointer-card wrap-anywhere",
      )}
      style={style}
    >
      {children}
    </div>,
    document.body,
  );
}
