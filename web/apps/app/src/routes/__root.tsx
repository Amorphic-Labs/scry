import { getSessionMarkdownUrl } from "@scry/api/endpoints/sessions/sessions";
import type { QueryClient } from "@tanstack/react-query";
import { HotkeysProvider, useHotkey, useHotkeys } from "@tanstack/react-hotkeys";
import {
  ClientOnly,
  HeadContent,
  Outlet,
  Scripts,
  createRootRouteWithContext,
  retainSearchParams,
  useMatches,
  useNavigate,
  useParams,
  useRouter,
} from "@tanstack/react-router";
import { cn } from "cn";
import { Suspense, lazy, useEffect, useState } from "react";
import type { ReactNode } from "react";
import type { z } from "zod";
import { RoutePending } from "#/components/route-pending";
import { CommandPalette } from "#/components/shell/command-palette";
import type { PaletteAction } from "#/components/shell/command-palette";
import { ShortcutsSheet } from "#/components/shell/shortcuts-sheet";
import { SignInPage } from "#/components/sign-in-page";
import { Rail } from "#/components/shell/rail";
import { ServerStatus } from "#/components/shell/server-status";
import { SidebarSlotContext } from "#/components/shell/sidebar-facets";
import { HeaderSlotContext } from "#/components/shell/header-slots";
import { SkipLink, TopBar } from "#/components/shell/top-bar";
import { Toaster } from "#/components/ui/toast";
import { TooltipProvider } from "#/components/ui/tooltip";
import {
  THEME_SCRIPT,
  followOtherTabs,
  followSystemTheme,
  switchTheme,
  useAppearance,
} from "#/lib/appearance";
import { spendBasisSearchSchema } from "#/lib/billing";
import { useIsBelow, useIsPhone } from "#/lib/breakpoints";
import { DEV_NETWORK_SCRIPT } from "#/lib/dev-network";
import { downloadFile } from "#/lib/download-file";
import { openLiveFeed } from "#/lib/live-feed";
import { setRailCollapsed, useRailCollapsed } from "#/lib/rail-state";
import { rememberVisitedPages } from "#/lib/recent-pages";
import {
  PALETTE_HOTKEY,
  RAIL_HOTKEY,
  RAIL_HOTKEY_OPTIONS,
  SHORTCUTS_HOTKEY,
  destinations,
} from "#/lib/shortcuts";
import type { Destination, Shortcut } from "#/lib/shortcuts";
import { timeSearchSchema, usePageTimeUse } from "#/lib/time-range";
import { resetTimeCursor } from "#/lib/time-cursor";
import { useIsSignedOut } from "#/lib/sign-in";
import { features } from "#/shell";
import appCss from "#/styles.css?url";
import uiFont from "@fontsource-variable/ibm-plex-sans/files/ibm-plex-sans-latin-wght-normal.woff2?url";

// Development only: the build replaces MODE, so production bundles never import the devtools
// or the dev data menu.
const Devtools =
  import.meta.env.MODE === "development"
    ? lazy(() =>
        import("#/components/shell/devtools").then((module) => ({ default: module.Devtools })),
      )
    : null;

const rootSearchSchema = timeSearchSchema.extend(spendBasisSearchSchema.shape);

export const Route = createRootRouteWithContext<{ queryClient: QueryClient }>()({
  validateSearch: rootSearchSchema,
  // Every link and navigation carries the global time range, comparison, zone and cost basis to
  // the next page.
  search: {
    middlewares: [
      retainSearchParams<z.output<typeof rootSearchSchema>>(["range", "compare", "zone", "basis"]),
    ],
  },
  head: () => ({
    meta: [
      {
        charSet: "utf-8",
      },
      {
        name: "viewport",
        content: "width=device-width, initial-scale=1",
      },
      {
        title: "scry",
      },
    ],
    links: [
      { rel: "preload", href: uiFont, as: "font", type: "font/woff2", crossOrigin: "anonymous" },
      {
        rel: "stylesheet",
        href: appCss,
      },
      { rel: "icon", href: "/favicon.ico", sizes: "48x48" },
      { rel: "icon", type: "image/svg+xml", href: "/favicon.svg" },
      { rel: "apple-touch-icon", href: "/apple-touch-icon.png" },
    ],
    scripts: [
      { children: THEME_SCRIPT },
      ...(import.meta.env.MODE === "development" ? [{ children: DEV_NETWORK_SCRIPT }] : []),
    ],
  }),
  component: App,
  shellComponent: RootDocument,
});

function RootDocument({ children }: { children: ReactNode }) {
  const { hasSingleKeyShortcuts } = useAppearance();
  return (
    // The theme script sets <html>'s class before React hydrates it.
    <html lang="en" suppressHydrationWarning>
      <head>
        <HeadContent />
      </head>
      <body>
        {/* Settings → Appearance turns off every hotkey under it; a chord with Ctrl or ⌘ opts back in
            with its own `enabled`, so speech input's stray keys fire nothing (WCAG 2.1.4). */}
        <HotkeysProvider defaultOptions={{ hotkey: { enabled: hasSingleKeyShortcuts } }}>
          {children}
        </HotkeysProvider>

        <Scripts />
      </body>
    </html>
  );
}

/** The shell, or the sign-in page while the server refuses this browser. */
function App() {
  return useIsSignedOut() ? <SignInPage /> : <Shell />;
}

/** The top bar over every page, with the palette, the shortcuts sheet and their shortcuts. */
function Shell() {
  const navigate = useNavigate();
  const router = useRouter();
  const timeUse = usePageTimeUse();
  const isPhone = useIsPhone();
  const hasMoney = useMatches({
    select: (matches) => {
      const page = matches.at(-1)?.staticData;
      return page?.hasMoney === true && !(isPhone && page.hasPhoneBasisInPage);
    },
  });
  // The session whose page is open, which the palette can export.
  const sessionId = useParams({ strict: false, select: (params) => params.sessionId });
  const [overlay, setOverlay] = useState<"palette" | "shortcuts" | null>(null);
  const isRailCollapsed = useRailCollapsed();
  const isNarrow = useIsBelow("lg");
  // No hover outlives its page: a route change clears the shared cursor and every chart's tooltip.
  useEffect(() => router.subscribe("onBeforeNavigate", () => resetTimeCursor()), [router]);
  const [facetsTarget, setFacetsTarget] = useState<HTMLElement | null>(null);
  const [crumbsTarget, setCrumbsTarget] = useState<HTMLElement | null>(null);
  const [actionsTarget, setActionsTarget] = useState<HTMLElement | null>(null);
  const [facetsCount, setFacetsCount] = useState(0);
  const registerFacets = (change: 1 | -1) => {
    // Only the collapsed rail needs a trigger. The open rail hides its empty slot in CSS.
    if (isRailCollapsed) setFacetsCount((count) => count + change);
  };
  const toggleRail = () => setRailCollapsed(!isRailCollapsed);
  // Ctrl+B (Cmd+B on a Mac) folds or opens the sidebar, as the toggle's tooltip says.
  useHotkey(RAIL_HOTKEY, toggleRail, RAIL_HOTKEY_OPTIONS);
  useEffect(followSystemTheme, []);
  useEffect(followOtherTabs, []);
  useEffect(() => rememberVisitedPages(router), [router]);

  // A failed navigation renders in the route's error component.
  const goTo = (to: Destination["to"]) => void navigate({ to });
  const pages = destinations(features);
  const nav = features.flatMap((feature) => feature.nav ?? []);
  const settingsPages = features.flatMap((feature) => feature.settingsPages ?? []);
  const shortcuts: Shortcut[] = [
    {
      name: "Search or jump to",
      hotkey: PALETTE_HOTKEY,
      run: () => setOverlay((open) => (open === "palette" ? null : "palette")),
    },
    { name: "Keyboard shortcuts", hotkey: SHORTCUTS_HOTKEY, run: () => setOverlay("shortcuts") },
    ...pages.flatMap(({ label, to, hotkey }) =>
      hotkey === null ? [] : [{ name: `Go to ${label}`, hotkey, run: () => goTo(to) }],
    ),
  ];
  useHotkeys(
    shortcuts.map(({ name, hotkey, run }) => ({
      hotkey,
      callback: run,
      options: { meta: { name }, ...(hotkey === PALETTE_HOTKEY ? { enabled: true } : {}) },
    })),
  );
  const actions: PaletteAction[] = [
    ...(sessionId === undefined
      ? []
      : [
          {
            label: "Export this session as Markdown",
            run: () => downloadFile(getSessionMarkdownUrl(sessionId)),
          },
        ]),
    ...features.flatMap((feature) => feature.paletteActions ?? []),
    { label: "Switch theme", run: switchTheme },
    {
      label: "Show keyboard shortcuts",
      hotkey: SHORTCUTS_HOTKEY,
      run: () => setOverlay("shortcuts"),
    },
  ];

  return (
    <SidebarSlotContext value={{ target: facetsTarget, register: registerFacets }}>
      <HeaderSlotContext value={{ crumbs: crumbsTarget, actions: actionsTarget }}>
        <TooltipProvider>
          <Toaster>
            <SkipLink />
            {/* Only the visible rail polls badge counts. Below 1024px the Pages sheet mounts its own. */}
            <div
              className={cn(
                "lg:grid lg:min-h-dvh",
                isRailCollapsed ? "lg:grid-cols-shell-collapsed" : "lg:grid-cols-shell",
              )}
            >
              <aside className="hidden border-r border-border bg-rail lg:block">
                <div className="sticky top-0 h-dvh">
                  {!isNarrow && (
                    <Rail
                      nav={nav}
                      settingsPages={settingsPages}
                      isCollapsed={isRailCollapsed}
                      onToggle={toggleRail}
                      onFacetsTarget={setFacetsTarget}
                      hasFacets={facetsCount > 0}
                    />
                  )}
                </div>
              </aside>
              <div className="min-w-0">
                <TopBar
                  onCrumbs={setCrumbsTarget}
                  onActions={setActionsTarget}
                  nav={nav}
                  settingsPages={settingsPages}
                  timeUse={timeUse}
                  hasMoney={hasMoney}
                  onOpenPalette={() => setOverlay("palette")}
                />
                {/* The static page is made without EventSource, yet must hold the same elements. */}
                <ServerStatus openFeed={typeof EventSource === "undefined" ? null : openLiveFeed} />
                {/* The skip link lands here, on whichever page's <main> is inside. */}
                <div id="main" tabIndex={-1} className="scroll-mt-top-bar outline-none">
                  {/* A cached route can finish before React attaches to the static loading page.
                      Hydrate that page first, then let the route read the browser's chart theme. */}
                  <ClientOnly fallback={<RoutePending />}>
                    <Outlet />
                  </ClientOnly>
                </div>
              </div>
            </div>
            {overlay === "palette" && (
              <CommandPalette
                onClose={() => setOverlay(null)}
                destinations={pages}
                actions={actions}
                onNavigate={goTo}
              />
            )}
            <ShortcutsSheet
              open={overlay === "shortcuts"}
              onOpenChange={(open) => setOverlay(open ? "shortcuts" : null)}
              shortcuts={shortcuts}
            />
            {Devtools !== null && (
              <ClientOnly>
                <Suspense>
                  <Devtools />
                </Suspense>
              </ClientOnly>
            )}
          </Toaster>
        </TooltipProvider>
      </HeaderSlotContext>
    </SidebarSlotContext>
  );
}
