import { useState } from "react";
import type { ReactNode } from "react";

/** A disclosure's `<summary>`: given as it is, or drawn from the open state. */
type DisclosureSummary =
  | { summary: ReactNode; renderSummary?: never }
  /** For a tree row whose chevron turns with the open state. */
  | { summary?: never; renderSummary: (state: { isOpen: boolean }) => ReactNode };

// The summary's two forms are a union, which an interface can't extend.
type DisclosureProps = DisclosureSummary & {
  id?: string | undefined;
  className: string;
  children: ReactNode;
};

/**
 * A `<details>` whose body mounts only while it is open, so a long transcript keeps each folded
 * call's arguments and result out of the page until the reader opens it.
 */
export function Disclosure({ id, className, summary, renderSummary, children }: DisclosureProps) {
  const [isOpen, setIsOpen] = useState(false);
  return (
    <details
      id={id}
      open={isOpen}
      className={className}
      onToggle={(event) => {
        setIsOpen(event.currentTarget.open);
      }}
    >
      {renderSummary === undefined ? summary : renderSummary({ isOpen })}
      {isOpen && children}
    </details>
  );
}
