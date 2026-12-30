import { useState } from "react";
import type { ReactNode } from "react";
import { ResetSlot, ResetSlotProvider } from "#/components/ui/reset-view";

interface ChartTitleRowProps {
  title: ReactNode;
  /** Controls at the row's right, such as Usage's split menu. */
  controls?: ReactNode;
  /** The chart, whose Reset view lands in the row. */
  children: ReactNode;
}

/**
 * The 44px title row of the chart under a page's figure tiles (Usage, Latency, Tools): the tiles
 * pick the figure, so this row names the chart, holds its controls at the right, and the chart's
 * Reset view in the row's slot. It reaches the tab panel's edges from inside its padding.
 */
export function ChartTitleRow({ title, controls, children }: ChartTitleRowProps) {
  const [resetSlot, setResetSlot] = useState<HTMLElement | null>(null);
  return (
    <>
      {/* Below md a live reading can wrap the controls even when the title fits beside them. */}
      <div className="-mx-5 -mt-3 mb-3 section-head max-md:py-2 max-sm:flex-wrap max-sm:gap-y-1">
        <h2 className="section-title">{title}</h2>
        {/* Reserve space before the controls, so their right edge lines up with the chart. */}
        <div className="ml-auto flex min-w-0 flex-wrap items-center justify-end gap-x-3 gap-y-1">
          <ResetSlot ref={setResetSlot} isReserved />
          {controls}
        </div>
      </div>
      <ResetSlotProvider slot={resetSlot}>{children}</ResetSlotProvider>
    </>
  );
}
