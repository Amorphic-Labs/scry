import {
  Virtualizer,
  elementScroll,
  observeElementOffset,
  observeElementRect,
} from "@tanstack/react-virtual";
import type { VirtualItem, VirtualizerOptions } from "@tanstack/react-virtual";
import { useLayoutEffect, useRef, useState } from "react";
import type { RefObject } from "react";

/** The rows of a list in view, and a way to bring one into view. */
export interface RowWindow {
  readonly items: readonly VirtualItem[];
  /** The whole list's height, in pixels. */
  readonly totalSize: number;
  readonly scrollToIndex: (index: number) => void;
}

/** What the virtualizer hands React: the rows in view and the list's height. */
type RowView = Omit<RowWindow, "scrollToIndex">;

/**
 * The virtualizer's options for `count` rows of `rowHeightPx` in `scrollRef`'s box, telling
 * `onView` what is in view.
 */
function windowOptions(
  count: number,
  scrollRef: RefObject<HTMLElement | null>,
  rowHeightPx: number,
  onView: (view: RowView) => void,
): VirtualizerOptions<HTMLElement, Element> {
  return {
    count,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => rowHeightPx,
    overscan: 12,
    observeElementRect,
    observeElementOffset,
    scrollToFn: elementScroll,
    onChange: (instance) => {
      onView({ items: instance.getVirtualItems(), totalSize: instance.getTotalSize() });
    },
  };
}

/** The rows in view of a list of `count` rows of `rowHeightPx` in `scrollRef`'s box. */
export function useRowWindow(
  count: number,
  scrollRef: RefObject<HTMLElement | null>,
  rowHeightPx: number,
): RowWindow {
  // TanStack Virtual's React hook returns functions React Compiler can't memoize, so this one runs
  // the core and hands React only plain state, which the virtualizer sets as the rows in view change.
  const virtualizerRef = useRef<Virtualizer<HTMLElement, Element> | null>(null);
  const [view, setView] = useState<RowView>({ items: [], totalSize: 0 });

  // The virtualizer watches the scroll box, so it starts once the box is in the DOM.
  useLayoutEffect(() => {
    const virtualizer = new Virtualizer(windowOptions(0, scrollRef, rowHeightPx, setView));
    virtualizerRef.current = virtualizer;
    const unmount = virtualizer._didMount();
    virtualizer._willUpdate();
    return () => {
      unmount();
      virtualizerRef.current = null;
    };
  }, [scrollRef, rowHeightPx]);

  // A new row count changes the rows in view without a scroll, so the virtualizer measures again.
  useLayoutEffect(() => {
    const virtualizer = virtualizerRef.current;
    if (virtualizer === null) return;
    virtualizer.setOptions(windowOptions(count, scrollRef, rowHeightPx, setView));
    virtualizer.measure();
  }, [count, rowHeightPx, scrollRef]);

  return {
    ...view,
    scrollToIndex: (index) => {
      virtualizerRef.current?.scrollToIndex(index, { align: "auto" });
    },
  };
}
