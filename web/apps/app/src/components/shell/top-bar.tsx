import { useQuery } from "@tanstack/react-query";
import {
  ClientOnly,
  Link,
  rootRouteId,
  trimPathRight,
  useHydrated,
  useRouterState,
} from "@tanstack/react-router";
import ArrowLeftIcon from "lucide-react/icons/arrow-left";
import BellIcon from "lucide-react/icons/bell";
import MenuIcon from "lucide-react/icons/menu";
import SearchIcon from "lucide-react/icons/search";
import { useEffect, useId, useRef, useState } from "react";
import { FiringAlertsPanel } from "#/components/firing-alerts-panel";
import { isActionableItem } from "#/lib/inbox";
import { defaultWindowInboxOptions, INBOX_POLL_MS } from "#/lib/inbox-queries";
import { useIsBelow } from "#/lib/breakpoints";
import { HotkeyKeys } from "./hotkey-keys";
import { Rail } from "./rail";
import { ShellLink } from "./shell-link";
import { ScryLogo } from "./scry-logo";
import { BasisPicker } from "./basis-picker";
import { TimeControls } from "./time-controls";
import { Button } from "#/components/ui/button";
import { Popover, PopoverContent, PopoverTrigger } from "#/components/ui/popover";
import { Sheet, SheetContent, SheetHeader, SheetTitle } from "#/components/ui/sheet";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { PALETTE_HOTKEY, ariaKeyShortcuts } from "#/lib/shortcuts";
import type { Feature } from "#/lib/slots";
import type { TimeUse } from "#/lib/time-range";

interface TopBarProps {
  /** Every feature's nav items, in the order the shell lists the features. */
  nav: NonNullable<Feature["nav"]>;
  /** Every feature's pages under Settings, shown in the Pages sheet. */
  settingsPages: NonNullable<Feature["settingsPages"]>;
  /** The time controls the current page reads, from its route's `staticData`; "none" hides them. */
  timeUse: TimeUse;
  /** Whether the current page shows money, from its route's `staticData`, so the bar offers its basis. */
  hasMoney: boolean;
  /** Receive the elements a page's `HeaderCrumbs` and `HeaderActions` render into. */
  onCrumbs?: (element: HTMLElement | null) => void;
  onActions?: (element: HTMLElement | null) => void;
  onOpenPalette: () => void;
}

// Links take the 2px accent ring every control takes.
const FOCUS_RING =
  "focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring";

/** Whether `pathname` is one of the pages under `to`. */
function isUnder(to: string, pathname: string): boolean {
  return pathname === to || pathname.startsWith(`${to}/`);
}

/** The page's place in the app, as the breadcrumb's root: its nav or settings page's label. */
function PageName({ nav, settingsPages }: Pick<TopBarProps, "nav" | "settingsPages">) {
  // Keep the old name with its controls while the next route's module loads.
  const pathname = useRouterState({
    select: (state) => {
      const page = state.matches.at(-1);
      return page === undefined || page.routeId === rootRouteId
        ? state.location.pathname
        : trimPathRight(page.pathname);
    },
  });
  const active = [...nav, ...settingsPages].find((item) => isUnder(item.to, pathname));
  const name = active?.label ?? unlistedPageName(pathname);
  // Below its list (a session, a monitor, a tool), the name links back to the list.
  if (active !== undefined && pathname !== active.to) {
    return (
      <Link
        to={active.to}
        className={`flex min-w-0 items-center rounded-sm text-sm font-medium text-muted-foreground hover:text-foreground max-[360px]:size-6 max-[360px]:justify-center ${FOCUS_RING}`}
      >
        <ArrowLeftIcon aria-hidden="true" className="size-4 min-[360px]:hidden" />
        <span className="truncate max-[360px]:sr-only">{name}</span>
      </Link>
    );
  }
  return <span className="truncate text-sm font-medium text-foreground">{name}</span>;
}

/** The name of a page no nav or settings page lists. */
function unlistedPageName(pathname: string): string {
  if (isUnder("/settings", pathname)) return "Settings";
  return pathname === "/" ? "Home" : "Not found";
}

/** The first stop for Tab, ahead of the rail, past the shell's controls to the page (`#main`). */
export function SkipLink() {
  return (
    <a
      href="#main"
      // Above the viewport until focused.
      className={`fixed -top-12 left-3 z-50 flex h-7 items-center rounded-md border border-input bg-card px-2.5 text-xs font-medium focus:top-2 ${FOCUS_RING}`}
    >
      Skip to content
    </a>
  );
}

/** A pending page change, including Back and keyboard jumps. Filters keep the same page. */
function NavigationProgress() {
  const isOpening = useRouterState({
    select: (state) =>
      state.status === "pending" &&
      state.resolvedLocation !== undefined &&
      state.location.pathname !== state.resolvedLocation.pathname,
  });
  return isOpening ? <OpeningPage /> : null;
}

/** Give a quick navigation time to settle before showing or announcing it. */
function OpeningPage() {
  const [isShown, setIsShown] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setIsShown(true), 120);
    return () => clearTimeout(timer);
  }, []);
  if (!isShown) return null;
  return (
    <output className="pointer-events-none absolute inset-x-0 -bottom-px h-0.5 overflow-hidden">
      <span className="sr-only">Opening page…</span>
      <span className="block h-full navigation-progress bg-primary" />
    </output>
  );
}

/**
 * The 44px bar over the page, right of the rail: the page's name on the left; the time button,
 * the ⌘K search trigger and notifications on the right. Below 1024px the rail folds into a sheet
 * behind the menu button, and below 1360px search shows only its icon.
 */
export function TopBar({
  nav,
  settingsPages,
  timeUse,
  hasMoney,
  onOpenPalette,
  onCrumbs,
  onActions,
}: TopBarProps) {
  const [isNavOpen, setIsNavOpen] = useState(false);
  // The static shell paints these buttons before it can handle a press.
  const isReady = useHydrated();
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  const isNarrow = useIsBelow("lg");
  const alertId = useId();
  const notifications = useRef<HTMLDivElement>(null);
  const pagesAlertId = useId();
  // Home preloads the inbox. Elsewhere keep it out of the phone's initial reads and
  // start at the first poll, even if the reader changes pages before then.
  const [canPollInbox, setCanPollInbox] = useState(false);
  useEffect(() => {
    if (!isNarrow || canPollInbox) return undefined;
    const timer = setTimeout(() => setCanPollInbox(true), INBOX_POLL_MS);
    return () => clearTimeout(timer);
  }, [isNarrow, canPollInbox]);

  return (
    // 14px at the right, so the borderless bell ends on the sections' 20px edge.
    <header className="sticky top-0 z-30 flex h-top-bar items-center gap-2 border-b border-border bg-background pr-3.5 pl-3 max-sm:gap-1.5 max-sm:px-2 lg:pl-5">
      <NavigationProgress />
      <Sheet open={isNavOpen} onOpenChange={setIsNavOpen}>
        <Button
          variant="ghost"
          size="icon"
          aria-label="Pages"
          aria-describedby={isReady && isNarrow ? pagesAlertId : undefined}
          disabled={!isReady}
          className="relative lg:hidden"
          onClick={() => setIsNavOpen(true)}
        >
          <MenuIcon />
          {isReady && isNarrow && (
            <span id={pagesAlertId} className="absolute top-1 right-1 flex">
              {settingsPages.map(({ to, alert: Alert }) => Alert && <Alert key={to} />)}
            </span>
          )}
        </Button>
        <SheetContent side="left" className="w-72">
          <SheetHeader className="sr-only">
            <SheetTitle>Pages</SheetTitle>
          </SheetHeader>
          <Rail
            isCollapsed={false}
            nav={nav}
            settingsPages={settingsPages}
            onNavigate={() => setIsNavOpen(false)}
          />
        </SheetContent>
      </Sheet>

      <ShellLink
        to="/"
        aria-label="scry, home"
        className="mr-2 hidden items-center rounded-xs text-foreground focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring sm:flex lg:hidden"
      >
        <ScryLogo className="h-3.5" />
      </ShellLink>

      {/* The spare space pins Search and Notifications to the right before the page name mounts. */}
      <div className="mr-auto flex min-w-0 items-center gap-2 sm:shrink-0">
        <ClientOnly>
          <PageName nav={nav} settingsPages={settingsPages} />
        </ClientOnly>
      </div>
      {/* The page's breadcrumb or a reading that truncates first, then its controls and primary
          action (`HeaderCrumbs`, `HeaderActions`): the header bar is every page's one row above its
          sections. */}
      <div ref={onCrumbs} className="flex min-w-0 flex-1 items-center gap-2 text-sm empty:hidden" />
      <div ref={onActions} className="flex shrink-0 items-center gap-2 empty:hidden" />

      {hasMoney && (
        <ClientOnly>
          <BasisPicker />
        </ClientOnly>
      )}
      {/* After the crumbs give way, a long date range can shorten without taking the page
          name with it. A phone's short form ("7d") keeps its width. */}
      <div className="flex empty:hidden sm:min-w-0">
        <ClientOnly>
          <TimeControls use={timeUse} />
        </ClientOnly>
      </div>

      <Tooltip>
        <TooltipTrigger
          render={
            // oxlint-disable-next-line jsx-a11y/control-has-associated-label -- the trigger's text below names it
            <Button
              disabled={!isReady}
              aria-keyshortcuts={ariaKeyShortcuts(PALETTE_HOTKEY)}
              size="search"
              className="sm:ml-2"
            />
          }
          onClick={onOpenPalette}
        >
          <SearchIcon />
          {/* The icon-only form keeps it for screen readers, as the button's name. */}
          <span className="text-fg-1 max-[1360px]:sr-only">
            Search or jump to<span className="max-[1360px]:hidden">…</span>
          </span>
          {/* Rendered after hydration: the build can't know the reader's platform (⌘ or Ctrl). */}
          <ClientOnly>
            <span className="ml-auto hidden min-[1360px]:inline-flex">
              <HotkeyKeys hotkey={PALETTE_HOTKEY} />
            </span>
          </ClientOnly>
        </TooltipTrigger>
        {/* Only where the trigger is an icon; from 1360px it shows its label and shortcut. */}
        <TooltipContent className="min-[1360px]:hidden">Search or jump to</TooltipContent>
      </Tooltip>

      <Popover key={pathname}>
        <Tooltip>
          <TooltipTrigger
            render={
              <PopoverTrigger
                render={
                  <Button
                    variant="ghost"
                    size="icon"
                    aria-label="Notifications"
                    disabled={!isReady}
                    className="relative"
                    aria-describedby={alertId}
                  />
                }
              />
            }
          >
            <BellIcon />
            <span id={alertId} className="absolute top-1 right-1 flex">
              {isReady && <AlertDot isEnabled={isNarrow && (pathname === "/" || canPollInbox)} />}
            </span>
          </TooltipTrigger>
          <TooltipContent>Notifications</TooltipContent>
        </Tooltip>
        {/* Focusing the first control would open the coverage tip over the list. */}
        <PopoverContent
          ref={notifications}
          initialFocus={notifications}
          tabIndex={0}
          variant="flush"
          align="end"
          positionMethod="fixed"
          className="w-120"
        >
          <FiringAlertsPanel title="Needs action" rowLimit={6} notifications={notifications} />
        </PopoverContent>
      </Popover>
    </header>
  );
}

/** The desktop rail polls the same inbox, so only the narrow layout needs its own poll. */
function AlertDot({ isEnabled }: { isEnabled: boolean }) {
  const inbox = useQuery({
    ...defaultWindowInboxOptions(),
    enabled: isEnabled,
    refetchInterval: INBOX_POLL_MS,
  });
  const count = inbox.data?.data.items.filter(isActionableItem).length ?? 0;
  if (count === 0) return null;
  return (
    <span className="size-1.5 rounded-full bg-critical ring-1 ring-background">
      <span className="sr-only">
        {count} {count === 1 ? "item needs action" : "items need action"}
      </span>
    </span>
  );
}
