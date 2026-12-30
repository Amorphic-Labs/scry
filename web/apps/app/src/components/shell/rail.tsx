import { ClientOnly, useLocation } from "@tanstack/react-router";
import { cn } from "cn";
import { Button } from "#/components/ui/button";
import { Suspense, lazy } from "react";
import type { ComponentType } from "react";
import ListFilterIcon from "lucide-react/icons/list-filter";
import PanelLeftCloseIcon from "lucide-react/icons/panel-left-close";
import PanelLeftOpenIcon from "lucide-react/icons/panel-left-open";
import WaypointsIcon from "lucide-react/icons/waypoints";
import { Popover, PopoverContent, PopoverTrigger } from "#/components/ui/popover";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import type { Feature } from "#/lib/slots";
import { PAGE_ICONS } from "./page-icons";
import { ScryLogo } from "./scry-logo";
import { ShellLink } from "./shell-link";

// Development only, as in __root.tsx: production bundles never import the dev data menu.
const DevDataMenu =
  import.meta.env.MODE === "development"
    ? lazy(() =>
        import("#/components/shell/dev-data-menu").then((module) => ({
          default: module.DevDataMenu,
        })),
      )
    : null;

const FOCUS = "focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring";

// One row: 28px, the icon muted in a 14px slot, the current page on the selected ground with its
// icon in the accent.
const ROW =
  "group/row relative flex h-7 min-w-0 items-center gap-2 rounded-sm text-sm text-fg-1 max-lg:h-10 active:bg-active hover:bg-rail-hover hover:text-foreground aria-[current=page]:bg-rail-active aria-[current=page]:text-foreground";
const ICON = "size-3.5 shrink-0 text-muted-foreground group-aria-[current=page]/row:text-cursor";

interface RailItem {
  readonly label: string;
  readonly icon: ComponentType<{ className?: string }>;
  readonly to: NonNullable<Feature["nav"]>[number]["to"];
  readonly count?: ComponentType | undefined;
  readonly isCurrent: boolean;
}

interface RailProps {
  nav: NonNullable<Feature["nav"]>;
  settingsPages: NonNullable<Feature["settingsPages"]>;
  /** Icons only, each label in a tooltip. */
  isCollapsed: boolean;
  /** Absent where the rail can't fold, as in the phone's sheet. */
  onToggle?: () => void;
  /** Called after a link is followed, so the phone's sheet can close. */
  onNavigate?: () => void;
  /** Receives the element the page's filters render into (`SidebarFacets`). */
  onFacetsTarget?: (element: HTMLElement | null) => void;
  /** Whether the current page has filters, so the folded rail offers its Filters flyout. */
  hasFacets?: boolean;
}

function isUnder(to: string, pathname: string): boolean {
  return pathname === to || pathname.startsWith(`${to}/`);
}

/**
 * The sidebar on the left of every page (web/DESIGN.md "Shell"): the logo, the pages, and System
 * health and Settings pinned at the foot. It folds to its icons.
 */
export function Rail({
  nav,
  settingsPages,
  isCollapsed,
  onToggle,
  onNavigate,
  onFacetsTarget,
  hasFacets = false,
}: RailProps) {
  const pathname = useLocation({ select: (location) => location.pathname });
  const pages: RailItem[] = [
    { label: "Home", icon: PAGE_ICONS["/"] ?? WaypointsIcon, to: "/", isCurrent: pathname === "/" },
    ...nav.map((item) => ({
      label: item.label,
      icon: PAGE_ICONS[item.to] ?? WaypointsIcon,
      to: item.to,
      count: item.count,
      isCurrent: isUnder(item.to, pathname),
    })),
  ];
  const system: RailItem[] = [
    ...settingsPages.map((page) => ({
      label: page.label,
      icon: page.icon,
      to: page.to,
      count: page.alert,
      isCurrent: isUnder(page.to, pathname),
    })),
    {
      label: "Settings",
      icon: PAGE_ICONS["/settings"] ?? WaypointsIcon,
      to: "/settings",
      isCurrent: pathname === "/settings",
    },
  ];
  const ToggleIcon = isCollapsed ? PanelLeftOpenIcon : PanelLeftCloseIcon;
  return (
    <div className="flex h-full min-h-0 flex-col overflow-y-auto overscroll-contain bg-rail text-fg-1">
      <div
        className={cn(
          // The logo is a section whose bottom rule meets the top bar's.
          "flex h-top-bar shrink-0 items-center shadow-seam-bottom",
          isCollapsed ? "justify-center" : "px-5",
        )}
      >
        {!isCollapsed && (
          <ShellLink
            to="/"
            // The menu gives this logo focus on open, before the reader has chosen a page.
            preload={false}
            aria-label="scry, home"
            onClick={onNavigate}
            className={cn("flex items-center rounded-sm text-foreground", FOCUS)}
          >
            <ScryLogo className="h-4" />
          </ShellLink>
        )}
        {/* At the logo row's top right, its glyph on the rail's 20px edge; folded, the rail's top
            slot, so the toggle never moves the rows under it. */}
        {onToggle !== undefined && (
          <RailTip label={isCollapsed ? "Expand sidebar (Ctrl+B)" : "Collapse sidebar (Ctrl+B)"}>
            <Button
              variant="ghost"
              size="icon"
              aria-expanded={!isCollapsed}
              aria-label={isCollapsed ? "Expand sidebar" : "Collapse sidebar"}
              onClick={onToggle}
              className={isCollapsed ? undefined : "-mr-1.5 ml-auto"}
            >
              <ToggleIcon aria-hidden="true" />
            </Button>
          </RailTip>
        )}
      </div>
      <nav aria-label="Pages" className="flex shrink-0 flex-col gap-0.5 p-3">
        {pages.map((item) => (
          <RailLink key={item.to} item={item} isCollapsed={isCollapsed} onNavigate={onNavigate} />
        ))}
      </nav>
      {onFacetsTarget !== undefined &&
        (isCollapsed ? (
          hasFacets && <FacetsFlyout onFacetsTarget={onFacetsTarget} />
        ) : (
          // The page's filters land here (`SidebarFacets`); a page without any hides it, and its line.
          <div
            ref={onFacetsTarget}
            // The fade at the foot says more filters scroll under the pinned settings.
            className="min-h-0 flex-1 overflow-y-auto overscroll-contain scroll-fade-bottom py-3 shadow-seam-top empty:hidden"
          />
        ))}
      <nav
        aria-label="System"
        className="mt-auto flex shrink-0 flex-col gap-0.5 p-3 shadow-seam-top"
      >
        {system.map((item) => (
          <RailLink key={item.to} item={item} isCollapsed={isCollapsed} onNavigate={onNavigate} />
        ))}
        {DevDataMenu !== null && !isCollapsed && (
          // Reserve the menu's row so loading its chunk never moves the Settings link.
          <div className="flex min-h-8">
            <ClientOnly>
              <Suspense>
                <DevDataMenu />
              </Suspense>
            </ClientOnly>
          </div>
        )}
      </nav>
    </div>
  );
}

/**
 * The folded rail's Filters button: the page's filters open beside the rail in a flyout, so they
 * stay one click away without unfolding it.
 */
function FacetsFlyout({
  onFacetsTarget,
}: {
  onFacetsTarget: (element: HTMLElement | null) => void;
}) {
  return (
    <div className="flex flex-col px-3 pt-3">
      <Popover>
        <RailTip label="Filters">
          <PopoverTrigger
            aria-label="Filters"
            variant="rail"
            className="group/row relative flex h-7 min-w-0 items-center justify-center"
          >
            <ListFilterIcon aria-hidden="true" className={ICON} />
          </PopoverTrigger>
        </RailTip>
        <PopoverContent side="right" align="start" sideOffset={8} variant="list" className="w-64">
          <div ref={onFacetsTarget} />
        </PopoverContent>
      </Popover>
    </div>
  );
}

function RailTip({ label, children }: { label: string | undefined; children: React.ReactElement }) {
  if (label === undefined) return children;
  // A tip names a control; it sits right of the rail, clear of the rows it would cover.
  return (
    <Tooltip>
      <TooltipTrigger render={children} />
      <TooltipContent side="right">{label}</TooltipContent>
    </Tooltip>
  );
}

function RailLink({
  item,
  isCollapsed,
  onNavigate,
}: {
  item: RailItem;
  isCollapsed: boolean;
  onNavigate: (() => void) | undefined;
}) {
  const { icon: Icon, count: Count } = item;
  return (
    <RailTip label={isCollapsed ? item.label : undefined}>
      <ShellLink
        to={item.to}
        isCurrent={item.isCurrent}
        aria-label={isCollapsed ? item.label : undefined}
        onClick={onNavigate}
        className={cn(ROW, isCollapsed ? "justify-center" : "px-2", FOCUS)}
      >
        <Icon className={ICON} />
        {!isCollapsed && <span className="truncate">{item.label}</span>}
        {Count !== undefined && (
          <span
            className={cn("flex", isCollapsed ? "absolute -top-1 -right-1 scale-80" : "ml-auto")}
          >
            <ClientOnly>
              <Count />
            </ClientOnly>
          </span>
        )}
      </ShellLink>
    </RailTip>
  );
}
