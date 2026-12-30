import { Link, useLocation } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { HotkeyKeys } from "#/components/shell/hotkey-keys";
import { Button } from "#/components/ui/button";
import { Panel } from "#/components/ui/panel";
import { PALETTE_HOTKEY } from "#/lib/shortcuts";

interface PageStateProps {
  title: string;
  /** What happened and what to do, in a sentence or two. */
  children: ReactNode;
  /** The way on, such as a button home. */
  actions: ReactNode;
}

/**
 * A whole-page state as a card of any page: its title over the address, what happened, then the
 * way on. The shared panel draws the card, so matte panels drop it.
 */
function PageState({ title, children, actions }: PageStateProps) {
  const pathname = useLocation({ select: (location) => location.pathname });
  return (
    <main className="flex flex-1 flex-col section-gap page-grid">
      <h1 className="sr-only">{title}</h1>
      {/* The card runs the page's width, so its title rule meets the shell; its words keep a measure. */}
      {/* The way on sits in the title row, as every section's controls do (web/DESIGN.md "Sections"). */}
      <Panel
        title={title}
        sub={pathname}
        body="padded"
        state={{ status: "success" }}
        actions={<div className="flex items-center gap-2">{actions}</div>}
      >
        <div className="max-w-2xl text-sm text-pretty text-fg-1">{children}</div>
      </Panel>
    </main>
  );
}

/** The router's page for a path no route matches, with a link home and the search's keys. */
export function RouteNotFound() {
  return (
    <PageState
      title="Page not found"
      actions={
        <>
          <Button variant="default" size="sm" nativeButton={false} render={<Link to="/" />}>
            Go to Home
          </Button>
          <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
            or search every page with <HotkeyKeys hotkey={PALETTE_HOTKEY} />
          </span>
        </>
      }
    >
      No page lives at this address.
    </PageState>
  );
}
