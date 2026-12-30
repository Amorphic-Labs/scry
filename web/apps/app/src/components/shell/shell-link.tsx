import { Link, useHydrated } from "@tanstack/react-router";
import type { ComponentProps } from "react";
import type { Feature } from "#/lib/slots";

interface ShellLinkProps extends Pick<
  ComponentProps<"a">,
  "aria-label" | "children" | "className" | "onClick"
> {
  to: NonNullable<Feature["nav"]>[number]["to"];
  isCurrent?: boolean;
  preload?: "intent" | false;
}

/**
 * The same static shell serves every URL. Keep its links usable but unselected until the router
 * knows which page to mark current, or direct links keep Home highlighted after hydration.
 */
export function ShellLink({ to, isCurrent = false, preload, children, ...props }: ShellLinkProps) {
  if (!useHydrated()) {
    return (
      <a href={to} {...props}>
        {children}
      </a>
    );
  }
  // The rail decides which row owns a detail page. A prefix match would also light Settings.
  return (
    <Link
      from="/"
      to={to}
      preload={preload ?? "intent"}
      activeOptions={{ exact: true }}
      aria-current={isCurrent ? "page" : undefined}
      {...props}
    >
      {children}
    </Link>
  );
}
