import { createContext, use } from "react";
import type { ReactNode } from "react";
import { createPortal } from "react-dom";

interface HeaderSlots {
  /**
   * After the page's name, taking the rest of the bar's width and shrinking first: its place below
   * it, such as a session's id, or a reading that may truncate, such as Latency's last hour.
   */
  readonly crumbs: HTMLElement | null;
  /** At the bar's right, before the time button: page-level controls and the primary action. */
  readonly actions: HTMLElement | null;
}

/**
 * The header bar's slots. Null outside the shell (a page rendered alone, as in a test), where the
 * slots render in place.
 */
export const HeaderSlotContext = createContext<HeaderSlots | null>(null);

interface HeaderCrumbsProps {
  children: ReactNode;
}

/**
 * The page's breadcrumb after its name in the header bar (web/DESIGN.md "Shell"), or a reading
 * that gives way first when the bar is full: every page is the header bar, then its grid of
 * sections, with no row of controls floating between them (Latency's below lg aside).
 */
export function HeaderCrumbs({ children }: HeaderCrumbsProps) {
  const slots = use(HeaderSlotContext);
  if (slots === null) return children;
  return slots.crumbs === null ? null : createPortal(children, slots.crumbs);
}

interface HeaderActionsProps {
  children: ReactNode;
}

/** The page's controls and primary action in the header bar, such as Monitors' New monitor. */
export function HeaderActions({ children }: HeaderActionsProps) {
  const slots = use(HeaderSlotContext);
  if (slots === null) return children;
  return slots.actions === null ? null : createPortal(children, slots.actions);
}
