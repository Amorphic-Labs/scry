import { z } from "zod";
import { readStored, writeStored } from "#/lib/stored";

// The column widths a reader sets by dragging a table's resize handles (web/DESIGN.md
// "Interactions"): fixing, fitting and measuring the columns in the DOM, and keeping the widths per
// table.

/** A table's header cells, the ones that set its columns, those hidden at this width included. */
export function headsOf(table: HTMLTableElement): HTMLTableCellElement[] {
  return [...(table.tHead?.rows[0]?.cells ?? [])];
}

/** The header cells of the columns that show at this width (a phone hides some). */
function shownHeadsOf(table: HTMLTableElement): HTMLTableCellElement[] {
  return headsOf(table).filter((head) => head.checkVisibility());
}

/** Whether `head` heads the column that takes the width the others leave (`TableHead isFill`). */
function isFill(head: HTMLTableCellElement): boolean {
  const row = head.parentElement;
  return (
    head.hasAttribute("data-fill") ||
    (row?.firstElementChild === head && row.querySelector(":scope > [data-fill]") === null)
  );
}

// A resized table lays its columns out fixed at their header's widths. The fill column's header has
// none (`auto`), so it takes the width the others leave; its own width, in `data-width`, is its
// least, which the table's width keeps room for. Each drag starts it at its drawn width; the width
// the reader gave it, the one saved, is `data-reader-width`, absent until they resize it.

/** A column's width in a resized table, in px. */
function columnWidth(head: HTMLTableCellElement): number {
  const width = Number.parseFloat((isFill(head) ? head.dataset["width"] : head.style.width) ?? "");
  return Number.isFinite(width) ? width : 0;
}

function setColumnWidth(head: HTMLTableCellElement, width: number): void {
  if (isFill(head)) head.setAttribute("data-width", String(width));
  else head.style.setProperty("width", `${width}px`);
}

/** Sets a column to a width the reader chose, which a fill column then saves. */
export function setReaderWidth(head: HTMLTableCellElement, width: number): void {
  setColumnWidth(head, width);
  if (isFill(head)) head.setAttribute("data-reader-width", String(width));
}

/**
 * Fixes every column at its current width, so a drag changes only the dragged column; the content
 * sizing rule then steps aside (`data-resized`). The fill column, which takes the slack, is held
 * where it is at each drag's start.
 */
export function freezeWidths(table: HTMLTableElement): void {
  const isResized = table.hasAttribute("data-resized");
  const heads = shownHeadsOf(table).filter((head) => !isResized || isFill(head));
  // Every width read before any is set, since each one set lays the table out again.
  const widths = heads.map((head) => head.getBoundingClientRect().width);
  for (const [index, head] of heads.entries()) setColumnWidth(head, widths[index] ?? 0);
  table.setAttribute("data-resized", "");
  table.style.setProperty("table-layout", "fixed");
  fitTableWidth(table);
}

/** The table at its columns' widths, or its container's when that is wider: the fill takes the rest. */
export function fitTableWidth(table: HTMLTableElement): void {
  const sum = shownHeadsOf(table).reduce((total, head) => total + columnWidth(head), 0);
  table.style.setProperty("width", `max(100%, ${sum}px)`);
}

/**
 * A column's least width: its header's label, sort arrow, info and paddings, or its own minimum
 * (`min-w-*`), at least 48px.
 */
export function leastWidth(head: HTMLTableCellElement): number {
  const table = head.closest("table");
  return table === null ? 48 : Math.max(48, laidOutWidth(table, [head]));
}

/**
 * The width a column's content asks for: its header and cells laid out unconstrained in a hidden
 * copy of the table, so cut text counts whole. Capped at 640px.
 */
export function contentWidth(table: HTMLTableElement, index: number): number {
  const cells = [table.tHead?.rows[0], ...(table.tBodies[0]?.rows ?? [])].map(
    (row) => row?.cells[index],
  );
  return Math.min(640, laidOutWidth(table, cells));
}

/** How wide `cells` lay out, in whole px, stacked in one column of a hidden copy of `table`. */
function laidOutWidth(
  table: HTMLTableElement,
  cells: ReadonlyArray<HTMLTableCellElement | undefined>,
): number {
  const probe = document.createElement("table");
  probe.className = table.className;
  // Unconstrained: a caller's minimum width for the table (`min-w-*`) would count as the column's.
  probe.style.cssText =
    "position:absolute;visibility:hidden;width:auto;min-width:0;table-layout:auto;left:0;top:0";
  const body = probe.createTBody();
  for (const cell of cells) {
    if (cell === undefined || cell.colSpan > 1) continue;
    const copy = cell.cloneNode(true);
    if (!(copy instanceof HTMLTableCellElement)) continue;
    // Alone in its row the copy would take a first and last column's 20px edges.
    const { paddingLeft, paddingRight } = getComputedStyle(cell);
    Object.assign(copy.style, { width: "auto", paddingLeft, paddingRight });
    copy.querySelector("[data-resize-handle]")?.remove();
    body.insertRow().append(copy);
  }
  table.parentElement?.append(probe);
  const width = probe.getBoundingClientRect().width;
  probe.remove();
  return Math.ceil(width);
}

/** Where a table keeps its widths: by route and `storageId`, else its header labels. */
function widthsKey(table: HTMLTableElement): string {
  const labels = headsOf(table)
    .map((head) => head.textContent.trim())
    .join("|");
  return `scry.column-widths:${table.dataset["routeId"]}:${table.dataset["storageId"] ?? labels}`;
}

const SAVED_WIDTHS = z.record(z.string(), z.unknown()).nullable();

/** Saves the shown columns' widths, a fill column's only once the reader sized it. */
export function saveWidths(table: HTMLTableElement): void {
  const widths = Object.fromEntries(
    shownHeadsOf(table).flatMap((head) => {
      const width = isFill(head) ? head.dataset["readerWidth"] : columnWidth(head);
      return width === undefined ? [] : [[head.textContent.trim(), Number(width)]];
    }),
  );
  // A responsive table can share one key across different sets of visible columns.
  const key = widthsKey(table);
  const previous = readStored(key, SAVED_WIDTHS, null);
  writeStored(key, { ...previous, ...widths });
}

/**
 * Applies the widths a reader set last time; whether there were any. A fill column with none saved
 * keeps only its least width, taking whatever the others leave.
 */
export function restoreWidths(table: HTMLTableElement): boolean {
  const widths = readStored(widthsKey(table), SAVED_WIDTHS, null);
  if (widths === null) return false;
  const stored = new Map(Object.entries(widths));
  freezeWidths(table);
  for (const head of shownHeadsOf(table)) {
    const width: unknown = stored.get(head.textContent.trim());
    if (typeof width === "number" && Number.isFinite(width)) {
      setReaderWidth(head, Math.max(leastWidth(head), width));
    } else if (isFill(head)) {
      setColumnWidth(head, leastWidth(head));
    }
  }
  fitTableWidth(table);
  return true;
}

/** Back to the content sizing rule, keeping the saved widths. */
export function unfreezeWidths(table: HTMLTableElement): void {
  for (const head of headsOf(table)) {
    head.style.removeProperty("width");
    head.removeAttribute("data-width");
    head.removeAttribute("data-reader-width");
  }
  table.removeAttribute("data-resized");
  table.style.removeProperty("table-layout");
  table.style.removeProperty("width");
}

/** Back to the content sizing rule, forgetting the reader's widths. */
export function clearWidths(table: HTMLTableElement): void {
  writeStored(widthsKey(table), null);
  unfreezeWidths(table);
}
