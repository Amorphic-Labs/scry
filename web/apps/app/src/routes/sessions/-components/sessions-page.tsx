import { StepStatus } from "@scry/api/model";
import type { SessionFacetsOutput, SessionListItemOutput } from "@scry/api/model";
import { keepPreviousData, useQuery } from "@tanstack/react-query";
import { Link, getRouteApi } from "@tanstack/react-router";
import { cn } from "cn";
import ChevronLeftIcon from "lucide-react/icons/chevron-left";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import DownloadIcon from "lucide-react/icons/download";
import ListFilterIcon from "lucide-react/icons/list-filter";
import SearchIcon from "lucide-react/icons/search";
import XIcon from "lucide-react/icons/x";
import { useHotkey } from "@tanstack/react-hotkeys";
import type { Hotkey } from "@tanstack/react-hotkeys";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { FormEvent, ReactNode } from "react";
import { AppliedFilter } from "#/components/ui/applied-filter";
import {
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuSub,
  DropdownMenuSubTrigger,
  DropdownMenuSubContent,
  DropdownMenuCheckboxItem,
} from "#/components/ui/dropdown-menu";
import { countOf, formatValue } from "#/components/charts/format";
import { Button } from "#/components/ui/button";
import { HistoryImportNotice } from "#/components/history-import-notice";
import { WarningTip } from "#/components/ui/info-tip";
import { TipButton } from "#/components/ui/tip-button";
import { FacetRail } from "#/components/ui/facet-rail";
import { FacetsNote } from "#/components/ui/facets-note";
import { SidebarFacets } from "#/components/shell/sidebar-facets";
import { NO_PROJECT_LABEL, projectName } from "#/lib/project-name";
import { modelName } from "#/lib/model-name";
import { subagentTypeName } from "#/lib/subagent-type";
import type { FacetGroup, FacetTone } from "#/components/ui/facet-rail";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from "#/components/ui/input-group";
import { Kbd } from "#/components/ui/kbd";
import { Skeleton } from "#/components/ui/skeleton";
import { Panel, PanelBody } from "#/components/ui/panel";
import { useBoxWidth } from "#/lib/box-width";
import { useIsPhone } from "#/lib/breakpoints";
import { downloadFile } from "#/lib/download-file";
import { ResetSlot, ResetSlotProvider } from "#/components/ui/reset-view";
import { HARNESS_NAMES, isHarness } from "#/lib/harness";
import { inRangePhrase, useTimeWindow } from "#/lib/time-range";
import { browserTimeZone } from "#/lib/time-zone";
import type { TimeWindow } from "#/lib/time-range";
import { failedPanel, failureOf } from "#/lib/refresh-failure";
import { HeadedSkeleton } from "#/components/headed-skeleton";
import { ariaKeyShortcuts } from "#/lib/shortcuts";
import { useAppearance } from "#/lib/appearance";
import { readStored, writeStored } from "#/lib/stored";
import { z } from "zod";
import { SESSION_STATUS_LABELS } from "./session-list";
import {
  FACET_FILTER_KEYS,
  listFilters,
  searchOptions,
  sessionPageOptions,
  sessionsCsvUrl,
  startsOptions,
} from "./session-queries";
import type { FacetFilterKey, ListFilters, SessionSort, SessionsSearch } from "./session-queries";
import { SessionStartStrip } from "./session-start-strip";
import { SessionListViewMenus } from "./session-view-menus";
import {
  defaultSessionColumns,
  SESSION_COLUMNS,
  SESSION_GROUPS,
  SessionsTable,
} from "./sessions-table";
import type { SessionColumnKey, SessionGroup } from "./sessions-table";

const route = getRouteApi("/sessions/");

/** The key that focuses the search box. */
const SEARCH_HOTKEY = "/" satisfies Hotkey;

/** The search keys that narrow the list: the facets, the tool and the title search. */
const FILTER_KEYS = [...FACET_FILTER_KEYS, "tool", "search"] as const;
/** The search keys whose presence alone sets the list's view apart from its default. */
const VIEW_KEYS = [...FILTER_KEYS, "running_first", "origin"] as const;

/** A search that clears each of `keys`. */
function cleared(keys: ReadonlyArray<keyof ListFilters>): SessionsSearch {
  return Object.fromEntries(keys.map((key) => [key, undefined]));
}

/** The Sessions page: the range's root sessions with facets, or the messages a search finds. */
export function SessionsPage() {
  const timeWindow = useTimeWindow();
  const search = route.useSearch();
  const { nowMs } = route.useLoaderData();
  const navigate = route.useNavigate();
  const filters = listFilters(search);
  const isMessageSearch = search.q !== undefined;
  // Bumped by a reset, so the search field starts over and drops a search still waiting to read.
  const [searchEpoch, setSearchEpoch] = useState(0);

  // A failed navigation renders in the route's error component.
  const setSearch = (next: SessionsSearch, { replace = false }: { replace?: boolean } = {}) => {
    void navigate({ search: (previous) => ({ ...previous, ...next }), replace });
  };
  const searchControls = (
    <>
      <SearchBox
        key={JSON.stringify([isMessageSearch, search.q, searchEpoch])}
        text={isMessageSearch ? (search.q ?? "") : (search.search ?? "")}
        isMessageSearch={isMessageSearch}
        onSearch={(text) =>
          setSearch(isMessageSearch ? { q: text } : { search: text === "" ? undefined : text }, {
            replace: !isMessageSearch,
          })
        }
      />
      {isMessageSearch && (
        <Button variant="ghost" onClick={() => setSearch({ q: undefined })}>
          Back to sessions
        </Button>
      )}
    </>
  );

  return (
    // The page's landmark; the shell's `#main` around it is the skip link's target. It fills the
    // window under the top bar, and the list scrolls in its own box; a window too short to show the
    // strip and a few rows under the section's toolbar scrolls the page instead.
    <main className="flex h-page-fill min-h-160 flex-col section-gap page-grid">
      <h1 className="sr-only">Sessions</h1>
      <HistoryImportNotice />
      {search.q === undefined ? (
        // A new range or filter starts again at the first page.
        <SessionList
          timeWindow={timeWindow}
          nowMs={nowMs}
          filters={filters}
          controls={searchControls}
          onSortChange={(sort, direction) => setSearch({ sort, direction })}
          onFilter={(key, values) => {
            setSearch({ [key]: values.length === 0 ? undefined : values });
          }}
          onClearTool={() => setSearch({ tool: undefined })}
          onClearFilters={() => {
            setSearchEpoch((epoch) => epoch + 1);
            setSearch(cleared(FILTER_KEYS));
          }}
          onResetView={() => {
            setSearchEpoch((epoch) => epoch + 1);
            setSearch({ ...cleared(VIEW_KEYS), sort: undefined, direction: undefined });
          }}
        />
      ) : (
        // A new range or search starts again at the first page.
        <SearchHits
          key={JSON.stringify([timeWindow, search.q])}
          timeWindow={timeWindow}
          nowMs={nowMs}
          text={search.q}
          controls={searchControls}
        />
      )}
    </main>
  );
}

/** How long typing pauses before the list reads the search, so a word reads once, not per key. */
export const SEARCH_PAUSE_MS = 200;

/** The search field, which `/` focuses from anywhere on the page but another field. */
function SearchBox({
  text,
  isMessageSearch,
  onSearch,
}: {
  text: string;
  isMessageSearch: boolean;
  onSearch: (text: string) => void;
}) {
  const isPhone = useIsPhone();
  const label = isMessageSearch ? "Search messages" : "Search titles, ids, projects";
  const [draft, setDraft] = useState(text);
  const [previousText, setPreviousText] = useState(text);
  if (previousText !== text) {
    setPreviousText(text);
    if (draft.trim() !== text) setDraft(text);
  }
  const inputRef = useRef<HTMLInputElement>(null);
  useHotkey(SEARCH_HOTKEY, () => inputRef.current?.focus());
  const { hasSingleKeyShortcuts } = useAppearance();
  const pause = useRef<ReturnType<typeof setTimeout>>(undefined);
  const sent = useRef(text);
  useEffect(() => () => clearTimeout(pause.current), []);
  // A search set from outside the field, such as a reset of the view, drops a pending one.
  useEffect(() => {
    if (text !== sent.current) clearTimeout(pause.current);
  }, [text]);
  const send = (value: string) => {
    sent.current = value;
    onSearch(value);
  };
  const searchNow = (value: string) => {
    clearTimeout(pause.current);
    send(value);
  };
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    searchNow(draft.trim());
  };
  return (
    <search className="w-68 max-w-full max-sm:min-w-0 max-sm:shrink-0 max-sm:grow max-sm:basis-40">
      <form onSubmit={handleSubmit}>
        <InputGroup>
          <InputGroupAddon>
            <SearchIcon aria-hidden="true" />
          </InputGroupAddon>
          <InputGroupInput
            ref={inputRef}
            type="search"
            aria-keyshortcuts={hasSingleKeyShortcuts ? ariaKeyShortcuts(SEARCH_HOTKEY) : undefined}
            aria-label={label}
            placeholder={isPhone && !isMessageSearch ? "Search sessions" : label}
            value={draft}
            onChange={(event) => {
              const value = event.target.value.trim();
              setDraft(event.target.value);
              if (isMessageSearch) return;
              clearTimeout(pause.current);
              pause.current = setTimeout(() => send(value), SEARCH_PAUSE_MS);
            }}
          />
          <InputGroupAddon align="inline-end">
            {draft === "" ? (
              hasSingleKeyShortcuts && <Kbd aria-hidden="true">{SEARCH_HOTKEY}</Kbd>
            ) : (
              <InputGroupButton
                aria-label="Clear the search"
                onClick={() => {
                  setDraft("");
                  searchNow("");
                  inputRef.current?.focus();
                }}
              >
                <XIcon aria-hidden="true" />
              </InputGroupButton>
            )}
          </InputGroupAddon>
        </InputGroup>
      </form>
    </search>
  );
}

interface SessionListProps {
  controls: ReactNode;
  timeWindow: TimeWindow;
  /** When the window resolves, from the route's loader. */
  nowMs: number;
  filters: ListFilters;
  onFilter: (key: FacetFilterKey, values: string[]) => void;
  onClearTool: () => void;
  onClearFilters: () => void;
  onSortChange: (sort: SessionSort, direction: "asc" | "desc") => void;
  /** Clears the search, filters and sort; the list restores its grouping and columns itself. */
  onResetView: () => void;
}

/**
 * Where the reader left the list, kept while the app runs, so coming back from a session returns
 * to the same page of rows, scrolled as it was, with the session opened marked: for the list's
 * range and filters (`query`) only.
 */
export const listMemory: {
  query: string | null;
  pages: ReadonlyArray<string | null>;
  scrollTop: number;
  openedId: string | null;
} = { query: null, pages: [null], scrollTop: 0, openedId: null };

/** A list row's height, and the rows that fill a tall screen, for the rows the list paints first. */
const ROW_PX = 32;
const FIRST_ROWS = 30;

/** Where the column chooser and Group by keep the reader's pick in this browser. */
const COLUMNS_KEY = "scry.sessions-columns";
const GROUP_KEY = "scry.sessions-group";

/**
 * The columns the reader picked in this browser, Session always among them; null when they picked
 * none, so the defaults follow the table's width.
 */
function storedColumns(): ReadonlySet<SessionColumnKey> | null {
  // Anything but a list falls back to the defaults; names of columns that went are dropped.
  const kept = readStored(COLUMNS_KEY, z.array(z.unknown()).nullable(), null);
  if (kept === null) return null;
  return new Set(
    SESSION_COLUMNS.map((column) => column.key).filter(
      (key) => key === "session" || kept.includes(key),
    ),
  );
}

function isSessionGroup(value: string): value is SessionGroup {
  return Object.hasOwn(SESSION_GROUPS, value);
}

function storedGroup(): SessionGroup {
  const raw = readStored(GROUP_KEY, z.string(), "none");
  return isSessionGroup(raw) ? raw : "none";
}

function SessionList({
  controls,
  timeWindow,
  nowMs,
  filters,
  onFilter,
  onClearTool,
  onClearFilters,
  onSortChange,
  onResetView,
}: SessionListProps) {
  const query = JSON.stringify([timeWindow, filters]);
  const isRemembered = listMemory.query === query;
  // The pages read so far, the last one shown: each one's token, and the newest start it covers,
  // the previous page's oldest; both null on the first page.
  const [pages, setPages] = useState<ReadonlyArray<string | null>>(
    isRemembered ? listMemory.pages : [null],
  );
  const [openedId, setOpenedId] = useState(isRemembered ? listMemory.openedId : null);
  const [pickedColumns, setPickedColumns] = useState(storedColumns);
  const { ref: listBoxRef, width: listWidthPx, isPhone } = useBoxWidth();
  const defaults = defaultSessionColumns(listWidthPx, isPhone);
  const visible = pickedColumns ?? defaults;
  const [group, setGroup] = useState(storedGroup);
  const [previousQuery, setPreviousQuery] = useState(query);
  // Reset pagination without remounting the toolbar's focused search field.
  if (previousQuery !== query) {
    setPreviousQuery(query);
    setPages([null]);
    setOpenedId(null);
  }
  // The memory follows the list after each render; declared before the scroll restore below, so a
  // new query's restore reads its own zero.
  useLayoutEffect(() => {
    if (listMemory.query !== query) Object.assign(listMemory, { query, scrollTop: 0 });
    Object.assign(listMemory, { pages, openedId });
  });
  // A new filter, sort or page keeps the rows on screen until its read arrives, so the click paints
  // at once and the rows change in their own render.
  const page = useQuery({
    ...sessionPageOptions(
      timeWindow,
      nowMs,
      filters,
      previousQuery === query ? (pages.at(-1) ?? null) : null,
    ),
    placeholderData: keepPreviousData,
  });
  const starts = useQuery({
    ...startsOptions(timeWindow, nowMs, filters),
    placeholderData: keepPreviousData,
  });
  const sessionPage = page.data?.data;
  const sort = filters.sort ?? "started";
  const direction = filters.direction ?? "desc";
  // The list's scroll box comes back where the reader left it, once its rows are drawn.
  const listRef = useRef<HTMLDivElement>(null);
  // The title row's slot for the table's Reset view.
  const [resetSlot, setResetSlot] = useState<HTMLElement | null>(null);
  const isScrollRestored = useRef(false);
  useLayoutEffect(() => {
    if (sessionPage === undefined || isScrollRestored.current) return;
    isScrollRestored.current = true;
    const box = listRef.current?.querySelector("[data-slot=table-container]");
    if (box !== null && box !== undefined) box.scrollTop = listMemory.scrollTop;
  }, [sessionPage]);
  // Escape clears the opened session's mark, as a second look at the list needs no reminder.
  useEffect(() => {
    if (openedId === null) return undefined;
    const clear = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !event.defaultPrevented) setOpenedId(null);
    };
    globalThis.addEventListener("keydown", clear);
    return () => globalThis.removeEventListener("keydown", clear);
  }, [openedId]);
  const isViewChanged =
    sort !== "started" ||
    direction !== "desc" ||
    group !== "none" ||
    VIEW_KEYS.some((key) => filters[key] !== undefined) ||
    visible.size !== defaults.size ||
    [...defaults].some((key) => !visible.has(key));

  const toggle = (key: FacetFilterKey, value: string) => {
    const values: readonly string[] = filters[key] ?? [];
    onFilter(
      key,
      values.includes(value) ? values.filter((kept) => kept !== value) : [...values, value],
    );
  };
  const groups = sessionPage === undefined ? [] : facetGroups(sessionPage.facets, filters);
  // Running isn't a stored status, so count the strip's rows that run, as the tab's count does.
  const runningCount =
    starts.data?.data.items.filter((row) => row.session.is_running).length ?? null;
  const menuItems = (facet: FacetGroup) =>
    facet.values.map((value) => (
      <DropdownMenuCheckboxItem
        key={value.id}
        checked={value.isSelected}
        onCheckedChange={() => {
          const key = filterKey(facet.id);
          if (key !== null) toggle(key, value.id);
        }}
      >
        {value.label}
        <span className="ml-auto text-xs text-muted-foreground">
          {formatValue(value.count, "count")}
        </span>
      </DropdownMenuCheckboxItem>
    ));
  /** Keeps the reader's pick of columns, or with null goes back to the defaults. */
  const pickColumns = (next: ReadonlySet<SessionColumnKey> | null) => {
    setPickedColumns(next);
    writeStored(COLUMNS_KEY, next === null ? null : [...next]);
  };
  const hasFilters = FILTER_KEYS.some((key) => filters[key] !== undefined);
  const pickGroup = (next: SessionGroup) => {
    setGroup(next);
    writeStored(GROUP_KEY, next);
  };

  return (
    <>
      <SidebarFacets>
        <section aria-label="Filter sessions" className="flex flex-col">
          {sessionPage === undefined && page.status === "error" && (
            // The list carries the failure's retry; the rail still clears filters.
            <FacetsNote>
              Counts didn&apos;t load
              {hasFilters && (
                <Button variant="ghost" size="xs" className="ml-auto" onClick={onClearFilters}>
                  Clear filters
                </Button>
              )}
            </FacetsNote>
          )}
          {sessionPage === undefined && page.status !== "error" && <FacetSkeleton />}
          {sessionPage !== undefined && (
            <FacetRail
              groups={groups}
              onToggle={(groupId, valueId) => {
                const key = filterKey(groupId);
                if (key !== null) toggle(key, valueId);
              }}
              onClear={(groupId) => {
                const key = filterKey(groupId);
                if (key !== null) onFilter(key, []);
              }}
            />
          )}
        </section>
      </SidebarFacets>
      {/* One row track with no minimum (`grid-rows-1`) lets the section shrink to the space left,
          so its table scrolls in its own box. Its width, the table's, sets the default columns. */}
      <div ref={listBoxRef} className="grid min-h-0 min-w-0 flex-1 grid-rows-1">
        {/* One section: its title row is the table's toolbar, the start strip under it, then the
            table, so no row of controls floats above the list (web/DESIGN.md "Page layout"). */}
        <section
          aria-label="Sessions"
          className="flex min-h-0 min-w-0 flex-col overflow-clip bg-card"
        >
          <div className="section-head flex-wrap gap-y-1 py-1 max-sm:gap-x-2">
            <div className="flex w-full items-center gap-2 sm:contents">
              {controls}
              <DropdownMenu>
                <DropdownMenuTrigger
                  render={
                    <Button
                      variant="menu"
                      aria-label="Filter"
                      className="max-sm:-mr-2.5 lg:hidden"
                    />
                  }
                >
                  <ListFilterIcon aria-hidden="true" />
                  Filter
                </DropdownMenuTrigger>
                <DropdownMenuContent>
                  {groups.map((facet) => (
                    <DropdownMenuSub key={facet.id}>
                      <DropdownMenuSubTrigger>{facet.label}</DropdownMenuSubTrigger>
                      <DropdownMenuSubContent>{menuItems(facet)}</DropdownMenuSubContent>
                    </DropdownMenuSub>
                  ))}
                </DropdownMenuContent>
              </DropdownMenu>
            </div>
            {filters.tool !== undefined && (
              <AppliedFilter
                field="Tool"
                value={toolFilterLabel(filters.tool)}
                onRemove={onClearTool}
              >
                <DropdownMenuCheckboxItem checked onCheckedChange={onClearTool}>
                  {toolFilterLabel(filters.tool)}
                </DropdownMenuCheckboxItem>
              </AppliedFilter>
            )}
            {groups
              .filter((facet) => facet.values.some((value) => value.isSelected))
              .map((facet) => (
                <AppliedFilter
                  key={facet.id}
                  field={facet.label}
                  value={facet.values
                    .filter((value) => value.isSelected)
                    .map((value) => value.label)
                    .join(", ")}
                  onRemove={() => {
                    const key = filterKey(facet.id);
                    if (key !== null) onFilter(key, []);
                  }}
                >
                  {menuItems(facet)}
                </AppliedFilter>
              ))}
            <div className="ml-auto flex flex-wrap items-center justify-end gap-0.5 self-stretch max-sm:w-full max-sm:justify-start max-sm:[&>button:first-child]:-ml-2.5">
              <SessionListViewMenus
                group={group}
                onGroupChange={pickGroup}
                visibleColumns={visible}
                onColumnsChange={pickColumns}
                sort={sort}
                direction={direction}
                onSortChange={onSortChange}
              />
              {/* The start bars read only the newest sessions: a caveat, as on Home's chart. */}
              {starts.data?.data.next_page_token != null && (
                <WarningTip
                  message={`The start bars draw only the newest ${formatValue(starts.data.data.items.length, "count")} sessions; older starts in the range are left out, and the range before the drawn starts is shaded.`}
                />
              )}
              {/* Keep the count, arrows and reset together when they wrap under the menus. */}
              <div className="flex grow basis-68 items-center justify-end gap-0.5 sm:contents">
                {/* Keep the total beside the arrows. The running count can arrive later or be absent. */}
                <span className="mr-auto inline-flex flex-wrap items-baseline gap-x-2.5 text-xs text-muted-foreground sm:mr-0 sm:ml-2 sm:min-w-49 sm:flex-row-reverse sm:whitespace-nowrap">
                  {sessionPage !== undefined && (
                    <>
                      <span className="text-foreground tabular-nums">
                        {shownCountText(sessionPage.items, sessionPage.session_count)}
                      </span>
                      {runningCount !== null && runningCount > 0 && (
                        <span>
                          <span
                            aria-hidden="true"
                            className="mr-1.5 inline-block size-1.5 -translate-y-px rounded-full bg-primary"
                          />
                          <span className="sr-only">, </span>
                          <span className="text-foreground tabular-nums">
                            {formatValue(runningCount, "count")}
                          </span>{" "}
                          running
                        </span>
                      )}
                    </>
                  )}
                </span>
                <PageButtons
                  isChronological={false}
                  onNewer={
                    pages.length === 1
                      ? null
                      : () => {
                          setPages((previous) => previous.slice(0, -1));
                        }
                  }
                  onOlder={
                    // A placeholder page is the old query's: its token would read the wrong list.
                    sessionPage?.next_page_token == null || page.isPlaceholderData
                      ? null
                      : () => {
                          setPages((previous) => [...previous, sessionPage.next_page_token]);
                        }
                  }
                />
                <TipButton
                  label="Export these sessions as CSV"
                  onClick={() => downloadFile(sessionsCsvUrl(timeWindow, Date.now(), filters))}
                >
                  <DownloadIcon aria-hidden="true" />
                </TipButton>
                <ResetSlot ref={setResetSlot} isReserved />
              </div>
            </div>
          </div>
          <SessionStartStrip
            starts={starts}
            timeWindow={timeWindow}
            nowMs={nowMs}
            isListFailed={page.status === "error"}
          />
          <ResetSlotProvider slot={resetSlot}>
            <PanelBody
              title="Sessions"
              body="flush"
              skeleton={<HeadedSkeleton rows={20} />}
              state={
                page.status === "error"
                  ? // One error row retries the list and, when it failed too, the strip.
                    {
                      ...failedPanel(page),
                      onRetry: failureOf([page, starts])?.onRetry ?? failedPanel(page).onRetry,
                    }
                  : { status: page.status }
              }
            >
              {sessionPage !== undefined && (
                // `contents` leaves the table's layout alone; the wrapper only reads its scroll.
                <div
                  ref={listRef}
                  className="contents"
                  onScrollCapture={(event) => {
                    const box = event.target;
                    if (box instanceof HTMLElement && box.dataset["slot"] === "table-container") {
                      listMemory.scrollTop = box.scrollTop;
                    }
                  }}
                >
                  <SessionsTable
                    rows={sessionPage.items}
                    firstRowCount={Math.ceil(listMemory.scrollTop / ROW_PX) + FIRST_ROWS}
                    visible={visible}
                    group={group}
                    nowMs={Date.parse(sessionPage.as_of)}
                    sort={sort}
                    direction={direction}
                    onSort={(key) =>
                      onSortChange(key, key === sort && direction === "desc" ? "asc" : "desc")
                    }
                    hasFilters={hasFilters}
                    onReset={onClearFilters}
                    isViewChanged={isViewChanged}
                    onResetView={() => {
                      onResetView();
                      pickColumns(null);
                      pickGroup("none");
                    }}
                    openedId={openedId}
                    onOpen={setOpenedId}
                  />
                </div>
              )}
            </PanelBody>
          </ResetSlotProvider>
        </section>
      </div>
    </>
  );
}

/**
 * The facet rail while the list loads, at its loaded layout: each group's 28px label, its share
 * bar and its 28px value rows, for Harness, Status and Project.
 */
function FacetSkeleton() {
  return (
    <output aria-label="Loading filters" className="flex flex-col gap-3">
      {[2, 3, 5].map((rows, group) => (
        <div key={`group-${String(group)}`} className="flex flex-col gap-0.5">
          <span className="flex h-7 items-center pl-5">
            <Skeleton className="h-3 w-14" />
          </span>
          <Skeleton className="mx-5 mb-1.5 h-1.5" />
          {Array.from({ length: rows }, (_, index) => (
            <span key={index} className="mx-3 flex h-7 items-center gap-2 px-2">
              <Skeleton className="size-3.5" />
              <Skeleton className={cn("h-3", index % 2 === 0 ? "w-24" : "w-16")} />
              <Skeleton className="ml-auto h-2.5 w-12" />
            </span>
          ))}
        </div>
      ))}
    </output>
  );
}

/**
 * The sessions the page's rows hold against all the filters keep: "50 of 439 sessions", or
 * "12 sessions" when they are all on the page.
 */
function shownCountText(rows: readonly SessionListItemOutput[], total: number): string {
  const shown = rows.length;
  return shown === total
    ? countOf(total, "session")
    : `${formatValue(shown, "count")} of ${countOf(total, "session")}`;
}

/**
 * The arrows that step through a list read in pages, newest first, at the end of its title row; a
 * null handler disables its arrow. The last arrow's glyph ends on the content edge.
 */
function PageButtons({
  onNewer,
  onOlder,
  isChronological = true,
}: {
  onNewer: (() => void) | null;
  onOlder: (() => void) | null;
  isChronological?: boolean;
}) {
  const newer = isChronological ? "Newer" : "Previous page";
  const older = isChronological ? "Older" : "Next page";
  return (
    <span className="-mr-1.5 ml-2 flex items-center">
      <TipButton label={newer} disabled={onNewer === null} onClick={onNewer ?? undefined}>
        <ChevronLeftIcon aria-hidden="true" />
      </TipButton>
      <TipButton label={older} disabled={onOlder === null} onClick={onOlder ?? undefined}>
        <ChevronRightIcon aria-hidden="true" />
      </TipButton>
    </span>
  );
}

function filterKey(groupId: string): FacetFilterKey | null {
  return FACET_FILTER_KEYS.find((key) => key === groupId) ?? null;
}

/** Formats a `subagent:<type>` tool filter chip for display while keeping the raw URL parameter. */
function toolFilterLabel(tool: string): string {
  if (!tool.startsWith("subagent:")) return tool;
  const raw = tool.slice("subagent:".length);
  return raw.trim() === "" ? tool : `Subagent: ${subagentTypeName(raw)}`;
}

/**
 * The facet rail's groups from the page's facet counts, each value checked when filtered on. A
 * value filtered on that no session holds counts 0, so it stays in the rail to clear.
 */
function facetGroups(facets: SessionFacetsOutput, filters: ListFilters): FacetGroup[] {
  const group = (
    id: FacetFilterKey,
    label: string,
    counts: SessionFacetsOutput[FacetFilterKey],
    name: (value: string) => string,
    tone: (value: string) => FacetTone,
  ): FacetGroup => {
    const selected: readonly string[] = filters[id] ?? [];
    const absent = selected
      .filter((value) => !counts.some((count) => count.value === value))
      .map((value) => ({ value, session_count: 0 }));
    return {
      id,
      label,
      values: [...counts, ...absent].map(({ value, session_count }) => ({
        id: value,
        label: name(value),
        ...(id === "project" && value !== "" ? { displayLabel: projectName(value) } : {}),
        count: session_count,
        isSelected: selected.includes(value),
        tone: tone(value),
      })),
    };
  };
  const neutral = (): FacetTone => "neutral";
  return [
    group(
      "harness",
      "Harness",
      facets.harness,
      (value) => (isHarness(value) ? HARNESS_NAMES[value] : value),
      (value) => (isHarness(value) ? value : "neutral"),
    ),
    group(
      "status",
      "Status",
      facets.status,
      (value) => {
        // A running session has no outcome yet, so it is counted here too.
        if (value === "unknown") return "Running/unknown";
        const status = StepStatus.safeParse(value);
        return status.success ? SESSION_STATUS_LABELS[status.data] : value;
      },
      (value) => {
        if (value === "error") return "critical";
        if (value === "ok") return "ok";
        return value === "cancelled" ? "quiet" : "neutral";
      },
    ),
    group(
      "project",
      "Project",
      facets.project,
      (value) => (value === "" ? NO_PROJECT_LABEL : value),
      neutral,
    ),
    group(
      "model",
      "Model",
      facets.model,
      // The label reads as words; the value's id stays raw for the filter.
      (value) => (value === "" ? "No calls" : modelName(value)),
      () => "model",
    ),
    ...(filters.cwd === undefined
      ? []
      : [
          group("cwd", "Working folder", facets.cwd, (value) => value || "Unknown folder", neutral),
        ]),
  ];
}

interface SearchHitsProps {
  timeWindow: TimeWindow;
  /** When the window resolves, from the route's loader. */
  nowMs: number;
  text: string;
  /** The search field and the way back to the list, in the section's title row. */
  controls: ReactNode;
}

const hitTimeFormat = new Intl.DateTimeFormat(undefined, {
  month: "short",
  day: "numeric",
  hour: "2-digit",
  minute: "2-digit",
  hourCycle: "h23",
});

/**
 * The messages of the range that hold every word searched for, newest first, a page at a time,
 * each linking to its session. A common word can match every message of the range, so the hits
 * page as the list does rather than all loading at once.
 */
function SearchHits({ timeWindow, nowMs, text, controls }: SearchHitsProps) {
  // The tokens of the pages read so far, the last one shown; null for the first page.
  const [pageTokens, setPageTokens] = useState<ReadonlyArray<string | null>>([null]);
  const inRange = inRangePhrase(timeWindow.range, browserTimeZone());
  const hits = useQuery({
    ...searchOptions(timeWindow, nowMs, text, pageTokens.at(-1) ?? null),
    enabled: text !== "",
    // Paging keeps the hits on screen until the next page loads.
    placeholderData: keepPreviousData,
  });
  const items = hits.data?.data.items;
  // A placeholder page is the previous one's: its token would read the same page again.
  const nextPageToken = hits.isPlaceholderData ? null : (hits.data?.data.next_page_token ?? null);
  return (
    // As the list's, the panel takes the space left and its hits scroll in their own box.
    <div className="grid min-h-0 flex-1 grid-rows-1">
      <Panel
        title={`Messages with “${text}”`}
        actions={
          <>
            {controls}
            <PageButtons
              onNewer={
                pageTokens.length === 1
                  ? null
                  : () => {
                      setPageTokens((previous) => previous.slice(0, -1));
                    }
              }
              onOlder={
                nextPageToken === null
                  ? null
                  : () => {
                      setPageTokens((previous) => [...previous, nextPageToken]);
                    }
              }
            />
          </>
        }
        body="flush"
        state={hits.status === "error" ? failedPanel(hits) : { status: hits.status }}
      >
        {/* A later page comes back empty when a refetch moves a relative range past its hits. */}
        {items !== undefined && items.length === 0 && (
          <p className="px-5 py-3 text-sm text-muted-foreground">
            No {pageTokens.length === 1 ? "message" : "older message"} {inRange} holds every word
          </p>
        )}
        <ul className="max-h-full overflow-y-auto">
          {items?.map((hit) => (
            <li key={hit.message_id} className="relative px-5 py-2.5 hover:bg-accent">
              <div className="flex items-baseline gap-3 text-xs text-muted-foreground">
                <span className="tabular-nums">{hitTimeFormat.format(Date.parse(hit.ts))}</span>
                {/* A line the harness wrote reads apart from a prompt, as on the session page. */}
                <span>
                  {hit.is_injected === true ? "Injected by the harness" : (hit.role ?? "message")}
                </span>
              </div>
              <Link
                to="/sessions/$sessionId"
                params={{ sessionId: hit.session_id }}
                className={cn(
                  "line-clamp-2 text-sm after:absolute after:inset-0",
                  hit.is_injected === true && "text-muted-foreground",
                )}
              >
                {hit.snippet}
              </Link>
            </li>
          ))}
        </ul>
      </Panel>
    </div>
  );
}
