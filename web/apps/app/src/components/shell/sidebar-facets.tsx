import { createContext, use, useEffect } from "react";
import type { ReactNode } from "react";
import { createPortal } from "react-dom";

interface SidebarSlot {
  /** Where the current page's filters render: the sidebar's middle, or its flyout when folded. */
  readonly target: HTMLElement | null;
  /** Called with +1 when a page mounts filters into the slot and -1 when it unmounts them. */
  readonly register: (change: 1 | -1) => void;
}

/**
 * The sidebar's filter slot. Outside the shell (a page rendered alone, as in a test) the default
 * has no target, so filters render nowhere and the page still works.
 */
export const SidebarSlotContext = createContext<SidebarSlot>({
  target: null,
  register: () => {},
});

interface SidebarFacetsProps {
  children: ReactNode;
}

/**
 * The current page's filters, drawn in the sidebar under the page links (web/DESIGN.md "Shell");
 * the page keeps their state, so they work wherever they render.
 */
export function SidebarFacets({ children }: SidebarFacetsProps) {
  const { target, register } = use(SidebarSlotContext);
  useEffect(() => {
    register(1);
    return () => register(-1);
  }, [register]);
  return target === null ? null : createPortal(children, target);
}
