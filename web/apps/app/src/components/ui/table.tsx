import * as React from "react";
import { cn } from "cn";
import { useRouter } from "@tanstack/react-router";
import { currentAppearance } from "#/lib/appearance";
import {
  clearWidths,
  contentWidth,
  fitTableWidth,
  freezeWidths,
  headsOf,
  leastWidth,
  restoreWidths,
  saveWidths,
  setReaderWidth,
  unfreezeWidths,
} from "./column-widths";
import { ResetView } from "./reset-view";
import ArrowDownIcon from "lucide-react/icons/arrow-down";
import ArrowUpIcon from "lucide-react/icons/arrow-up";
import { RowFocusContext } from "./row-tooltip";
import type { StatusLevel } from "./status";

// Hairlines are inset shadows on the cells, so they stay drawn on a sticky
// header and under a separate-borders table; the first and last columns sit at the 20px edge.
//
// A table wider than its container shades the edge that has more columns past it: two shades fixed
// to the container, each hidden by a surface-colored cover that scrolls with the content and so
// leaves its edge only once there is content beyond it. CSS alone, after Lea Verou's scrolling
// shadows.

interface TableProps extends React.ComponentProps<"table"> {
  /** `ruled` opens with a hairline, for a table that follows other content in a panel. */
  variant?: "default" | "ruled";
  /**
   * `container` scrolls the table in its own box, its header sticking to that box's top; `page`
   * leaves the scrolling to the page, its header sticking under the 44px top bar, for a table in
   * the page's flow whose columns fit its width.
   */
  scroll?: "container" | "page";
  /** `tight` halves column gaps to 12px. `responsive` does so only in a narrow panel. */
  density?: "default" | "tight" | "responsive";
  /** Fold the trailing column below 30rem or the last two below 52rem, keeping the end inset. */
  fold?: "last" | "last-two";
  /**
   * Names the scrolling box and makes it one Tab stop, so the keyboard can scroll a table whose
   * rows take no focus of their own.
   */
  regionLabel?: string;
  /**
   * A large table's view beyond its column widths (sort, filters, column visibility), for its
   * Reset view: whether it differs from the default, and how to restore it. Widths and scroll the
   * table restores itself.
   */
  view?: { readonly isChanged: boolean; readonly onReset: () => void };
  /**
   * Names the table among its route's, so the widths a reader sets carry to the next visit, and
   * survive a column toggle, which changes the headers. Without it the headers name the table.
   */
  storageId?: string;
  /** `xs` sets every cell in 12px, for a compact table such as Usage's quota windows. */
  size?: "default" | "xs";
}

// The table's `isResized` setter, which a resize handle sets, so the table's Reset view shows.
const ResizeContext = React.createContext<React.Dispatch<React.SetStateAction<boolean>> | null>(
  null,
);

/** Tells the table a column was resized, so its Reset view shows; throws outside a `Table`. */
function useMarkResized(): () => void {
  const setIsResized = React.use(ResizeContext);
  if (setIsResized === null) throw new Error("useMarkResized must be used inside Table");
  return () => setIsResized(true);
}

function Table({
  className,
  variant = "default",
  scroll = "container",
  density = "default",
  fold,
  regionLabel,
  view,
  storageId,
  size = "default",
  ...props
}: TableProps) {
  // The route's pattern, not its path, so each session's table shares one saved layout.
  // oxlint-disable-next-line typescript/no-unnecessary-condition -- the router is absent in a table's unit tests
  const routeId = useRouter({ warn: false })?.state.matches.at(-1)?.routeId ?? "";
  const containerRef = React.useRef<HTMLDivElement>(null);
  const [isResized, setIsResized] = React.useState(false);
  // The widths a reader set last time for the columns the header shows, applied when it mounts and
  // whenever its columns change, such as a column picked or a default added on a wider screen. By
  // its header cells, not their text, which a header's readout can change mid-drag. The observer's
  // records arrive before the next paint, so a new column never draws at its default width first.
  React.useLayoutEffect(() => {
    const table = containerRef.current?.querySelector("table");
    if (table === null || table === undefined) return undefined;
    let heads: readonly Element[] = [];
    let header = table.tHead;
    const restore = () => {
      if (header !== table.tHead) {
        header = table.tHead;
        observeHeaders();
      }
      const next = headsOf(table);
      if (next.length === heads.length && next.every((head, index) => head === heads[index])) {
        return;
      }
      heads = next;
      unfreezeWidths(table);
      setIsResized(restoreWidths(table));
    };
    const edits = new MutationObserver(restore);
    // Cell updates can be frequent. Only the header and its replacement affect column widths.
    const observeHeaders = () => {
      edits.disconnect();
      edits.observe(table, { childList: true });
      if (header !== null) edits.observe(header, { childList: true, subtree: true });
    };
    observeHeaders();
    restore();
    return () => edits.disconnect();
  }, []);
  const reset = () => {
    // Widths the handles set, and scroll, back to the default; the page restores the rest.
    const table = containerRef.current?.querySelector("table");
    if (table !== null && table !== undefined) clearWidths(table);
    setIsResized(false);
    containerRef.current?.scrollTo({ top: 0, left: 0 });
    view?.onReset();
  };
  return (
    <ResizeContext value={setIsResized}>
      {(view !== undefined || isResized) && (
        <ResetView isChanged={isResized || view?.isChanged === true} onReset={reset} />
      )}
      <div
        ref={containerRef}
        data-slot="table-container"
        data-scroll={scroll}
        data-density={density}
        data-fold={fold}
        {...(regionLabel === undefined
          ? {}
          : { role: "region", "aria-label": regionLabel, tabIndex: 0 })}
        className="group/table relative max-h-full w-full overflow-auto bg-[linear-gradient(to_right,var(--color-card)_40%,transparent),linear-gradient(to_left,var(--color-card)_40%,transparent),linear-gradient(to_right,color-mix(in_srgb,var(--color-foreground)_18%,transparent),transparent),linear-gradient(to_left,color-mix(in_srgb,var(--color-foreground)_18%,transparent),transparent)] bg-size-[40px_100%,40px_100%,20px_100%,20px_100%] [background-attachment:local,local,scroll,scroll] bg-position-[left,right,left,right] bg-no-repeat focus-visible:outline-2 focus-visible:outline-ring data-fold:@container/table data-[density=responsive]:@container/table data-[scroll=page]:overflow-x-clip data-[scroll=page]:overflow-y-visible data-[scroll=page]:has-[>table[data-resized]]:overflow-x-auto"
      >
        <table
          data-slot="table"
          data-variant={variant}
          data-route-id={routeId}
          data-storage-id={storageId}
          className={cn(
            "w-full caption-bottom border-separate border-spacing-0 data-[variant=ruled]:[&>tbody:first-child>tr:first-child>td]:shadow-[inset_0_1px_0_var(--color-line)] data-[variant=ruled]:[&>thead>tr>th]:shadow-[inset_0_1px_0_var(--color-line)]",
            size === "xs" ? "text-xs" : "text-sm",
            density === "tight"
              ? "[--cell-pad:--spacing(1.5)]"
              : "[--cell-pad:--spacing(3)] @max-[26rem]/table:[--cell-pad:--spacing(1.5)]",
            // A wide set of measures needs the tighter gaps earlier, before the last one clips.
            density === "responsive" &&
              "@max-5xl/table:has-[>thead>tr>th:nth-child(6)]:[--cell-pad:--spacing(1.5)]",
            fold === "last" &&
              "@max-[30rem]/table:[&_tr>:last-child:not(:only-child)]:hidden @max-[30rem]/table:[&_tr>:nth-last-child(2)]:pr-5",
            fold === "last-two" &&
              "@max-[52rem]/table:[&_tr>:nth-last-child(-n+2):not(:only-child)]:hidden @max-[52rem]/table:[&_tr>:nth-last-child(3)]:pr-5",
            className,
          )}
          {...props}
        />
      </div>
    </ResizeContext>
  );
}

function TableHeader(props: React.ComponentProps<"thead">) {
  return <thead data-slot="table-header" {...props} />;
}

/** The keys that move the focus between a table's rows, which the shortcuts sheet lists. */
export const ROW_KEYS = [
  { key: "j", step: 1, name: "Next row" },
  { key: "k", step: -1, name: "Previous row" },
] as const;

const ROW_STEP: ReadonlyMap<string, number> = new Map(ROW_KEYS.map(({ key, step }) => [key, step]));

/**
 * What `j` and `k` focus in a row. A readout's stretched link is its destination even if the
 * reader focused the link directly. Other rows use their first visible, enabled link or button.
 */
function rowTarget(row: Element | undefined): HTMLElement | null {
  if (!(row instanceof HTMLElement)) return null;
  if (row.hasAttribute("tabindex")) {
    return row.querySelector<HTMLAnchorElement>(`${ROW_LINK_SELECTOR}[href]`) ?? row;
  }
  for (const candidate of row.querySelectorAll<HTMLElement>("a[href], button:not(:disabled)")) {
    if (candidate.closest("[inert]") === null && candidate.checkVisibility()) return candidate;
  }
  return null;
}

/** The rows of every table body on the page, in document order. */
function pageRows(): Element[] {
  return [...document.querySelectorAll("[data-slot=table-body] > tr")];
}

function hasModifier(event: { altKey: boolean; ctrlKey: boolean; metaKey: boolean }): boolean {
  return event.altKey || event.ctrlKey || event.metaKey;
}

/**
 * Moves the focus to the next (`j`) or previous (`k`) row's link or button, as lists do, past a
 * table's last row into the next table on the page.
 */
function focusAdjacentRow(event: React.KeyboardEvent<HTMLTableSectionElement>): void {
  const step = ROW_STEP.get(event.key);
  const { target } = event;
  if (step === undefined || event.defaultPrevented || hasModifier(event)) return;
  if (!(target instanceof HTMLElement) || isEditable(target)) return;
  const rows = pageRows();
  const current = rows.findIndex((row) => row.contains(target));
  if (current === -1) return;
  // Rows with nothing to focus, such as a skeleton's, are stepped over, as is a row whose target
  // turns the focus away.
  for (let index = current + step; index >= 0 && index < rows.length; index += step) {
    const next = rowTarget(rows[index]);
    if (next !== null) {
      next.focus();
      if (next.contains(document.activeElement)) {
        event.preventDefault();
        return;
      }
    }
  }
}

/** Whether typing in `element` enters text, so `j` and `k` are letters there, not shortcuts. */
function isEditable(element: HTMLElement): boolean {
  return element.isContentEditable || element.matches("input, textarea, select");
}

/** Leaves one of `body`'s rows in the tab order, `active` or else the first, so Tab passes a table in one stop. */
function keepOneTabStop(body: HTMLTableSectionElement, active: HTMLElement | null): void {
  const targets = [...body.rows].flatMap((row) => {
    const target = rowTarget(row);
    if (target === null) return [];
    // A focusable readout and its link share a single entry, including on direct link focus.
    return target !== row && row.hasAttribute("tabindex") ? [row, target] : [target];
  });
  const stop = active !== null && targets.includes(active) ? active : targets[0];
  for (const target of targets) {
    const index = target === stop ? 0 : -1;
    if (target.tabIndex !== index) target.tabIndex = index;
  }
}

/**
 * Tab enters a linked row on its anchor. With nothing focused, `j` focuses the first visible
 * row unless single-key shortcuts are off (WCAG 2.1.4). Inside a table `j` and `k` keep working.
 */
function handleTableKey(event: KeyboardEvent): void {
  if (event.defaultPrevented || hasModifier(event)) return;
  if (event.key === "Tab") {
    // Before the browser moves focus, give any linked readout's entry to its anchor. A screen
    // reader then announces the destination once, without stopping on the row first.
    for (const row of document.querySelectorAll<HTMLTableRowElement>(
      '[data-slot=table-body] > tr[tabindex="0"]',
    )) {
      const target = rowTarget(row);
      if (target !== null && target !== row) {
        row.tabIndex = -1;
        target.tabIndex = 0;
      }
    }
    return;
  }
  if (event.key !== "j") return;
  if (!currentAppearance().hasSingleKeyShortcuts) return;
  if (document.activeElement !== null && document.activeElement !== document.body) return;
  const first = pageRows()
    .map(rowTarget)
    .find((target) => target !== null && isInView(target));
  if (first === undefined || first === null) return;
  event.preventDefault();
  first.focus();
}

/**
 * Whether `target` shows whole in the window and in its table's box, which a table that scrolls
 * in its own box scrolls its rows out of while they are still in the window.
 */
function isInView(target: HTMLElement): boolean {
  const { top, bottom } = target.getBoundingClientRect();
  const box = target.closest("[data-slot=table-container]")?.getBoundingClientRect();
  return (
    top >= Math.max(0, box?.top ?? 0) &&
    bottom <= Math.min(window.innerHeight, box?.bottom ?? window.innerHeight)
  );
}

// One document listener serves every mounted table body.
let mountedBodyCount = 0;

/**
 * A table's rows; `j` and `k` move the focus between the rows' links, as in every list, crossing
 * into the next table, and `j` with nothing focused enters the first table in view. Only the row
 * last focused, or else the first, is a tab stop.
 */
function TableBody({
  className,
  onKeyDown,
  onFocus,
  ref,
  ...props
}: React.ComponentProps<"tbody">) {
  const bodyRef = React.useRef<HTMLTableSectionElement>(null);
  const activeRef = React.useRef<HTMLElement | null>(null);
  // After a render that changed the rows, since new rows arrive in the tab order; a render that
  // only restyled them (a hover readout, a selection) skips the scan, which checks every row.
  const rowsRef = React.useRef<readonly Element[]>([]);
  React.useEffect(() => {
    const body = bodyRef.current;
    if (body === null) return;
    const rows = [...body.children];
    if (
      rows.length === rowsRef.current.length &&
      rows.every((row, i) => row === rowsRef.current[i])
    )
      return;
    rowsRef.current = rows;
    keepOneTabStop(body, activeRef.current);
  });
  React.useEffect(() => {
    mountedBodyCount += 1;
    if (mountedBodyCount === 1) document.addEventListener("keydown", handleTableKey);
    return () => {
      mountedBodyCount -= 1;
      if (mountedBodyCount === 0) document.removeEventListener("keydown", handleTableKey);
    };
  }, []);
  return (
    // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- delegates j and k from the rows' links, which take the focus
    <tbody
      data-slot="table-body"
      className={cn("[&>tr:last-child>td]:bg-none", className)}
      onKeyDown={(event) => {
        onKeyDown?.(event);
        focusAdjacentRow(event);
      }}
      onFocus={(event) => {
        onFocus?.(event);
        const { target } = event;
        const row = [...event.currentTarget.children].find((candidate) =>
          candidate.contains(target),
        );
        if (target instanceof HTMLElement && rowTarget(row) === target) {
          activeRef.current = target;
          keepOneTabStop(event.currentTarget, target);
        }
      }}
      {...props}
      ref={(node) => {
        bodyRef.current = node;
        if (typeof ref === "function") return ref(node);
        // oxlint-disable-next-line no-param-reassign -- the caller's ref object is the caller's to fill
        if (ref !== null && ref !== undefined) ref.current = node;
        return undefined;
      }}
    />
  );
}

/**
 * A table's empty state, under its header and outside the table, so the header alone sets the
 * columns' widths even where a phone hides some of them.
 */
function TableEmpty({ className, ...props }: React.ComponentProps<"p">) {
  return (
    <p
      data-slot="table-empty"
      className={cn(
        "flex h-16 items-center justify-center px-5 text-sm text-muted-foreground",
        className,
      )}
      {...props}
    />
  );
}

interface TableFooterProps extends React.ComponentProps<"tfoot"> {
  /** `plain` drops the fill and rules the totals off with the `input` line, for a panel's last rows. */
  variant?: "filled" | "plain";
  /** `seam` leaves the rule under the totals to the section's seam, for a table that ends its section. */
  bottom?: "rule" | "seam";
}

function TableFooter({
  className,
  variant = "filled",
  bottom = "rule",
  ...props
}: TableFooterProps) {
  return (
    <tfoot
      data-slot="table-footer"
      className={cn(
        "font-medium",
        variant === "filled"
          ? "[&>tr>td]:shadow-[inset_0_1px_0_var(--head-rule)]"
          : "[&>tr>td]:shadow-[inset_0_1px_0_var(--color-input)]",
        bottom === "seam" && "[&>tr>td]:bg-none",
        className,
      )}
      {...props}
    />
  );
}

interface TableRowProps extends React.ComponentProps<"tr"> {
  /** `fg-1` or `muted` steps the row's text back, such as a monitor that is off. */
  tone?: "default" | "fg-1" | "muted";
  /** `xs` sets the row in 12px on 20px lines, for a dense list such as a table's columns. */
  size?: "default" | "xs";
  /** The row a side sheet details: marked `aria-current` with a foreground bar. */
  isSelected?: boolean;
  /** The status of a row pinned for a problem, such as a failing tool, which tints it. */
  level?: Extract<StatusLevel, "warning" | "critical">;
}

// The clicks `openRowLink` passes on to a row's link, which the row's own handler skips.
const replayedClicks = new WeakSet<Event>();

/**
 * Passes a click on a row's content outside its controls, such as a tooltip's trigger raised above
 * the first cell's link that covers the row, on to that link with its button and modifier keys, so
 * a Cmd-click or a middle click opens a new tab there too. A click that ends a text selection is
 * left alone, for copying.
 */
function openRowLink(event: React.MouseEvent<HTMLTableRowElement>): void {
  const { target, currentTarget } = event;
  // A portal's content, such as an open tooltip, bubbles here through React but isn't in the row.
  if (event.defaultPrevented || !(target instanceof Element) || !currentTarget.contains(target)) {
    return;
  }
  if (target.closest("a, button, input, select, textarea, label") !== null) return;
  if (event.button > 1 || document.getSelection()?.isCollapsed === false) return;
  // The row's stretched link, wherever its cell; else the first cell's link.
  const link =
    currentTarget.querySelector<HTMLElement>(`${ROW_LINK_SELECTOR}[href], button.row-link`) ??
    currentTarget.cells[0]?.querySelector<HTMLElement>("a[href]");
  if (link === null || link === undefined) return;
  const click = new MouseEvent("click", {
    bubbles: true,
    cancelable: true,
    button: event.button,
    altKey: event.altKey,
    ctrlKey: event.ctrlKey,
    metaKey: event.metaKey,
    shiftKey: event.shiftKey,
  });
  replayedClicks.add(click);
  link.dispatchEvent(click);
}

/**
 * A row's first link, cut short with an ellipsis, whose box covers its row (the stretched link), so
 * a click anywhere in the row opens it as a real link (Cmd-click, middle click, copy link) and its
 * focus ring outlines the whole row. `static` overrides a positioned wrapper such as
 * `TruncatedText`'s, which would shrink the box to the link's text; the row's controls and tooltip
 * triggers sit above it (`row-link` in styles.css). Focused, the box rises above them, ignoring the
 * pointer, so its frame is never cut and their clicks still land.
 */
export const ROW_LINK =
  "row-link static max-w-full cursor-pointer shrink-0 truncate after:absolute after:inset-0 focus-visible:outline-none focus-visible:after:pointer-events-none focus-visible:after:z-2 focus-visible:after:outline-2 focus-visible:after:-outline-offset-2 focus-visible:after:outline-ring";

/** A row's stretched link (`ROW_LINK`) that is a link, as a selector finds it. */
export const ROW_LINK_SELECTOR = "a.row-link";

/**
 * A table row, positioned, so its link's stretched box covers this row alone (`ROW_LINK`); without
 * that, every row's box covers the whole table and the last row takes every hover. A selected row, such as the one a side sheet details, is marked `aria-current` and
 * carries a 2px foreground bar at its left edge as well as its background, which alone is too faint.
 * A click anywhere in a row whose first cell holds a link opens that link, and the row tells its
 * row tooltips (`useRowTooltip`) whether its own target holds the focus.
 */
function TableRow({
  className,
  tone = "default",
  size = "default",
  isSelected = false,
  level,
  onClick,
  onAuxClick,
  onFocus,
  onBlur,
  ...props
}: TableRowProps) {
  const [isFocused, setIsFocused] = React.useState(false);
  return (
    <RowFocusContext value={isFocused}>
      <tr
        data-slot="table-row"
        onClick={(event) => {
          if (replayedClicks.has(event.nativeEvent)) return;
          onClick?.(event);
          openRowLink(event);
        }}
        onAuxClick={(event) => {
          onAuxClick?.(event);
          openRowLink(event);
        }}
        onFocus={(event) => {
          onFocus?.(event);
          // A readout can receive focus itself. Its link handles Enter and modified clicks.
          if (event.target === event.currentTarget) {
            const target = rowTarget(event.currentTarget);
            if (target !== null && target !== event.currentTarget) {
              target.focus({ preventScroll: true });
              return;
            }
          }
          // Only what `j` and `k` focus counts: pressing another button in the row, or the focus
          // moving into its popover, leaves the row's tooltips closed. A mouse press on the row's
          // link focuses it without `:focus-visible`, and navigates, so it never opens them.
          setIsFocused(
            event.target === rowTarget(event.currentTarget) &&
              event.target.matches(":focus-visible"),
          );
        }}
        onBlur={(event) => {
          onBlur?.(event);
          if (!event.currentTarget.contains(event.relatedTarget)) setIsFocused(false);
        }}
        {...(isSelected ? { "data-state": "selected", "aria-current": true } : {})}
        className={cn(
          "relative focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring has-[.row-link]:cursor-pointer has-[[aria-haspopup][aria-expanded=true]]:bg-accent data-[state=selected]:bg-row-selected data-[state=selected]:[&>td:first-child]:shadow-[inset_2px_0_0_var(--color-cursor)]",
          // A tinted row keeps its tint under the pointer, lit by an overlay, so hovering never hides
          // what needs attention (web/DESIGN.md "Colour").
          level === undefined
            ? "not-data-[state=selected]:hover:bg-accent"
            : "hover:shadow-[inset_0_0_0_100vmax_var(--row-hover-overlay)]",
          // The tint spans the whole row, chart cells included; a 2px edge marks it as well. Its
          // tints keep every mark at 3:1 and text at 4.5:1 (web/DESIGN.md "Colour").
          level === "critical" &&
            "bg-critical-tint [&>td:first-child]:shadow-[inset_2px_0_0_var(--color-critical)]",
          level === "warning" &&
            "bg-warning-tint [&>td:first-child]:shadow-[inset_2px_0_0_var(--color-warning)]",
          tone === "fg-1" && "text-fg-1",
          tone === "muted" && "text-muted-foreground",
          size === "xs" && "text-xs/5",
          className,
        )}
        {...props}
      />
    </RowFocusContext>
  );
}

/**
 * The room a header's sort arrow takes at its button's end, the gap before it included, so a
 * column whose cells draw on the header's scale can leave the same room under it.
 */
export const SORT_ARROW_ROOM = "w-4 shrink-0";

/** A sortable column's order, as `aria-sort` names it, and what pressing its header does. */
export interface ColumnSort {
  readonly direction: "ascending" | "descending" | "none";
  readonly onSort: () => void;
  /** Leaves room only for the active arrow in a compact table. */
  readonly reserveSpace?: boolean;
}

interface TableHeadProps extends React.ComponentProps<"th"> {
  /** `numeric` right-aligns the header over a column of numbers. */
  variant?: "default" | "numeric";
  /** Makes the header a button that sorts its column, with an arrow for the column's order. */
  sort?: ColumnSort;
  /** An `InfoTip` that defines the column, beside its label and outside its sort button. */
  info?: React.ReactNode;
  /**
   * The column that takes the width the others leave, such as a session's title; the first column
   * when none says so. Every other column is as wide as its content (web/DESIGN.md "Interactions").
   */
  isFill?: boolean;
  /** `flush-start` drops the left padding, for a column that continues the one before it. */
  inset?: "default" | "flush-start";
}

function TableHead({
  className,
  variant = "default",
  sort,
  info,
  isFill = false,
  inset = "default",
  children,
  ...props
}: TableHeadProps) {
  const Arrow = sort?.direction === "ascending" ? ArrowUpIcon : ArrowDownIcon;
  const label =
    sort === undefined ? (
      children
    ) : (
      <button
        type="button"
        // The arrow follows the label; in a numeric column it leads it, so the label's right edge
        // meets the values' right edge (web/DESIGN.md "Alignment").
        className={cn(
          "group/sort inline-flex h-full items-center rounded-sm hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring",
          info === undefined && "w-full",
          variant === "numeric" && "flex-row-reverse justify-start",
          sort.direction !== "none" && "text-foreground",
        )}
        onClick={sort.onSort}
      >
        {children}
        <span
          className={cn(
            "flex",
            sort.reserveSpace === false && sort.direction === "none"
              ? "w-0 overflow-hidden"
              : SORT_ARROW_ROOM,
            // 4px from the label on either side of it.
            variant === "numeric" ? "justify-start" : "justify-end",
          )}
        >
          <Arrow
            aria-hidden="true"
            className={cn(
              "size-3",
              sort.direction === "none" && "opacity-0 group-hover/sort:opacity-100",
            )}
          />
        </span>
      </button>
    );
  return (
    // z-2 keeps the sticky header over a cell's content raised above its row's link (z-1).
    <th
      data-slot="table-head"
      data-variant={variant}
      {...(isFill ? { "data-fill": "" } : {})}
      aria-sort={sort?.direction}
      className={cn(
        "group/head head-rule sticky top-0 z-2 h-8 bg-title-row px-(--cell-pad) text-left align-middle text-xs font-normal whitespace-nowrap text-muted-foreground group-data-[scroll=page]/table:top-11 first:pl-5 last:pr-5 has-[[role=checkbox]]:pr-0 data-[variant=numeric]:text-right",
        inset === "flush-start" && "pl-0",
        className,
      )}
      {...props}
    >
      {info === undefined ? (
        label
      ) : (
        // A numeric header keeps its label over the column's right edge, the info button before it.
        <span
          className={cn(
            "flex h-full items-center gap-0.5",
            variant === "numeric" && "flex-row-reverse",
          )}
        >
          {label}
          {info}
        </span>
      )}
      <ResizeHandle />
    </th>
  );
}

/**
 * A column's resize handle at its header's right edge (every column but the last;
 * web/DESIGN.md "Interactions"): an 8px hit area with no line at rest, a 1px divider while the
 * header row is hovered, and a 1px cobalt line down the table while it drags. A drag narrows or
 * widens its column down to the column's least width; the first one fixes every column at its width,
 * so only the dragged one changes and the columns after it move. A double click fits the column to
 * its content. Widths persist per table; its Reset view clears them.
 */
function ResizeHandle() {
  const markResized = useMarkResized();
  return (
    <span
      aria-hidden="true"
      data-resize-handle
      className="group/resize absolute inset-y-0 right-0 z-1 w-2 cursor-col-resize in-[th:last-child]:hidden"
      onClick={(event) => event.stopPropagation()}
      onDoubleClick={(event) => {
        event.stopPropagation();
        const head = event.currentTarget.parentElement;
        const table = head?.closest("table");
        if (!(head instanceof HTMLTableCellElement) || table === null || table === undefined)
          return;
        freezeWidths(table);
        // A drawn column (a bar, a sparkline) has no width of its own to fit: it keeps its width.
        const isDrawn =
          table.tBodies[0]?.rows[0]?.cells[head.cellIndex]?.dataset["variant"] === "chart";
        if (!isDrawn) {
          setReaderWidth(head, Math.max(leastWidth(head), contentWidth(table, head.cellIndex)));
        }
        fitTableWidth(table);
        saveWidths(table);
        markResized();
      }}
      onPointerDown={(event) => {
        if (event.button !== 0) return;
        event.preventDefault();
        event.stopPropagation();
        const head = event.currentTarget.parentElement;
        const table = head?.closest("table");
        const container = table?.parentElement;
        if (!(head instanceof HTMLTableCellElement) || table === null || table === undefined)
          return;
        if (container === null || container === undefined) return;
        freezeWidths(table);
        const startX = event.clientX;
        const startWidth = head.getBoundingClientRect().width;
        const least = leastWidth(head);
        const handle = event.currentTarget;
        handle.setPointerCapture(event.pointerId);
        const line = document.createElement("div");
        line.setAttribute("aria-hidden", "true");
        line.className = "pointer-events-none absolute top-0 z-3 w-px bg-cobalt";
        line.style.height = `${table.offsetHeight}px`;
        container.append(line);
        let width = startWidth;
        // On the column's drawn edge: a fill column narrowed past the table's slack stays wider.
        const place = () => {
          line.style.left = `${head.offsetLeft + head.offsetWidth - 1}px`;
        };
        place();
        let frame = 0;
        const move = (moveEvent: PointerEvent) => {
          width = Math.max(least, startWidth + moveEvent.clientX - startX);
          if (frame !== 0) return;
          frame = requestAnimationFrame(() => {
            frame = 0;
            setReaderWidth(head, width);
            fitTableWidth(table);
            place();
          });
        };
        const end = () => {
          cancelAnimationFrame(frame);
          setReaderWidth(head, width);
          fitTableWidth(table);
          line.remove();
          handle.removeEventListener("pointermove", move);
          handle.removeEventListener("pointerup", end);
          handle.removeEventListener("pointercancel", end);
          saveWidths(table);
          markResized();
        };
        handle.addEventListener("pointermove", move);
        handle.addEventListener("pointerup", end);
        handle.addEventListener("pointercancel", end);
      }}
    >
      <span className="absolute inset-y-0 right-0 w-px group-hover/resize:bg-fg-3 in-[thead:hover]:bg-border" />
    </span>
  );
}

/**
 * A cell's background scaled by its value within its column (web/DESIGN.md "Colour"): one hue,
 * from a faint 6% of cobalt (or of red, for a failure column) at the smallest to 34% at the
 * largest, so text keeps AA contrast on it. Null for a zero or missing value.
 */
export function magnitudeColor(
  value: number | null,
  max: number,
  tone: "accent" | "critical" = "accent",
): string | undefined {
  if (value === null || value <= 0 || max <= 0) return undefined;
  const percent = 6 + 28 * Math.min(1, value / max);
  const hue = tone === "accent" ? "var(--cobalt)" : "var(--critical)";
  return `color-mix(in srgb, ${hue} ${percent.toFixed(1)}%, transparent)`;
}

/** A cell's tint, which its `bg-(--tint)` reads. */
interface TintStyle extends React.CSSProperties {
  "--tint"?: string | undefined;
}

interface TableCellProps extends React.ComponentProps<"td"> {
  /**
   * `numeric` sets the cell right-aligned at 12px in tabular figures; `chart` marks a cell that
   * draws (an in-row bar, sparkline, range or dot plot), which no value tint paints; a whole-row
   * state (attention, selected, hover) spans it like every cell.
   */
  variant?: "default" | "numeric" | "chart";
  /** The text's colour, by role: `muted` for a secondary figure, a state's colour for a state. */
  tone?: "default" | "foreground" | "muted" | "warning" | "critical";
  /** `xs` sets a text cell in 12px, as numeric cells already are. */
  size?: "default" | "xs";
  /** `flush-start` drops the left padding, for a column that continues the one before it. */
  inset?: "default" | "flush-start";
  /** The cell's background by its value, a colour from `magnitudeColor`; none when undefined. */
  tint?: string | undefined;
}

const CELL_TONES = {
  default: "",
  foreground: "text-foreground",
  muted: "text-muted-foreground",
  warning: "text-warning",
  critical: "text-critical",
} as const;

function TableCell({
  className,
  variant = "default",
  tone = "default",
  size = "default",
  inset = "default",
  tint,
  style,
  ...props
}: TableCellProps) {
  const tinted: TintStyle = { ...style, "--tint": tint };
  return (
    <td
      data-slot="table-cell"
      data-variant={variant}
      className={cn(
        "cell-rule h-8 px-(--cell-pad) align-middle whitespace-nowrap first:pl-5 last:pr-5 has-[[role=checkbox]]:pr-0 data-[variant=numeric]:text-right data-[variant=numeric]:text-xs data-[variant=numeric]:tabular-nums",
        CELL_TONES[tone],
        size === "xs" && "text-xs",
        inset === "flush-start" && "pl-0",
        tint !== undefined && "bg-(--tint)",
        className,
      )}
      style={tinted}
      {...props}
    />
  );
}

function TableCaption({ className, ...props }: React.ComponentProps<"caption">) {
  return (
    <caption
      data-slot="table-caption"
      className={cn("mt-4 text-xs text-muted-foreground", className)}
      {...props}
    />
  );
}

export {
  Table,
  TableHeader,
  TableBody,
  TableEmpty,
  TableFooter,
  TableHead,
  TableRow,
  TableCell,
  TableCaption,
};
