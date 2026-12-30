import { cn } from "cn";
import type { ReactNode } from "react";

interface SectionProps {
  /** The section's heading, such as "Output". */
  title: string;
  /** A muted note after the title, such as "42 lines". */
  aside?: string;
  /** Controls at the header's right end, such as a copy button. */
  actions?: ReactNode;
  /** `padded` starts text 20px in; `flush` lets rows, tables and code blocks run edge to edge. */
  body: "padded" | "flush";
  /** `inset` starts the header 20px in, as in a side sheet; `edge` aligns it with a flat region's rule. */
  edge?: "inset" | "edge";
  children: ReactNode;
}

/** One part of a panel or side sheet: a 32px header, then its body, above a hairline. */
export function Section({ title, aside, actions, body, edge = "inset", children }: SectionProps) {
  return (
    <section className="border-t border-line">
      <header
        className={cn(
          "flex h-8 items-center gap-2 text-xs font-medium text-fg-1",
          edge === "inset" && "px-5",
        )}
      >
        <h3>{title}</h3>
        {aside !== undefined && <span className="font-normal text-muted-foreground">{aside}</span>}
        {/* The last ghost button's label, not its hover box, lines up with the 20px edge. */}
        {actions !== undefined && (
          <div className="-mr-2 ml-auto flex items-center gap-0.5">{actions}</div>
        )}
      </header>
      <div className={cn(body === "padded" && "px-5 pb-4")}>{children}</div>
    </section>
  );
}
