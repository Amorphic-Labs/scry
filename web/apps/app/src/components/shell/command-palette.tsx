import { SessionName } from "#/components/session-name";
import { givenName, parallelSessionNames, sessionName } from "#/lib/session-name";
import type { Hotkey } from "@tanstack/react-hotkeys";
import { getListSessionsQueryOptions } from "@scry/api/endpoints/sessions/sessions";
import { useQuery } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";
import { useState } from "react";
import type { ReactNode } from "react";
import { flushSync } from "react-dom";
import { Button } from "#/components/ui/button";
import { HarnessLogo } from "#/components/ui/harness-logo";
import { isHarness } from "#/lib/harness";
import { useTimeWindow, windowQueryOptions } from "#/lib/time-range";
import { LiveDot } from "#/components/live-dot";
import { HotkeyKeys } from "./hotkey-keys";
import { PAGE_ICONS } from "./page-icons";
import {
  Command,
  CommandDialog,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandShortcut,
  commandScore,
} from "#/components/ui/command";
import { recentPages } from "#/lib/recent-pages";
import type { Destination } from "#/lib/shortcuts";

/** A command the palette lists under Actions, with the hotkey that also runs it, if any. */
export interface PaletteAction {
  readonly label: string;
  readonly run: () => void;
  readonly hotkey?: Hotkey;
}

/** One 14px icon box at every item's start, so every label in the list starts at one x. */
function ItemIcon({ children }: { children?: ReactNode }) {
  return <span className="grid size-3.5 shrink-0 place-items-center">{children}</span>;
}

/** A page's icon in its box; a page without one keeps the empty box. */
function PageIcon({ to }: { to: Destination["to"] }) {
  const Icon = PAGE_ICONS[to];
  return (
    <ItemIcon>{Icon !== undefined && <Icon aria-hidden="true" className="size-3.5" />}</ItemIcon>
  );
}

// The palette shows the last few pages it lists, out of the recent paths the shell remembers.
const RECENT_SHOWN_COUNT = 3;
// The sessions the palette searches: the range's newest roots, running ones first.
const SESSION_COUNT = 200;
// The list shows at most eleven rows. Keep a second screen ready for arrow keys and scrolling.
const SESSION_BATCH = 22;

interface CommandPaletteProps {
  onClose: () => void;
  destinations: readonly Destination[];
  actions: readonly PaletteAction[];
  onNavigate: (to: Destination["to"]) => void;
}

/**
 * The ⌘K palette, open while it is rendered: the pages last visited and navigation on an
 * empty query, then navigation and actions matching what the reader types. Choosing an entry
 * closes the palette before it runs.
 */
export function CommandPalette({
  onClose,
  destinations,
  actions,
  onNavigate,
}: CommandPaletteProps) {
  const [query, setQuery] = useState("");
  const [limit, setLimit] = useState(SESSION_BATCH);
  const [recentPaths] = useState(recentPages);
  const recent = recentPaths
    .flatMap((path) => destinations.filter((page) => page.to === path))
    .slice(0, RECENT_SHOWN_COUNT);

  const choose = (run: () => void) => {
    onClose();
    run();
  };

  const goTo = (to: Destination["to"]) => choose(() => onNavigate(to));
  const navigate = useNavigate();
  const timeWindow = useTimeWindow();
  const [nowMs] = useState(() => Date.now());
  const sessions = useQuery(
    windowQueryOptions(timeWindow, nowMs, (span) =>
      getListSessionsQueryOptions({
        ...span,
        origin: "all",
        sort: "started",
        direction: "desc",
        running_first: true,
        limit: SESSION_COUNT,
      }),
    ),
  );
  // Rank the full search with cmdk's scorer before mounting rows. A single letter can match
  // every session. Ties keep the API's order, running first and then newest first.
  const items = sessions.data?.data.items ?? [];
  const parallel = parallelSessionNames(items);
  const matches = (query === "" ? items.slice(0, 5) : items)
    .map(({ session }) => {
      const name = parallel.get(session.id) ?? sessionName(session);
      const value = `${name} ${session.project ?? ""} ${session.id}`.trim();
      return { session, name, value, score: commandScore(value, query) };
    })
    .filter(({ score }) => score > 0)
    .toSorted((a, b) => b.score - a.score);
  const hasMore = matches.length > limit;

  return (
    <CommandDialog
      open
      onOpenChange={(isOpen) => {
        if (!isOpen) onClose();
      }}
      title="Command palette"
      description="Search pages and actions"
    >
      <Command
        label="Search"
        onKeyDown={(event) => {
          // cmdk handles a jump to the last option synchronously after this handler.
          if (hasMore && (event.key === "End" || (event.metaKey && event.key === "ArrowDown"))) {
            flushSync(() => setLimit(matches.length));
          }
        }}
      >
        <CommandInput
          placeholder="Search or jump to…"
          value={query}
          onValueChange={(value) => {
            setQuery(value);
            setLimit(SESSION_BATCH);
          }}
        />
        <CommandList
          onScroll={({ currentTarget: list }) => {
            if (hasMore && list.scrollHeight - list.scrollTop < list.clientHeight * 1.5) {
              setLimit((count) => count + SESSION_BATCH);
            }
          }}
        >
          <CommandEmpty>No pages or actions match “{query}”</CommandEmpty>
          {query === "" && recent.length > 0 && (
            <CommandGroup heading="Recent">
              {recent.map((destination) => (
                <CommandItem
                  key={destination.to}
                  // cmdk keys items by value, so a recent page needs one apart from its Navigation item.
                  value={`Recent ${destination.label}`}
                  onSelect={() => goTo(destination.to)}
                >
                  <PageIcon to={destination.to} />
                  {destination.label}
                </CommandItem>
              ))}
            </CommandGroup>
          )}
          <CommandGroup heading="Navigation">
            {/* In the sidebar's order: the pages, then Settings and the pages under it. */}
            {destinations
              .toSorted(
                (a, b) =>
                  Number(a.to.startsWith("/settings")) - Number(b.to.startsWith("/settings")),
              )
              .map((destination) => (
                <CommandItem
                  key={destination.to}
                  value={destination.label}
                  onSelect={() => goTo(destination.to)}
                >
                  <PageIcon to={destination.to} />
                  {destination.label}
                  {destination.hotkey !== null && (
                    <CommandShortcut>
                      <HotkeyKeys hotkey={destination.hotkey} />
                    </CommandShortcut>
                  )}
                </CommandItem>
              ))}
          </CommandGroup>
          {matches.length > 0 && (
            <CommandGroup heading={query === "" ? "Running and recent sessions" : "Sessions"}>
              {matches.slice(0, limit).map(({ session, name, value }) => (
                <CommandItem
                  key={session.id}
                  value={value}
                  // A failed navigation renders in the route's error component.
                  onSelect={() =>
                    choose(
                      () =>
                        void navigate({
                          to: "/sessions/$sessionId",
                          params: { sessionId: session.id },
                        }),
                    )
                  }
                >
                  <ItemIcon>
                    {session.is_running ? (
                      <LiveDot />
                    ) : (
                      isHarness(session.harness) && <HarnessLogo harness={session.harness} />
                    )}
                  </ItemIcon>
                  <span className="min-w-0 truncate">
                    <SessionName isPrompt={session.first_prompt !== null}>{name}</SessionName>
                  </span>
                  {givenName(session) !== null && session.project !== null && (
                    <span className="ml-auto max-w-1/3 shrink-0 truncate text-xs text-muted-foreground">
                      {session.project.split("/").at(-1)}
                    </span>
                  )}
                </CommandItem>
              ))}
            </CommandGroup>
          )}
          {query !== "" && (
            <CommandGroup heading="Actions">
              {actions.map((action) => (
                <CommandItem
                  key={action.label}
                  value={action.label}
                  onSelect={() => choose(action.run)}
                >
                  <ItemIcon />
                  {action.label}
                  {action.hotkey !== undefined && (
                    <CommandShortcut>
                      <HotkeyKeys hotkey={action.hotkey} />
                    </CommandShortcut>
                  )}
                </CommandItem>
              ))}
            </CommandGroup>
          )}
        </CommandList>
        {sessions.isError && (
          <div role="alert" className="flex items-center justify-between gap-2 px-3 py-2 text-xs">
            {sessions.data === undefined ? "Couldn’t load sessions" : "Couldn’t refresh sessions"}
            <Button
              size="sm"
              disabled={sessions.isFetching}
              onClick={() => {
                // A failed retry leaves the message and query in place.
                void sessions.refetch();
              }}
            >
              Retry
            </Button>
          </div>
        )}
      </Command>
    </CommandDialog>
  );
}
