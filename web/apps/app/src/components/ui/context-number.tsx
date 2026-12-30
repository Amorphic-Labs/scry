import type { ReactNode } from "react";

interface ContextNumberProps {
  children: ReactNode;
}

/**
 * A number in a page's context line, primary text against the muted words around it:
 * `<ContextNumber>{formatMoney(spend)}</ContextNumber> in the last hour`.
 */
export function ContextNumber({ children }: ContextNumberProps) {
  return (
    <span className="text-xs text-foreground tabular-nums group-data-stale/context:text-muted-foreground">
      {children}
    </span>
  );
}
