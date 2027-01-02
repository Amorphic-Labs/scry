import { cn } from "cn";
import { useEffect, useState } from "react";
import type { ReactNode, Ref } from "react";
import { Button } from "./button";
import { WarningTip } from "./info-tip";
import { PanelError } from "./panel-error";
import { ResetSlot, ResetSlotProvider } from "./reset-view";
import { SkeletonRows } from "./skeleton";

/** What a panel's body shows: its data, or the state that stands in for it. */
export type PanelState =
  | { readonly status: "pending" }
  /** `message` names the gap, such as "No Codex data in this range". */
  | { readonly status: "empty"; readonly message: string; readonly onRefresh?: () => void }
  /**
   * `lastGoodTime` is when the data still shown was fetched, formatted for the reader, or null
   * when no data has loaded; the panel keeps showing its children only in the first case.
   */
  | {
      readonly status: "error";
      /** A short plain message (`describeError`); `detail`, the raw problem, waits in a tooltip. */
      readonly message: string;
      readonly detail?: string | null;
      readonly lastGoodTime: string | null;
      /** Sends the failed request again; absent when the same request can only be refused again. */
      readonly onRetry?: () => void;
    }
  /**
   * The page names one failed refresh for every panel; this one keeps its data and says when it
   * was fetched, `lastGoodTime`, beside its sub line.
   */
  | { readonly status: "stale"; readonly lastGoodTime: string }
  | { readonly status: "success" };

interface PanelProps {
  /** The panel's heading, such as "Spend by model". */
  title: string;
  /**
   * An info tip right after the title, holding the panel's how-to-read note (web/DESIGN.md "Spacing
   * and density").
   */
  info?: ReactNode;
  /** Keeps the accessible heading while a table or chart opens the card visually. */
  heading?: "visible" | "hidden";
  /** Fill a bounded pane; its body owns the remaining height. */
  layout?: "flow" | "fill";
  /** A muted line after the title, such as "last 7 days". */
  sub?: string;
  /** `wide` hides the sub under 640px, where it would leave the title no room. */
  subWidth?: "every" | "wide";
  /**
   * The page's live context line, such as "1,234,567 records in the last 7 days": at the
   * header's right end, before `actions`, or on a line of its own under the title below 640px.
   */
  context?: ReactNode;
  /** Controls at the header's right end. */
  actions?: ReactNode;
  /** Hold the reset button's place while the chart or table below loads. */
  reserveReset?: boolean;
  state: PanelState;
  /** `compact` pads the empty message 24px, for a panel that sits among others. */
  emptySize?: "roomy" | "compact";
  /**
   * What stands in for the body while it loads, at the loaded layout's size and position (web/
   * DESIGN.md "States"): a list's `SkeletonRows`, or a chart's frame. Five skeleton rows unless given.
   */
  skeleton?: ReactNode;
  /** The data the panel lacks, in plain words, shown as a warning icon after the title. */
  partialCoverage?: string;
  /** `padded` starts text 20px in; `flush` lets rows, tables and code blocks run edge to edge. */
  body: "padded" | "flush";
  /** A bar under a hairline at the bottom, such as a row count or a link. */
  footer?: ReactNode;
  /** Classes for the footer's bar, such as one that hides it where the columns it explains hide. */
  footerClassName?: string;
  /** The data, shown when `state` is success or stale, or under an error with a last good time. */
  children: ReactNode;
  /** The panel's own element, such as for `useHasShown` to watch. */
  ref?: Ref<HTMLElement>;
}

/** A bordered block of the page: a header, a body that shows its data or its state, a footer. */
export function Panel({
  title,
  info,
  heading = "visible",
  layout = "flow",
  sub,
  subWidth = "every",
  context,
  actions,
  reserveReset = false,
  state,
  emptySize = "roomy",
  skeleton,
  partialCoverage,
  body,
  footer,
  footerClassName,
  children,
  ref,
}: PanelProps) {
  // A context that hasn't loaded yet (null or false) leaves the header as if there were none.
  const hasContext = context !== undefined && context !== null && context !== false;
  const [resetSlot, setResetSlot] = useState<HTMLElement | null>(null);
  // A refresh that failed with data still shown is a caveat on that data: a warning by the title.
  const refreshFailure = state.status === "error" && state.lastGoodTime !== null ? state : null;
  // A caveat shows even when the title is hidden, so a failed refresh is never silent.
  const hasCaveat = partialCoverage !== undefined || refreshFailure !== null;
  return (
    // A section (web/DESIGN.md "Sections") on the card fill. `clip`, not `hidden`, keeps it from
    // becoming a scroll container, so a table's header can stick to the page.
    <section
      ref={ref}
      className={cn(
        "flex min-w-0 flex-col overflow-clip bg-card",
        layout === "fill" && "h-full min-h-0",
      )}
    >
      {/* One 32px title row: the sub line gives way first, cut short with an ellipsis. Under 640px a
          context line wraps to its own line under the title. */}
      <header
        className={cn(
          heading === "hidden" && actions === undefined && !hasCaveat ? "sr-only" : "section-head",
          heading !== "hidden" && hasContext && "max-sm:flex-wrap max-sm:gap-y-0.5 max-sm:py-2",
        )}
      >
        <h2 className={cn("section-title", heading === "hidden" && "sr-only")}>{title}</h2>
        {heading !== "hidden" && info !== undefined && <span className="-mx-1.5 flex">{info}</span>}
        {/* Caveats that hold now, after the info icon: never text or a row (web/DESIGN.md "States"). */}
        {partialCoverage !== undefined && (
          <span className="-mx-1.5 flex">
            <WarningTip message={partialCoverage} />
          </span>
        )}
        {refreshFailure !== null && (
          <span className="-mx-1.5 flex">
            <WarningTip
              message={`Couldn't refresh: ${refreshFailure.message} Showing data from ${String(refreshFailure.lastGoodTime)}.`}
              action={
                refreshFailure.onRetry !== undefined && (
                  <Button onClick={refreshFailure.onRetry}>Retry</Button>
                )
              }
            />
          </span>
        )}
        {heading !== "hidden" && (sub !== undefined || state.status === "stale") && (
          <span
            className={cn(
              "min-w-0 truncate text-xs/5 text-muted-foreground",
              subWidth === "wide" && state.status !== "stale" && "max-sm:hidden",
            )}
          >
            {sub}
            {state.status === "stale" && (
              <>
                {sub !== undefined && " · "}
                as of <span className="tabular-nums">{state.lastGoodTime}</span>
              </>
            )}
          </span>
        )}
        {hasContext && (
          <div className="ml-auto min-w-0 pl-1 text-sm text-muted-foreground max-sm:order-last max-sm:ml-0 max-sm:w-full max-sm:pl-0 sm:truncate">
            {context}
          </div>
        )}
        {actions !== undefined && (
          <div
            className={cn(
              "flex items-center gap-0.5",
              // A context line gives way first, cut short, so the controls beside it keep their width.
              hasContext ? "shrink-0 max-sm:ml-auto" : "ml-auto min-w-0 shrink",
              // With the title hidden, the controls take the row, so one can sit at its start.
              heading === "hidden" && !hasContext && "ml-0 flex-1",
            )}
          >
            {actions}
          </div>
        )}
        {/* A chart's or table's reset button lands here, at the row's right content edge. */}
        <ResetSlot ref={setResetSlot} isReserved={reserveReset} />
      </header>
      <ResetSlotProvider slot={resetSlot}>
        <PanelBody
          title={title}
          state={refreshFailure === null ? state : { status: "success" }}
          emptySize={emptySize}
          body={body}
          layout={layout}
          skeleton={skeleton}
        >
          {children}
        </PanelBody>
      </ResetSlotProvider>
      {footer !== undefined && (
        <footer
          className={cn(
            "flex min-h-8 items-center gap-3 px-5 text-xs text-muted-foreground",
            footerClassName,
          )}
        >
          {footer}
        </footer>
      )}
    </section>
  );
}

/**
 * A panel's body: its data, or the state that stands in for it. A block that shares another
 * card, such as a table under figure tabs, uses it alone.
 */
export function PanelBody({
  title,
  state,
  emptySize = "roomy",
  body,
  layout = "flow",
  skeleton,
  children,
}: Pick<
  PanelProps,
  "title" | "state" | "emptySize" | "body" | "layout" | "skeleton" | "children"
>) {
  const data = (
    <div
      className={cn(
        "min-h-0 flex-1",
        body === "padded" && "px-5 py-(--section-head-gap)",
        layout === "fill" && "flex flex-col",
      )}
    >
      {children}
    </div>
  );
  switch (state.status) {
    case "success":
    case "stale":
      return data;
    case "pending":
      return (
        <output className="relative block">
          <span className="sr-only">Loading {title}</span>
          {skeleton ?? <SkeletonRows rows={5} />}
          <LoadingHint />
        </output>
      );
    case "empty":
      return (
        // On the section's 20px content edge, as every other text in it (web/DESIGN.md "States").
        <p
          className={cn(
            "px-5 text-muted-foreground",
            emptySize === "compact" ? "py-3" : "pt-(--section-head-gap) pb-8",
          )}
        >
          {state.message}
          {state.onRefresh !== undefined && (
            <Button variant="ghost" size="sm" className="ml-1" onClick={state.onRefresh}>
              Check again
            </Button>
          )}
        </p>
      );
    case "error":
      return (
        <>
          <PanelError
            message={state.message}
            detail={state.detail ?? null}
            lastGoodTime={state.lastGoodTime}
            onRetry={state.onRetry}
          />
          {state.lastGoodTime !== null && data}
        </>
      );
    default: {
      const unknown: never = state;
      throw new Error(`cannot render panel state ${JSON.stringify(unknown)}`);
    }
  }
}

/** Leave quick reads alone. A slow read borrows the skeleton's first row without moving the next panel. */
function LoadingHint() {
  const [isSlow, setIsSlow] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setIsSlow(true), 1500);
    return () => clearTimeout(timer);
  }, []);
  if (!isSlow) return null;
  return (
    <span className="absolute inset-x-0 top-0 flex h-8 items-center bg-card px-5 text-xs text-muted-foreground">
      Still loading. You can use the rest of the page.
    </span>
  );
}
