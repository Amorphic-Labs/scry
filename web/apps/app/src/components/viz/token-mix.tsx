import { cn } from "cn";
import type { CSSProperties } from "react";
import { formatShare, formatValue } from "#/components/charts/format";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { Swatch } from "#/components/ui/swatch";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";

/** Tokens by kind, as a token mix splits them. */
export interface TokenKinds {
  readonly cacheRead: number;
  readonly cacheWrite: number;
  readonly uncached: number;
  readonly output: number;
}

// Each kind's name and colour, in the mix's order (web/DESIGN.md "Colour": token kinds take the
// categorical scale, never cobalt).
export const TOKEN_KINDS = [
  { id: "cacheRead", name: "Cache read", color: "var(--tok-read)" },
  { id: "cacheWrite", name: "Cache write", color: "var(--tok-write)" },
  { id: "uncached", name: "Uncached input", color: "var(--tok-uncached)" },
  { id: "output", name: "Output", color: "var(--tok-output)" },
] as const satisfies ReadonlyArray<{ id: keyof TokenKinds; name: string; color: string }>;

/**
 * How many of `cells` cells each count takes: its share rounded by largest remainder, every count
 * above zero at least one cell, the largest giving back what those minimums take; all zero cells
 * when every count is zero.
 */
export function waffleCells(counts: readonly number[], cells = 20): number[] {
  const total = counts.reduce((sum, count) => sum + count, 0);
  if (total === 0) return counts.map(() => 0);
  const exact = counts.map((count) => (count / total) * cells);
  const taken = exact.map((share, index) =>
    (counts[index] ?? 0) > 0 ? Math.max(1, Math.floor(share)) : 0,
  );
  let spare = cells - taken.reduce((sum, n) => sum + n, 0);
  const byRemainder = exact
    .map((share, index) => ({ index, rest: share - Math.floor(share) }))
    .filter(({ index }) => (counts[index] ?? 0) > 0)
    .toSorted((a, b) => b.rest - a.rest);
  for (let step = 0; spare > 0; step += 1, spare -= 1) {
    const at = byRemainder[step % byRemainder.length]?.index ?? 0;
    taken[at] = (taken[at] ?? 0) + 1;
  }
  while (spare < 0) {
    const largest = taken.indexOf(Math.max(...taken));
    taken[largest] = (taken[largest] ?? 1) - 1;
    spare += 1;
  }
  return taken;
}

/** A cell's kind colour, which its `bg-(--cell)` reads. */
interface CellStyle extends CSSProperties {
  "--cell"?: string | undefined;
}

interface TokenMixProps {
  tokens: TokenKinds;
  label?: string;
  /** Stretches the 20 cells to equal widths across the box, 2px apart, for a panel's own row. */
  fill?: boolean;
}

/**
 * A token mix as one 20-cell waffle (web/DESIGN.md "Charts"): each kind's share of the tokens in
 * cells of its colour, every kind with tokens at least one cell, so output always shows. Its hover
 * card reads each kind's tokens and share. Nothing for a total of zero.
 */
export function TokenMix({ tokens, label = "Tokens by kind", fill = false }: TokenMixProps) {
  const counts = TOKEN_KINDS.map((kind) => tokens[kind.id]);
  const total = counts.reduce((sum, count) => sum + count, 0);
  if (total === 0) return null;
  const cells = waffleCells(counts).flatMap((n, index) =>
    Array.from({ length: n }, () => TOKEN_KINDS[index]),
  );
  const parts = TOKEN_KINDS.map((kind, index) => ({ ...kind, count: counts[index] ?? 0 })).filter(
    (kind) => kind.count > 0,
  );
  const spoken = parts.map((kind) => `${kind.name} ${formatShare(kind.count / total)}`).join(", ");
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <span
            // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- cells drawn in spans have no source for an <img>; role=img makes them one picture with a name
            role="img"
            aria-label={`${label}: ${spoken}`}
            className={cn("flex gap-0.5", fill ? "w-full" : "w-fit")}
          />
        }
      >
        {cells.map((kind, index) => {
          const style: CellStyle = { "--cell": kind?.color };
          return (
            <span
              // oxlint-disable-next-line react/no-array-index-key -- the cells never reorder
              key={index}
              aria-hidden="true"
              data-kind={kind?.id}
              className={cn("h-1.5 bg-(--cell)", fill ? "flex-1" : "w-1.5")}
              style={style}
            />
          );
        })}
      </TooltipTrigger>
      <TooltipContent>
        <CardTitle>
          {label} · {formatValue(total, "count")}
        </CardTitle>
        {parts.map((kind) => (
          <CardRow key={kind.id} name={kind.name} swatch={<Swatch color={kind.color} />}>
            {formatValue(kind.count, "count")} · {formatShare(kind.count / total)}
          </CardRow>
        ))}
      </TooltipContent>
    </Tooltip>
  );
}

/** The largest kind of `tokens` and its share, for a waffle's visible note ("93% cache read"). */
export function largestKindNote(tokens: TokenKinds): string | null {
  const total = TOKEN_KINDS.reduce((sum, kind) => sum + tokens[kind.id], 0);
  if (total === 0) return null;
  let top: (typeof TOKEN_KINDS)[number] = TOKEN_KINDS[0];
  for (const kind of TOKEN_KINDS) if (tokens[kind.id] > tokens[top.id]) top = kind;
  return `${formatShare(tokens[top.id] / total)} ${top.name.toLowerCase()}`;
}

/**
 * The classes of a box holding a waffle and its key rows (`data-kind-row`): pointing at a row lights
 * that kind's cells and dims the rest, and pointing at a cell lights its row, in CSS alone.
 */
export const TOKEN_MIX_LINK = cn(
  "[&:has([data-kind-row=cacheRead]:hover)_[data-kind]:not([data-kind=cacheRead])]:opacity-25",
  "[&:has([data-kind-row=cacheWrite]:hover)_[data-kind]:not([data-kind=cacheWrite])]:opacity-25",
  "[&:has([data-kind-row=uncached]:hover)_[data-kind]:not([data-kind=uncached])]:opacity-25",
  "[&:has([data-kind-row=output]:hover)_[data-kind]:not([data-kind=output])]:opacity-25",
  "[&:has([data-kind=cacheRead]:hover)_[data-kind-row=cacheRead]]:bg-accent",
  "[&:has([data-kind=cacheWrite]:hover)_[data-kind-row=cacheWrite]]:bg-accent",
  "[&:has([data-kind=uncached]:hover)_[data-kind-row=uncached]]:bg-accent",
  "[&:has([data-kind=output]:hover)_[data-kind-row=output]]:bg-accent",
);
