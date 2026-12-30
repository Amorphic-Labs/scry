import type { ReactNode } from "react";

interface FacetsNoteProps {
  children: ReactNode;
}

/** A quiet line at the facet rail's 20px edge, such as "Counts didn't load". */
export function FacetsNote({ children }: FacetsNoteProps) {
  return (
    <p className="flex h-7 items-center gap-3 pr-3 pl-5 text-xs text-muted-foreground">
      {children}
    </p>
  );
}
