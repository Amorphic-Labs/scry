import { cn } from "cn";
import type { ReactNode } from "react";

/** One cell of a fact grid. */
export interface Fact {
  /** The label above the value; unique within its grid. */
  readonly label: string;
  readonly value: ReactNode;
  /** Sets the value at 12px in tabular figures, for ids, times and numbers. */
  readonly isData?: boolean;
}

// A cell needs about 160px for its value, so a narrow container drops columns: one below 320px,
// and at most two below 512px.
const COLUMNS = {
  2: "grid-cols-1 @xs:grid-cols-2",
  3: "grid-cols-1 @xs:grid-cols-2 @lg:grid-cols-3",
} as const;

interface FactGridProps {
  facts: readonly Fact[];
  /** How many cells sit in a row where there is room; fewer on a narrow container. */
  columns: 2 | 3;
}

/** Label-over-value cells on a grid, apart by space alone (web/DESIGN.md "Sections"). */
export function FactGrid({ facts, columns }: FactGridProps) {
  return (
    <div className="@container">
      <dl className={cn("grid gap-y-1 py-2", COLUMNS[columns])}>
        {facts.map((fact) => (
          <div key={fact.label} className="flex min-w-0 flex-col gap-0 px-5 py-1.5">
            <dt className="text-xs text-muted-foreground">{fact.label}</dt>
            <dd
              className={cn(
                "flex min-w-0 items-center gap-1.5 truncate text-sm",
                fact.isData === true && "text-xs/5 tabular-nums",
              )}
            >
              {fact.value}
            </dd>
          </div>
        ))}
      </dl>
    </div>
  );
}
