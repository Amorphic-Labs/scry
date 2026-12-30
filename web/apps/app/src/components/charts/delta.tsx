import { cn } from "cn";
import type { ReactNode } from "react";
import { formatPoints, formatValue } from "./format";
import type { ChartUnit } from "./format";

const ARROW = { up: "▲", down: "▼" } as const;
// A true minus, as wide as the plus, so a column of changes lines up.
const SIGN = { up: "+", down: "−" } as const;

interface DeltaProps {
  value: number;
  /** The compared period's value. */
  previous: number;
  /** A percentage moves in points; every other unit by its percent change or its amount. */
  unit: ChartUnit;
  /** The direction of change that needs a look, such as "up" for spend; null when neither does. */
  worse: "up" | "down" | null;
  /**
   * `percent` shows an arrow and the percent change, for a sum or a count. `absolute` shows the
   * signed change in the value's unit alone ("+120 ms", "+0.4 tok/s"), for a value whose percent
   * change means nothing, such as a percentile or a ratio. `change` leads with the change in the
   * value's unit ("+$46.12"), the percent after it in the muted ink, so a table's largest mover
   * reads first. A percentage's change reads one way in every form: signed, in points ("−2.1 pts").
   */
  form: "percent" | "absolute" | "change";
  /**
   * What a change from nothing (a value with nothing before it) reads in a form that shows a
   * percent: "new" when undefined, the label given, such as "no data before Oct 13", or with null
   * the change's amount alone, as `absolute` shows it, since its percent has no value.
   */
  newLabel?: string | null | undefined;
  /** Set while the values are a failed refresh's last good ones: the change stays, in grey. */
  isStale?: boolean;
  className?: string;
}

/** A change as it is shown: the way it moves, null when it shows as none, and its size's text. */
interface Move {
  readonly direction: "up" | "down" | null;
  readonly text: string;
}

/** An amount in `unit` as it is shown, which moves unless it shows as zero. */
function amountMove(amount: number, unit: ChartUnit): Move {
  const text = formatValue(Math.abs(amount), unit);
  if (text === formatValue(0, unit)) return { direction: null, text };
  return { direction: amount < 0 ? "down" : "up", text };
}

/**
 * The percent change, or a percentage's change in points, rounded to the tenth it shows; null when
 * the compared value gives no finite change.
 */
function percentMove(value: number, previous: number, unit: ChartUnit): Move | null {
  // A percentage's change is its absolute change, in points.
  const change = unit === "percent" ? value - previous : ((value - previous) / previous) * 100;
  if (!Number.isFinite(change)) return null;
  // The size is rounded, not the signed change, so a move reads the same size up or down.
  const isNone = Math.round(Math.abs(change) * 10) === 0;
  const size = isNone ? 0 : Math.abs(change);
  const text = unit === "percent" ? formatPoints(size) : formatValue(size, "percent");
  if (isNone) return { direction: null, text };
  return { direction: change < 0 ? "down" : "up", text };
}

/**
 * The change as `form` lays it out, around `reading`, the move's text with the words screen readers
 * hear: the change form leads with `amount`, the change in the value's unit.
 */
function formText(
  form: DeltaProps["form"],
  move: Move,
  amount: Move,
  reading: ReactNode,
): ReactNode {
  switch (form) {
    case "percent":
      return (
        <>
          {move.direction !== null && (
            <span aria-hidden="true" className="mr-0.5">
              {ARROW[move.direction]}
            </span>
          )}
          {reading}
        </>
      );
    case "absolute":
      return (
        <>
          <span aria-hidden="true">{move.direction === null ? "" : SIGN[move.direction]}</span>
          {reading}
        </>
      );
    case "change":
      return (
        <>
          {`${amount.direction === null ? "" : SIGN[amount.direction]}${amount.text}`}
          <span className="sr-only">, </span>
          <span data-slot="delta-percent" className="ml-1.5 font-normal text-muted-foreground">
            {reading}
          </span>
        </>
      );
    default: {
      const unknown: never = form;
      throw new Error(`cannot render delta form ${String(unknown)}`);
    }
  }
}

/**
 * A value's move against the compared period, as an arrow and a change, in `critical` only when it
 * moves the way `worse` names and the values are fresh; screen readers hear the direction and
 * "worse", so red is never the only cue. A change that rounds to none reads "no change", with no
 * arrow or sign and never red, though the change form still leads with the amount and its sign. In
 * a form that shows a percent, a value with nothing before it reads `newLabel`, or its amount when
 * that is null; renders nothing when the compared value gives no other finite change.
 */
export function Delta({
  value,
  previous,
  unit,
  worse,
  form,
  newLabel = "new",
  isStale = false,
  className,
}: DeltaProps) {
  // A percentage's change reads one way in every form: signed, in points; a change from nothing
  // with no label reads as its amount.
  const isFromNothing = previous === 0 && value > 0;
  const shown = unit === "percent" || (isFromNothing && newLabel === null) ? "absolute" : form;
  if (shown !== "absolute" && isFromNothing) {
    return (
      // Wraps between words where it is longer than its column, as "no data before Oct 13" is on a phone.
      <span
        className={cn("text-sm whitespace-normal text-muted-foreground tabular-nums", className)}
      >
        {newLabel}
      </span>
    );
  }
  if (!Number.isFinite(value - previous)) return null;
  // The amount keeps its sign when its percent rounds to none: a $400 move of $1M is still a move.
  const amount = amountMove(value - previous, unit);
  // A percentage's points come from percentMove, since its amount would read as a percent.
  const move =
    shown === "absolute" && unit !== "percent" ? amount : percentMove(value, previous, unit);
  if (move === null) return null;
  const isBad = move.direction !== null && move.direction === worse && !isStale;
  const reading = (
    <>
      <span className="sr-only">{move.direction ?? "no change"} </span>
      {move.text}
      {isBad && <span className="sr-only">, worse</span>}
    </>
  );
  return (
    <span
      className={cn(
        "text-sm font-medium tabular-nums",
        isBad && "text-critical",
        !isBad && (isStale ? "text-muted-foreground" : "text-fg-1"),
        className,
      )}
    >
      {formText(shown, move, amount, reading)}
    </span>
  );
}
